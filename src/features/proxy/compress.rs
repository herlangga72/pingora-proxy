use brotli::CompressorWriter;
use flate2::write::{GzEncoder, ZlibEncoder};
use flate2::Compression as FlateLevel;
use std::io::Write;
use zstd::stream::write::Encoder as ZstdEncoder;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Gzip,
    Deflate,
    Brotli,
    Zstd,
}

impl Encoding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Deflate => "deflate",
            Self::Brotli => "br",
            Self::Zstd => "zstd",
        }
    }
}

fn parse_encoding(name: &str) -> Option<Encoding> {
    match name.trim().to_ascii_lowercase().as_str() {
        "gzip" | "x-gzip" => Some(Encoding::Gzip),
        "deflate" => Some(Encoding::Deflate),
        "br" | "brotli" => Some(Encoding::Brotli),
        "zstd" => Some(Encoding::Zstd),
        _ => None,
    }
}

fn configured_encodings(configured: &[String], gzip: bool) -> Vec<Encoding> {
    let mut out = Vec::new();
    for item in configured {
        if let Some(enc) = parse_encoding(item) {
            if !out.contains(&enc) {
                out.push(enc);
            }
        }
    }
    if out.is_empty() && gzip && !out.contains(&Encoding::Gzip) {
        out.push(Encoding::Gzip);
    }
    out
}

/// Pick the best mutually supported encoding. The route's order is used as a
/// tie-breaker after the client's q-values.
pub fn negotiate(accept: &str, configured: &[String], gzip: bool) -> Option<Encoding> {
    let allowed = configured_encodings(configured, gzip);
    if allowed.is_empty() {
        return None;
    }
    let mut accepted: Vec<(Encoding, f32)> = Vec::new();
    let mut wildcard: Option<f32> = None;
    for part in accept.split(',') {
        let mut bits = part.trim().split(';');
        let name = bits.next().unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let mut q = 1.0f32;
        for param in bits {
            let param = param.trim();
            if let Some(v) = param.strip_prefix("q=") {
                let parsed: f32 = v.parse().unwrap_or(1.0);
                q = parsed.clamp(0.0, 1.0);
            }
        }
        if q <= 0.0 {
            continue;
        }
        if name == "*" {
            wildcard = Some(wildcard.map_or(q, |old| old.max(q)));
        } else if let Some(enc) = parse_encoding(name) {
            accepted.push((enc, q));
        }
    }
    let mut best: Option<(Encoding, f32, usize)> = None;
    for (idx, enc) in allowed.iter().enumerate() {
        let q = accepted
            .iter()
            .find(|(candidate, _)| candidate == enc)
            .map(|(_, q)| *q)
            .or(wildcard)
            .unwrap_or(0.0);
        if q <= 0.0 {
            continue;
        }
        if best
            .as_ref()
            .map(|(_, best_q, best_idx)| q > *best_q || (q == *best_q && idx < *best_idx))
            .unwrap_or(true)
        {
            best = Some((*enc, q, idx));
        }
    }
    best.map(|(enc, _, _)| enc)
}

/// Reorder the client's `Accept-Encoding` so the upstream prefers the given
/// encodings, while staying within what the client can decode. Returns `None`
/// when nothing usable is advertised and the header should be left as-is.
///
/// This is used for WireGuard upstreams so the tunnel carries zstd whenever
/// both the peer and the client support it, without forcing an encoding the
/// client cannot read.
pub fn prefer_upstream(accept: &str, priority: &[&str]) -> Option<String> {
    let mut accepted: Vec<String> = Vec::new();
    let mut wildcard = false;
    for part in accept.split(',') {
        let mut bits = part.trim().split(';');
        let name = bits.next().unwrap_or("").trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let mut q = 1.0f32;
        for param in bits {
            let param = param.trim();
            if let Some(v) = param.strip_prefix("q=") {
                q = v.parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0);
            }
        }
        if q <= 0.0 {
            continue;
        }
        if name == "*" {
            wildcard = true;
        } else {
            accepted.push(name);
        }
    }

    let mut out: Vec<String> = Vec::new();
    for name in priority {
        let name = name.to_ascii_lowercase();
        let usable = wildcard || accepted.iter().any(|item| item == &name);
        if usable && !out.contains(&name) {
            out.push(name);
        }
    }
    // Keep any other explicit, known encodings as lower-priority options.
    for name in accepted {
        if name != "identity" && !out.contains(&name) && parse_encoding(&name).is_some() {
            out.push(name);
        }
    }

    if out.is_empty() {
        None
    } else {
        Some(out.join(", "))
    }
}

pub struct Encoder {
    inner: Option<Inner>,
}

enum Inner {
    Gzip(GzEncoder<Vec<u8>>),
    Deflate(ZlibEncoder<Vec<u8>>),
    Brotli(Box<CompressorWriter<Vec<u8>>>),
    Zstd(ZstdEncoder<'static, Vec<u8>>),
}

impl Encoder {
    pub fn new(encoding: Encoding) -> std::io::Result<Self> {
        let inner = match encoding {
            Encoding::Gzip => Inner::Gzip(GzEncoder::new(Vec::new(), FlateLevel::new(5))),
            Encoding::Deflate => Inner::Deflate(ZlibEncoder::new(Vec::new(), FlateLevel::new(5))),
            Encoding::Brotli => Inner::Brotli(Box::new(CompressorWriter::new(
                Vec::new(),
                32 * 1024,
                5,
                22,
            ))),
            Encoding::Zstd => Inner::Zstd(ZstdEncoder::new(Vec::new(), 3)?),
        };
        Ok(Self { inner: Some(inner) })
    }

    /// Feed a chunk and return whatever compressed bytes are currently
    /// available. At the end of the stream this flushes the final frame.
    pub fn encode(&mut self, input: &[u8], end: bool) -> std::io::Result<Vec<u8>> {
        if end {
            let mut inner = self
                .inner
                .take()
                .ok_or_else(|| std::io::Error::other("encoder finished"))?;
            let mut out = inner.write_flush(input)?;
            out.extend(inner.finish()?);
            return Ok(out);
        }
        let Some(inner) = self.inner.as_mut() else {
            return Err(std::io::Error::other("encoder finished"));
        };
        inner.write_flush(input)
    }
}

impl Inner {
    fn write_flush(&mut self, input: &[u8]) -> std::io::Result<Vec<u8>> {
        match self {
            Inner::Gzip(encoder) => {
                if !input.is_empty() {
                    encoder.write_all(input)?;
                }
                encoder.flush()?;
                Ok(std::mem::take(encoder.get_mut()))
            }
            Inner::Deflate(encoder) => {
                if !input.is_empty() {
                    encoder.write_all(input)?;
                }
                encoder.flush()?;
                Ok(std::mem::take(encoder.get_mut()))
            }
            Inner::Brotli(encoder) => {
                if !input.is_empty() {
                    encoder.write_all(input)?;
                }
                encoder.flush()?;
                Ok(std::mem::take(encoder.get_mut()))
            }
            Inner::Zstd(encoder) => {
                if !input.is_empty() {
                    encoder.write_all(input)?;
                }
                encoder.flush()?;
                Ok(std::mem::take(encoder.get_mut()))
            }
        }
    }

    fn finish(self) -> std::io::Result<Vec<u8>> {
        match self {
            Inner::Gzip(encoder) => encoder.finish(),
            Inner::Deflate(encoder) => encoder.finish(),
            Inner::Brotli(encoder) => Ok((*encoder).into_inner()),
            Inner::Zstd(encoder) => encoder.finish(),
        }
    }
}

/// Compression is only useful for text-like responses. Images, video, archives,
/// and already-encoded bodies are left untouched.
pub fn is_compressible(content_type: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    if ct.is_empty() {
        return true;
    }
    ct.starts_with("text/")
        || ct.contains("json")
        || ct.contains("javascript")
        || ct.contains("xml")
        || ct.contains("svg")
        || ct.contains("wasm")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiates_client_preference() {
        let configured = vec!["gzip".to_string(), "br".to_string(), "zstd".to_string()];
        assert_eq!(
            negotiate("gzip;q=0.5, br;q=1.0, zstd;q=0.2", &configured, false),
            Some(Encoding::Brotli)
        );
        assert_eq!(
            negotiate("gzip, zstd", &configured, false),
            Some(Encoding::Gzip)
        );
        assert_eq!(negotiate("identity", &configured, false), None);
    }

    #[test]
    fn legacy_gzip_flag_still_works() {
        assert_eq!(negotiate("gzip, br", &[], true), Some(Encoding::Gzip));
    }

    #[test]
    fn encodes_streams() {
        for encoding in [
            Encoding::Gzip,
            Encoding::Deflate,
            Encoding::Brotli,
            Encoding::Zstd,
        ] {
            let mut encoder = Encoder::new(encoding).unwrap();
            let mut out = encoder.encode(b"hello ", false).unwrap();
            out.extend(encoder.encode(b"world", true).unwrap());
            assert!(!out.is_empty(), "{:?}", encoding);
        }
    }

    #[test]
    fn upstream_prefers_zstd_within_client_support() {
        assert_eq!(
            prefer_upstream("gzip, deflate, br, zstd", &["zstd", "br", "gzip"]),
            Some("zstd, br, gzip, deflate".to_string())
        );
        assert_eq!(
            prefer_upstream("gzip", &["zstd", "br", "gzip"]),
            Some("gzip".to_string())
        );
        assert_eq!(
            prefer_upstream("br", &["zstd", "br", "gzip"]),
            Some("br".to_string())
        );
        assert_eq!(
            prefer_upstream("zstd;q=0, gzip;q=1", &["zstd", "br", "gzip"]),
            Some("gzip".to_string())
        );
        assert_eq!(
            prefer_upstream("*", &["zstd", "br", "gzip"]),
            Some("zstd, br, gzip".to_string())
        );
        assert_eq!(prefer_upstream("identity", &["zstd", "br", "gzip"]), None);
    }
}
