use brotli::CompressorWriter;
use flate2::write::{GzEncoder, ZlibEncoder};
use flate2::Compression as FlateLevel;
use std::io::Write;
use std::sync::OnceLock;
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
    let name = name.trim();
    if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
        Some(Encoding::Gzip)
    } else if name.eq_ignore_ascii_case("deflate") {
        Some(Encoding::Deflate)
    } else if name.eq_ignore_ascii_case("br") || name.eq_ignore_ascii_case("brotli") {
        Some(Encoding::Brotli)
    } else if name.eq_ignore_ascii_case("zstd") {
        Some(Encoding::Zstd)
    } else {
        None
    }
}

fn configured_encodings<'a, I>(configured: I, gzip: bool) -> Vec<Encoding>
where
    I: IntoIterator<Item = &'a str>,
{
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
    negotiate_with(accept, configured.iter().map(String::as_str), gzip)
}

/// Allocation-free variant for call sites that only need a fixed list.
pub fn negotiate_strs(accept: &str, configured: &[&str], gzip: bool) -> Option<Encoding> {
    negotiate_with(accept, configured.iter().copied(), gzip)
}

fn negotiate_with<'a, I>(accept: &str, configured: I, gzip: bool) -> Option<Encoding>
where
    I: IntoIterator<Item = &'a str>,
{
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

pub struct Encoder {
    inner: Option<Inner>,
}

fn zstd_level() -> i32 {
    std::env::var("ZSTD_LEVEL")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .map(|v| v.clamp(1, 19))
        .unwrap_or(3)
}

fn zstd_large_level() -> i32 {
    std::env::var("ZSTD_LARGE_LEVEL")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .map(|v| v.clamp(1, 19))
        .unwrap_or_else(zstd_level)
}

/// Back-reference windows dominate per-stream memory. A 2 MiB zstd window and
/// 4 MiB brotli window cost more than they return for a memory-constrained
/// edge proxy, so default to 512 KiB and allow an env override.
fn brotli_lgwin() -> u32 {
    static VALUE: OnceLock<u32> = OnceLock::new();
    *VALUE.get_or_init(|| {
        std::env::var("BROTLI_LGWIN")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .map(|value| value.clamp(10, 24))
            .unwrap_or(19)
    })
}

fn zstd_window_log() -> u32 {
    static VALUE: OnceLock<u32> = OnceLock::new();
    *VALUE.get_or_init(|| {
        std::env::var("ZSTD_WINDOW_LOG")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .map(|value| value.clamp(10, 23))
            .unwrap_or(19)
    })
}

/// Use a stronger level only when the body is large enough to amortize it.
/// Bodies under 3 MB keep the fast level. Larger bodies use the bulk level.
pub fn zstd_level_for(len: Option<u64>) -> i32 {
    pick_zstd_level(len, zstd_level(), zstd_large_level())
}

fn pick_zstd_level(len: Option<u64>, base: i32, large: i32) -> i32 {
    match len {
        Some(n) if n >= 3 * 1024 * 1024 => large,
        _ => base,
    }
}

enum Inner {
    Gzip(GzEncoder<Vec<u8>>),
    Deflate(ZlibEncoder<Vec<u8>>),
    Brotli(Box<CompressorWriter<Vec<u8>>>),
    Zstd(ZstdEncoder<'static, Vec<u8>>),
}

impl Encoder {
    pub fn new(encoding: Encoding) -> std::io::Result<Self> {
        Self::new_with_zstd_level(encoding, zstd_level())
    }

    pub fn new_with_zstd_level(encoding: Encoding, zstd_level: i32) -> std::io::Result<Self> {
        let inner = match encoding {
            Encoding::Gzip => Inner::Gzip(GzEncoder::new(
                Vec::with_capacity(OUT_RESERVE),
                FlateLevel::new(4),
            )),
            Encoding::Deflate => Inner::Deflate(ZlibEncoder::new(
                Vec::with_capacity(OUT_RESERVE),
                FlateLevel::new(4),
            )),
            Encoding::Brotli => Inner::Brotli(Box::new(CompressorWriter::new(
                Vec::with_capacity(OUT_RESERVE),
                32 * 1024,
                5,
                brotli_lgwin(),
            ))),
            Encoding::Zstd => {
                let mut encoder = ZstdEncoder::new(Vec::with_capacity(OUT_RESERVE), zstd_level)?;
                // Best-effort: older backends may reject a small window.
                let _ = encoder.window_log(zstd_window_log());
                Inner::Zstd(encoder)
            }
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
            let mut out = inner.write(input)?;
            out.extend(inner.finish()?);
            return Ok(out);
        }
        let Some(inner) = self.inner.as_mut() else {
            return Err(std::io::Error::other("encoder finished"));
        };
        inner.write(input)
    }
}

const OUT_RESERVE: usize = 32 * 1024;

fn take_out(buf: &mut Vec<u8>) -> Vec<u8> {
    let out = std::mem::take(buf);
    buf.reserve(OUT_RESERVE);
    out
}

impl Inner {
    /// Feed input and return only the bytes the encoder has actually
    /// produced. Do not flush here: zstd and brotli batch much better when
    /// they are allowed to fill their own buffers. Flushing on every HTTP
    /// chunk creates tiny blocks and wastes both ratio and CPU.
    fn write(&mut self, input: &[u8]) -> std::io::Result<Vec<u8>> {
        match self {
            Inner::Gzip(encoder) => {
                if !input.is_empty() {
                    encoder.write_all(input)?;
                }
                Ok(take_out(encoder.get_mut()))
            }
            Inner::Deflate(encoder) => {
                if !input.is_empty() {
                    encoder.write_all(input)?;
                }
                Ok(take_out(encoder.get_mut()))
            }
            Inner::Brotli(encoder) => {
                if !input.is_empty() {
                    encoder.write_all(input)?;
                }
                Ok(take_out(encoder.get_mut()))
            }
            Inner::Zstd(encoder) => {
                if !input.is_empty() {
                    encoder.write_all(input)?;
                }
                Ok(take_out(encoder.get_mut()))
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

/// Streaming zstd decoder. Used when an upstream sends zstd but the client
/// cannot decode it.
pub struct Decoder {
    inner: zstd::stream::raw::Decoder<'static>,
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {
            inner: zstd::stream::raw::Decoder::new()?,
            buf: vec![0u8; 64 * 1024],
        })
    }

    /// Decode a chunk. The decoder keeps its own state across calls. When
    /// `end` is true, drain any buffered output.
    pub fn decode(&mut self, input: &[u8], end: bool) -> std::io::Result<Vec<u8>> {
        use zstd::stream::raw::Operation;
        let Self { inner, buf } = self;
        let mut out = Vec::with_capacity(input.len().saturating_mul(3).max(4096));
        let mut rest = input;
        loop {
            let status = inner.run_on_buffers(rest, &mut buf[..])?;
            out.extend_from_slice(&buf[..status.bytes_written]);
            rest = &rest[status.bytes_read..];
            if rest.is_empty() || (status.bytes_read == 0 && status.bytes_written == 0) {
                break;
            }
        }
        if end {
            loop {
                let status = inner.run_on_buffers(&[], &mut buf[..])?;
                out.extend_from_slice(&buf[..status.bytes_written]);
                if status.bytes_written == 0 {
                    break;
                }
            }
        }
        Ok(out)
    }
}

/// Compression is only useful for text-like responses. Images, video, archives,
/// and already-encoded bodies are left untouched.
pub fn is_compressible(content_type: &str) -> bool {
    let ct = content_type.trim();
    if ct.is_empty() {
        return true;
    }
    // Never buffer an event stream. Compression wants to fill a block before
    // emitting, which would stall token-by-token responses.
    if ct
        .get(..17)
        .map(|prefix| prefix.eq_ignore_ascii_case("text/event-stream"))
        .unwrap_or(false)
    {
        return false;
    }
    ct.get(..5)
        .map(|prefix| prefix.eq_ignore_ascii_case("text/"))
        .unwrap_or(false)
        || contains_ignore_ascii_case(ct, "json")
        || contains_ignore_ascii_case(ct, "javascript")
        || contains_ignore_ascii_case(ct, "xml")
        || contains_ignore_ascii_case(ct, "svg")
        || contains_ignore_ascii_case(ct, "wasm")
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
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
    fn decodes_zstd_stream() {
        let mut encoder = Encoder::new(Encoding::Zstd).unwrap();
        let compressed = encoder.encode(b"hello world hello world", true).unwrap();
        let mid = compressed.len() / 2;
        let mut decoder = Decoder::new().unwrap();
        let mut out = decoder.decode(&compressed[..mid], false).unwrap();
        out.extend(decoder.decode(&compressed[mid..], true).unwrap());
        assert_eq!(out, b"hello world hello world");
    }

    #[test]
    fn batches_small_chunks_and_roundtrips() {
        let mut encoder = Encoder::new(Encoding::Zstd).unwrap();
        let mut compressed = Vec::new();
        for _ in 0..64 {
            compressed.extend(encoder.encode(&[b'a'; 1024], false).unwrap());
        }
        compressed.extend(encoder.encode(&[], true).unwrap());
        assert!(!compressed.is_empty());
        let mut decoder = Decoder::new().unwrap();
        let decoded = decoder.decode(&compressed, true).unwrap();
        assert_eq!(decoded.len(), 64 * 1024);
        assert_eq!(&decoded[..], &[b'a'; 64 * 1024][..]);
    }

    #[test]
    fn sse_is_not_compressible() {
        assert!(!is_compressible("text/event-stream"));
        assert!(!is_compressible("text/event-stream; charset=utf-8"));
        assert!(is_compressible("text/html"));
    }

    #[test]
    fn picks_zstd_level_at_three_mb() {
        let three = 3 * 1024 * 1024;
        assert_eq!(pick_zstd_level(Some(three - 1), 3, 5), 3);
        assert_eq!(pick_zstd_level(Some(three), 3, 5), 5);
        assert_eq!(pick_zstd_level(None, 3, 5), 3);
    }
}
