use bytes::{Bytes, BytesMut};
use http::{HeaderMap, HeaderName};
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CachedEncoding {
    Zstd,
    Gzip,
    Deflate,
    Brotli,
    Identity,
}

impl CachedEncoding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::Gzip => "gzip",
            Self::Deflate => "deflate",
            Self::Brotli => "br",
            Self::Identity => "identity",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("zstd") {
            Some(Self::Zstd)
        } else if value.eq_ignore_ascii_case("gzip") || value.eq_ignore_ascii_case("x-gzip") {
            Some(Self::Gzip)
        } else if value.eq_ignore_ascii_case("deflate") {
            Some(Self::Deflate)
        } else if value.eq_ignore_ascii_case("br") || value.eq_ignore_ascii_case("brotli") {
            Some(Self::Brotli)
        } else if value.is_empty() || value.eq_ignore_ascii_case("identity") {
            Some(Self::Identity)
        } else {
            None
        }
    }

    /// A response with `Content-Encoding: gzip, br` is not a single
    /// representation we know how to key, so reject it.
    pub fn from_header(value: &str) -> Option<Self> {
        if value.contains(',') {
            return None;
        }
        Self::parse(value)
    }
}

#[derive(Clone)]
pub struct CachedResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub stored_at: Instant,
    expires_at: Instant,
    /// Monotonic access order used by the LRU index.
    last_used: u64,
}

impl CachedResponse {
    pub fn new(
        status: u16,
        headers: Vec<(String, String)>,
        body: Bytes,
        stored_at: Instant,
        expires_at: Instant,
    ) -> Self {
        Self {
            status,
            headers,
            body,
            stored_at,
            expires_at,
            last_used: 0,
        }
    }

    #[cfg(test)]
    pub fn expires_at(&self) -> Instant {
        self.expires_at
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub struct CacheCandidate {
    pub host: String,
    pub uri: String,
    pub encoding: CachedEncoding,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub ttl: Duration,
    pub body: BytesMut,
    pub max_object: usize,
}

#[derive(Default, Clone, Copy)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub entries: usize,
    pub bytes: usize,
}

struct Inner {
    map: FxHashMap<String, CachedResponse>,
    /// Access sequence -> cache key, so eviction is O(log n) instead of
    /// scanning every entry on each insert.
    lru: BTreeMap<u64, String>,
    clock: u64,
    total: usize,
}

pub struct ResponseCache {
    enabled: bool,
    max_bytes: usize,
    max_object_bytes: usize,
    max_ttl: Duration,
    inner: Mutex<Inner>,
    negative: RwLock<FxHashMap<u64, Instant>>,
    negative_ttl: Duration,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
}

impl ResponseCache {
    pub fn from_env() -> Self {
        let enabled = std::env::var("CACHE_ENABLED")
            .map(|v| !matches!(v.as_str(), "0" | "false" | "no"))
            .unwrap_or(false);
        let max_bytes = env_usize("CACHE_MAX_BYTES", 32 * 1024 * 1024).max(1024 * 1024);
        let max_object_bytes =
            env_usize("CACHE_MAX_OBJECT_BYTES", 2 * 1024 * 1024).clamp(1024, max_bytes);
        let max_ttl =
            Duration::from_secs(env_usize("CACHE_MAX_TTL_SECS", 86_400).clamp(1, 86_400) as u64);
        let negative_ttl =
            Duration::from_secs(env_usize("CACHE_NEGATIVE_TTL_SECS", 60).clamp(1, 3600) as u64);
        Self {
            enabled,
            max_bytes,
            max_object_bytes,
            max_ttl,
            inner: Mutex::new(Inner {
                map: FxHashMap::default(),
                lru: BTreeMap::new(),
                clock: 0,
                total: 0,
            }),
            negative: RwLock::new(FxHashMap::default()),
            negative_ttl,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn max_object_bytes(&self) -> usize {
        self.max_object_bytes
    }

    /// Cheap guard for URLs the origin has already proven uncacheable. This
    /// keeps the full lookup (encoding negotiation and key construction) off
    /// the hot path for pages without Cache-Control.
    pub fn should_attempt(&self, host: &str, uri: &str) -> bool {
        if !self.enabled {
            return false;
        }
        let key = url_hash(host, uri);
        let now = Instant::now();
        let negative = match self.negative.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        !matches!(negative.get(&key), Some(until) if *until > now)
    }

    pub fn mark_uncacheable(&self, host: &str, uri: &str) {
        if !self.enabled {
            return;
        }
        let key = url_hash(host, uri);
        let now = Instant::now();
        let mut negative = match self.negative.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if negative.len() >= 8192 {
            negative.retain(|_, until| *until > now);
            if negative.len() >= 8192 {
                negative.clear();
            }
        }
        negative.insert(key, now + self.negative_ttl);
    }

    pub fn lookup(
        &self,
        host: &str,
        uri: &str,
        accept: &str,
        configured: &[String],
        gzip: bool,
    ) -> Option<CachedResponse> {
        if !self.enabled {
            return None;
        }
        let now = Instant::now();
        let candidates = candidate_encodings(configured, gzip, accept);
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        for encoding in candidates {
            let key = cache_key(host, uri, encoding);
            let expired = inner
                .map
                .get(&key)
                .map(|entry| entry.expires_at <= now)
                .unwrap_or(false);
            if expired {
                if let Some(removed) = inner.map.remove(&key) {
                    inner.total = inner.total.saturating_sub(removed.body.len());
                    inner.lru.remove(&removed.last_used);
                }
                continue;
            }
            if inner.map.contains_key(&key) {
                inner.clock += 1;
                let sequence = inner.clock;
                let (previous, response) = {
                    let entry = inner.map.get_mut(&key).expect("key checked above");
                    let previous = entry.last_used;
                    entry.last_used = sequence;
                    (previous, entry.clone())
                };
                inner.lru.remove(&previous);
                inner.lru.insert(sequence, key);
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Some(response);
            }
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    pub fn store(&self, candidate: CacheCandidate) {
        if !self.enabled || candidate.body.len() > self.max_object_bytes {
            return;
        }
        let ttl = candidate.ttl.min(self.max_ttl);
        if ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        let entry = CachedResponse {
            status: candidate.status,
            headers: candidate.headers,
            body: candidate.body.freeze(),
            stored_at: now,
            expires_at: now + ttl,
            last_used: 0,
        };
        self.insert_entry(&candidate.host, &candidate.uri, candidate.encoding, entry);
    }

    /// Insert an already-decoded response. S3 hits are served directly and
    /// deliberately never populate the memory cache.
    #[cfg(test)]
    pub fn insert(&self, host: &str, uri: &str, encoding: CachedEncoding, entry: CachedResponse) {
        if !self.enabled
            || entry.body.len() > self.max_object_bytes
            || entry.expires_at <= Instant::now()
        {
            return;
        }
        self.insert_entry(host, uri, encoding, entry);
    }

    fn insert_entry(&self, host: &str, uri: &str, encoding: CachedEncoding, entry: CachedResponse) {
        let key = cache_key(host, uri, encoding);
        if let Ok(mut negative) = self.negative.write() {
            negative.remove(&url_hash(host, uri));
        }
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let body_len = entry.body.len();
        inner.clock += 1;
        let sequence = inner.clock;
        let mut entry = entry;
        entry.last_used = sequence;
        let lru_key = key.clone();
        let replaced = inner.map.insert(key, entry);
        if let Some(old) = replaced {
            inner.total = inner.total.saturating_sub(old.body.len());
            inner.lru.remove(&old.last_used);
        }
        inner.lru.insert(sequence, lru_key);
        inner.total = inner.total.saturating_add(body_len);
        while inner.total > self.max_bytes && inner.map.len() > 1 {
            let Some((_, oldest)) = inner.lru.pop_first() else {
                break;
            };
            if let Some(removed) = inner.map.remove(&oldest) {
                inner.total = inner.total.saturating_sub(removed.body.len());
                self.evictions.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn stats(&self) -> CacheStats {
        let (entries, bytes) = match self.inner.lock() {
            Ok(guard) => (guard.map.len(), guard.total),
            Err(poisoned) => {
                let guard = poisoned.into_inner();
                (guard.map.len(), guard.total)
            }
        };
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            entries,
            bytes,
        }
    }

    /// Drop every cached response for one host and forget its negative-cache
    /// hints so the next request is fetched fresh. Returns the entry count.
    pub fn purge_domain(&self, host: &str) -> usize {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return 0;
        }
        let prefix = format!("{host}\u{1f}");
        let mut inner = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let stale: Vec<String> = inner
            .map
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .cloned()
            .collect();
        let mut purged = 0;
        for key in stale {
            if let Some(removed) = inner.map.remove(&key) {
                inner.total = inner.total.saturating_sub(removed.body.len());
                inner.lru.remove(&removed.last_used);
                purged += 1;
            }
        }
        if purged > 0 {
            if let Ok(mut negative) = self.negative.write() {
                negative.clear();
            }
        }
        purged
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

pub(crate) fn url_hash(host: &str, uri: &str) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    host.hash(&mut hasher);
    uri.hash(&mut hasher);
    hasher.finish()
}

fn cache_key(host: &str, uri: &str, encoding: CachedEncoding) -> String {
    format!("{host}\u{1f}{uri}\u{1f}{}", encoding.as_str())
}

pub(crate) fn candidate_encodings(
    configured: &[String],
    gzip: bool,
    accept: &str,
) -> Vec<CachedEncoding> {
    let mut out: Vec<CachedEncoding> = Vec::with_capacity(5);
    for item in configured {
        if let Some(encoding) = CachedEncoding::parse(item) {
            if encoding != CachedEncoding::Identity && !out.contains(&encoding) {
                out.push(encoding);
            }
        }
    }
    if out.is_empty() && gzip && !out.contains(&CachedEncoding::Gzip) {
        out.push(CachedEncoding::Gzip);
    }
    for encoding in [
        CachedEncoding::Zstd,
        CachedEncoding::Brotli,
        CachedEncoding::Gzip,
        CachedEncoding::Deflate,
    ] {
        if !out.contains(&encoding) {
            out.push(encoding);
        }
    }
    out.retain(|encoding| client_accepts(accept, *encoding));
    if accepts_identity(accept) {
        out.push(CachedEncoding::Identity);
    }
    out
}

fn client_accepts(accept: &str, encoding: CachedEncoding) -> bool {
    q_value(accept, encoding.as_str()).is_some()
}

fn q_value(accept: &str, target: &str) -> Option<f32> {
    let mut wildcard: Option<f32> = None;
    for part in accept.split(',') {
        let mut bits = part.trim().split(';');
        let name = bits.next().unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let mut q = 1.0f32;
        for param in bits {
            if let Some(value) = param.trim().strip_prefix("q=") {
                q = value.parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0);
            }
        }
        if name.eq_ignore_ascii_case(target) {
            return (q > 0.0).then_some(q);
        }
        if name == "*" {
            wildcard = Some(wildcard.map_or(q, |old: f32| old.max(q)));
        }
    }
    wildcard.filter(|q| *q > 0.0)
}

/// RFC 9110: identity is acceptable unless it is explicitly excluded, either
/// with `identity;q=0` or `*;q=0` and no identity override.
pub fn accepts_identity(accept: &str) -> bool {
    if accept.trim().is_empty() {
        return true;
    }
    let mut identity: Option<f32> = None;
    let mut wildcard: Option<f32> = None;
    for part in accept.split(',') {
        let mut bits = part.trim().split(';');
        let name = bits.next().unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let mut q = 1.0f32;
        for param in bits {
            if let Some(value) = param.trim().strip_prefix("q=") {
                q = value.parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0);
            }
        }
        if name.eq_ignore_ascii_case("identity") {
            identity = Some(q);
        } else if name == "*" {
            wildcard = Some(wildcard.map_or(q, |old: f32| old.max(q)));
        }
    }
    match identity {
        Some(q) => q > 0.0,
        None => wildcard.map(|q| q > 0.0).unwrap_or(true),
    }
}

/// Shared-cache request eligibility. Authorization is handled at response time
/// because a `public` response may still be stored for an authorized request.
pub fn request_allows_cache(headers: &HeaderMap) -> bool {
    if headers.contains_key("range") || headers.contains_key("upgrade") {
        return false;
    }
    if let Some(value) = headers.get("pragma").and_then(|v| v.to_str().ok()) {
        if contains_ignore_ascii_case(value, "no-cache") {
            return false;
        }
    }
    if let Some(value) = headers.get("cache-control").and_then(|v| v.to_str().ok()) {
        if contains_ignore_ascii_case(value, "no-store")
            || contains_ignore_ascii_case(value, "no-cache")
        {
            return false;
        }
    }
    if let Some(value) = headers.get("accept").and_then(|v| v.to_str().ok()) {
        if contains_ignore_ascii_case(value, "text/event-stream") {
            return false;
        }
    }
    true
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

#[derive(Default)]
struct Directives {
    public: bool,
    s_maxage: Option<u64>,
    max_age: Option<u64>,
    exclude: bool,
}

fn directives(headers: &HeaderMap) -> Directives {
    let mut out = Directives::default();
    for value in headers.get_all("cache-control").iter() {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for part in value.split(',') {
            let mut bits = part.trim().splitn(2, '=');
            let name = bits.next().unwrap_or("").trim();
            let raw = bits.next().unwrap_or("").trim().trim_matches('"');
            if name.eq_ignore_ascii_case("no-store")
                || name.eq_ignore_ascii_case("no-cache")
                || name.eq_ignore_ascii_case("private")
            {
                out.exclude = true;
            } else if name.eq_ignore_ascii_case("public") {
                out.public = true;
            } else if name.eq_ignore_ascii_case("s-maxage") {
                out.s_maxage = raw.parse().ok();
            } else if name.eq_ignore_ascii_case("max-age") {
                out.max_age = raw.parse().ok();
            }
        }
    }
    out
}

/// True when the origin explicitly set a positive max-age or s-maxage.
pub fn has_explicit_ttl(headers: &HeaderMap) -> bool {
    let parsed = directives(headers);
    parsed
        .s_maxage
        .or(parsed.max_age)
        .map(|ttl| ttl > 0)
        .unwrap_or(false)
}

/// Returns a TTL only for responses that are safe to serve to another client.
/// `default_ttl` is used when the origin omitted `Cache-Control`; it only
/// opts in for anonymous responses with no exclusion directive, which lets an
/// S3-selected static route be cached even when its origin sends no TTL.
pub fn response_policy_with_default(
    request_headers: &HeaderMap,
    response_headers: &HeaderMap,
    status: u16,
    method: &str,
    default_ttl: Option<Duration>,
) -> Option<Duration> {
    if method != "GET" || status != 200 {
        return None;
    }
    if response_headers.contains_key("set-cookie") {
        return None;
    }
    if !vary_allows_shared_cache(response_headers) {
        return None;
    }
    if let Some(content_type) = response_headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
    {
        if content_type
            .get(..17)
            .map(|prefix| prefix.eq_ignore_ascii_case("text/event-stream"))
            .unwrap_or(false)
        {
            return None;
        }
    }
    let parsed = directives(response_headers);
    if parsed.exclude {
        return None;
    }
    let authorized =
        request_headers.contains_key("authorization") || request_headers.contains_key("cookie");
    match parsed.s_maxage.or(parsed.max_age) {
        Some(ttl) => {
            if ttl == 0 {
                return None;
            }
            if authorized && !(parsed.public || parsed.s_maxage.is_some()) {
                return None;
            }
            Some(Duration::from_secs(ttl))
        }
        None => {
            if authorized {
                return None;
            }
            default_ttl.filter(|ttl| !ttl.is_zero())
        }
    }
}

/// Weak and strong validators compare by opaque tag, so `W/"x"` matches
/// `"x"` for conditional requests.
pub fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let etag = etag.strip_prefix("W/").unwrap_or(etag);
    if_none_match.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
    })
}

/// A shared cache can only key on Accept-Encoding. Any other Vary dimension
/// makes the entry unsafe to reuse for a different request.
pub fn vary_allows_shared_cache(headers: &HeaderMap) -> bool {
    for value in headers.get_all("vary").iter() {
        let Ok(value) = value.to_str() else {
            return false;
        };
        for part in value.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if !part.eq_ignore_ascii_case("accept-encoding") {
                return false;
            }
        }
    }
    true
}

pub fn store_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, value) in headers.iter() {
        if skip_header(name) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            out.push((name.as_str().to_string(), value.to_string()));
        }
    }
    out
}

fn skip_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "set-cookie"
            | "content-length"
            | "date"
            | "age"
            | "x-cache"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response_policy(
        request: &HeaderMap,
        response: &HeaderMap,
        status: u16,
        method: &str,
    ) -> Option<Duration> {
        response_policy_with_default(request, response, status, method, None)
    }

    fn test_cache() -> ResponseCache {
        let mut cache = ResponseCache::from_env();
        cache.enabled = true;
        cache
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        map
    }

    #[test]
    fn parses_single_encodings_and_rejects_stacks() {
        assert_eq!(
            CachedEncoding::from_header("zstd"),
            Some(CachedEncoding::Zstd)
        );
        assert_eq!(
            CachedEncoding::from_header(""),
            Some(CachedEncoding::Identity)
        );
        assert_eq!(CachedEncoding::from_header("gzip, br"), None);
    }

    #[test]
    fn identity_is_acceptable_by_default() {
        assert!(accepts_identity(""));
        assert!(accepts_identity("gzip"));
        assert!(accepts_identity("*"));
        assert!(!accepts_identity("identity;q=0"));
        assert!(!accepts_identity("*;q=0"));
        assert!(accepts_identity("*;q=0, identity;q=1"));
    }

    #[test]
    fn public_max_age_is_cacheable() {
        let resp = headers(&[
            ("cache-control", "public, max-age=600"),
            ("content-type", "text/html"),
        ]);
        let req = headers(&[("accept-encoding", "zstd")]);
        assert_eq!(
            response_policy(&req, &resp, 200, "GET"),
            Some(Duration::from_secs(600))
        );
    }

    #[test]
    fn default_ttl_is_only_used_for_anonymous_unmarked_responses() {
        let fallback = Some(Duration::from_secs(600));
        let bare = headers(&[("content-type", "text/html")]);
        let req = headers(&[]);
        assert_eq!(response_policy(&req, &bare, 200, "GET"), None);
        assert_eq!(
            response_policy_with_default(&req, &bare, 200, "GET", fallback),
            fallback
        );
        for directive in ["private", "no-store", "no-cache"] {
            let marked = headers(&[("cache-control", directive)]);
            assert_eq!(
                response_policy_with_default(&req, &marked, 200, "GET", fallback),
                None,
                "{directive} must win over the fallback"
            );
        }
        let authed = headers(&[("authorization", "Bearer x")]);
        assert_eq!(
            response_policy_with_default(&authed, &bare, 200, "GET", fallback),
            None
        );
        let explicit = headers(&[("cache-control", "public, max-age=60")]);
        assert_eq!(
            response_policy_with_default(&req, &explicit, 200, "GET", fallback),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn private_and_cookie_responses_are_not_cacheable() {
        let req = headers(&[]);
        let private = headers(&[("cache-control", "private, max-age=600")]);
        assert!(response_policy(&req, &private, 200, "GET").is_none());
        let cookie = headers(&[
            ("cache-control", "public, max-age=600"),
            ("set-cookie", "a=b"),
        ]);
        assert!(response_policy(&req, &cookie, 200, "GET").is_none());
        let vary = headers(&[("cache-control", "public, max-age=600"), ("vary", "cookie")]);
        assert!(response_policy(&req, &vary, 200, "GET").is_none());
    }

    #[test]
    fn authorized_requests_need_public_or_s_maxage() {
        let req = headers(&[("authorization", "Bearer x")]);
        let plain = headers(&[("cache-control", "max-age=600")]);
        assert!(response_policy(&req, &plain, 200, "GET").is_none());
        let public = headers(&[("cache-control", "public, max-age=600")]);
        assert!(response_policy(&req, &public, 200, "GET").is_some());
        let shared = headers(&[("cache-control", "s-maxage=600")]);
        assert!(response_policy(&req, &shared, 200, "GET").is_some());
    }

    #[test]
    fn stored_entries_expire_and_can_be_keyed_by_encoding() {
        let cache = test_cache();
        let candidate = CacheCandidate {
            host: "example.test".into(),
            uri: "/a.js".into(),
            encoding: CachedEncoding::Zstd,
            status: 200,
            headers: vec![("content-encoding".into(), "zstd".into())],
            ttl: Duration::from_secs(60),
            body: BytesMut::from(&b"hello"[..]),
            max_object: 1024,
        };
        cache.store(candidate);
        let hit = cache
            .lookup("example.test", "/a.js", "zstd", &["zstd".into()], false)
            .expect("cache hit");
        assert_eq!(hit.body, Bytes::from_static(b"hello"));
        assert!(cache
            .lookup("example.test", "/a.js", "gzip", &["zstd".into()], false)
            .is_none());
    }

    #[test]
    fn inserted_responses_are_promoted_and_can_expire() {
        let cache = test_cache();
        let now = Instant::now();
        cache.insert(
            "example.test",
            "/b.js",
            CachedEncoding::Gzip,
            CachedResponse::new(
                200,
                vec![("content-encoding".into(), "gzip".into())],
                Bytes::from_static(b"promoted"),
                now,
                now + Duration::from_secs(60),
            ),
        );
        let hit = cache
            .lookup("example.test", "/b.js", "gzip", &["gzip".into()], false)
            .expect("promoted hit");
        assert_eq!(hit.body, Bytes::from_static(b"promoted"));
        cache.insert(
            "example.test",
            "/stale.js",
            CachedEncoding::Gzip,
            CachedResponse::new(200, vec![], Bytes::from_static(b"stale"), now, now),
        );
        assert!(cache
            .lookup("example.test", "/stale.js", "gzip", &["gzip".into()], false)
            .is_none());
    }

    #[test]
    fn negative_cache_skips_only_the_marked_url() {
        let cache = test_cache();
        assert!(cache.should_attempt("example.test", "/"));
        cache.mark_uncacheable("example.test", "/");
        assert!(!cache.should_attempt("example.test", "/"));
        assert!(cache.should_attempt("example.test", "/other"));
        assert!(cache.should_attempt("other.test", "/"));
    }

    #[test]
    fn evicts_least_recently_used_entry() {
        let mut cache = test_cache();
        cache.max_bytes = 250;
        cache.max_object_bytes = 100;
        let candidate = |uri: &str| CacheCandidate {
            host: "example.test".into(),
            uri: uri.into(),
            encoding: CachedEncoding::Identity,
            status: 200,
            headers: vec![],
            ttl: Duration::from_secs(60),
            body: BytesMut::from(&[b'x'; 100][..]),
            max_object: 1024,
        };
        cache.store(candidate("/a"));
        cache.store(candidate("/b"));
        // Touch /a so /b becomes the least recently used entry.
        assert!(cache
            .lookup("example.test", "/a", "identity", &[], true)
            .is_some());
        cache.store(candidate("/c"));

        assert!(cache
            .lookup("example.test", "/a", "identity", &[], true)
            .is_some());
        assert!(cache
            .lookup("example.test", "/b", "identity", &[], true)
            .is_none());
        assert!(cache
            .lookup("example.test", "/c", "identity", &[], true)
            .is_some());
        assert_eq!(cache.stats().evictions, 1);
    }

    #[test]
    fn purges_only_the_requested_domain() {
        let cache = test_cache();
        let candidate = |host: &str, uri: &str| CacheCandidate {
            host: host.into(),
            uri: uri.into(),
            encoding: CachedEncoding::Identity,
            status: 200,
            headers: vec![],
            ttl: Duration::from_secs(60),
            body: BytesMut::from(&b"body"[..]),
            max_object: 1024,
        };
        cache.mark_uncacheable("a.test", "/negated");
        assert!(!cache.should_attempt("a.test", "/negated"));
        cache.store(candidate("a.test", "/one"));
        cache.store(candidate("a.test", "/two"));
        cache.store(candidate("b.test", "/one"));

        assert_eq!(cache.purge_domain("A.TEST"), 2);
        assert!(cache.should_attempt("a.test", "/negated"));
        assert!(cache
            .lookup("a.test", "/one", "identity", &[], true)
            .is_none());
        assert!(cache
            .lookup("b.test", "/one", "identity", &[], true)
            .is_some());
        assert_eq!(cache.stats().entries, 1);
        assert_eq!(cache.purge_domain("missing.test"), 0);
    }
}
