use crate::core::config::UpstreamConfig;
use crate::features::proxy::cache::{self, CachedEncoding, CachedResponse};
use crate::features::proxy::compress::{self, Encoding};
use bytes::Bytes;
use hmac::{Hmac, Mac};
use http::Method;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// CloudFront (and WAFs in front of it) can reject requests that carry no
/// `User-Agent`. reqwest does not set one by default, which turned every L2
/// read into a silent miss. Sign with a stable agent instead.
const USER_AGENT: &str = concat!("pingora-proxy/", env!("CARGO_PKG_VERSION"));

pub const S3_CONFIG_KEY: &str = "s3_cache";
pub const S3_CONFIG_FILE: &str = "/etc/pingora-proxy/s3-cache.json";

fn default_region() -> String {
    "ap-southeast-1".to_string()
}

fn default_prefix() -> String {
    "pingora-cache".to_string()
}

fn default_ttl_secs() -> u64 {
    86_400
}

fn default_max_object_bytes() -> usize {
    4 * 1024 * 1024
}

/// The `s3_cache` configuration section. It is stored in the control-plane
/// database and edited from the admin UI, never from environment variables.
#[derive(Clone, Serialize, Deserialize)]
pub struct S3CacheConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub bucket: String,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(default = "default_prefix")]
    pub prefix: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub cdn_base_url: String,
    #[serde(default)]
    pub path_style: bool,
    #[serde(default)]
    pub access_key: String,
    #[serde(default)]
    pub secret_key: String,
    #[serde(default)]
    pub session_token: String,
    #[serde(default = "default_ttl_secs")]
    pub ttl_secs: u64,
    #[serde(default = "default_max_object_bytes")]
    pub max_object_bytes: usize,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
}

impl Default for S3CacheConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bucket: String::new(),
            region: default_region(),
            prefix: default_prefix(),
            endpoint: String::new(),
            cdn_base_url: String::new(),
            path_style: false,
            access_key: String::new(),
            secret_key: String::new(),
            session_token: String::new(),
            ttl_secs: default_ttl_secs(),
            max_object_bytes: default_max_object_bytes(),
            hosts: Vec::new(),
            paths: Vec::new(),
            extensions: Vec::new(),
        }
    }
}

impl S3CacheConfig {
    /// Safe to hand to the admin UI: credentials are blanked.
    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        copy.secret_key.clear();
        copy.session_token.clear();
        copy
    }

    pub fn secret_set(&self) -> bool {
        !self.secret_key.is_empty()
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let bucket = self.bucket.trim();
        if bucket.is_empty() {
            return Err("bucket is required".to_string());
        }
        if bucket.contains('/') || bucket.chars().any(char::is_whitespace) {
            return Err("bucket must not contain '/' or whitespace".to_string());
        }
        if self.region.trim().is_empty() {
            return Err("region is required".to_string());
        }
        if self.access_key.trim().is_empty() || self.secret_key.trim().is_empty() {
            return Err("access key and secret key are required".to_string());
        }
        if self.hosts.is_empty() {
            return Err("at least one host pattern is required".to_string());
        }
        for host in &self.hosts {
            if host.is_empty()
                || host
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch == '/' || ch == ':')
            {
                return Err(format!("invalid host pattern: {host}"));
            }
        }
        if !self.endpoint.trim().is_empty() {
            let endpoint = self.endpoint.trim();
            let url = reqwest::Url::parse(endpoint)
                .map_err(|_| "endpoint must be a valid http(s) URL".to_string())?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err("endpoint must be a valid http(s) URL".to_string());
            }
            if url.path() != "/" && !url.path().is_empty() {
                return Err("endpoint must not include a path".to_string());
            }
        }
        if !self.cdn_base_url.trim().is_empty() {
            let cdn = self.cdn_base_url.trim();
            let url = reqwest::Url::parse(cdn)
                .map_err(|_| "cdn_base_url must be a valid http(s) URL".to_string())?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err("cdn_base_url must be a valid http(s) URL".to_string());
            }
            if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
                return Err("cdn_base_url must be an origin with no path".to_string());
            }
        }
        if !(1..=7 * 86_400).contains(&self.ttl_secs) {
            return Err("ttl_secs must be between 1 and 604800".to_string());
        }
        if !(64 * 1024..=64 * 1024 * 1024).contains(&self.max_object_bytes) {
            return Err("max_object_bytes must be between 65536 and 67108864".to_string());
        }
        Ok(())
    }
}

/// Load the section from the control-plane database, falling back to the
/// bootstrap JSON file. Invalid content is ignored, not fatal.
pub fn load_config(db: Option<&crate::core::store::Db>) -> S3CacheConfig {
    if let Some(db) = db {
        match db.load_setting(S3_CONFIG_KEY) {
            Ok(Some(data)) => match serde_json::from_str::<S3CacheConfig>(&data) {
                Ok(config) => return config,
                Err(error) => log::error!("ignoring invalid {S3_CONFIG_KEY} setting: {error}"),
            },
            Ok(None) => {}
            Err(error) => log::error!("cannot read {S3_CONFIG_KEY} setting: {error}"),
        }
    }
    std::fs::read_to_string(S3_CONFIG_FILE)
        .ok()
        .and_then(|data| serde_json::from_str::<S3CacheConfig>(&data).ok())
        .unwrap_or_default()
}

pub fn save_config(
    db: Option<&crate::core::store::Db>,
    config: &S3CacheConfig,
) -> Result<(), String> {
    config.validate()?;
    let json = serde_json::to_string_pretty(config).map_err(|error| error.to_string())?;
    if let Some(db) = db {
        db.save_setting(S3_CONFIG_KEY, &json)?;
    }
    if let Some(parent) = std::path::Path::new(S3_CONFIG_FILE).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(S3_CONFIG_FILE)
            .map_err(|error| format!("cannot write {S3_CONFIG_FILE}: {error}"))?;
        file.write_all(json.as_bytes())
            .map_err(|error| format!("cannot write {S3_CONFIG_FILE}: {error}"))?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(S3_CONFIG_FILE, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        std::fs::write(S3_CONFIG_FILE, json.as_bytes())
            .map_err(|error| format!("cannot write {S3_CONFIG_FILE}: {error}"))?;
    }
    Ok(())
}

#[derive(Clone, Copy, Default, Serialize)]
pub struct S3Stats {
    pub hits: u64,
    pub misses: u64,
    pub puts: u64,
    pub errors: u64,
}

#[derive(Clone)]
struct S3Config {
    bucket: String,
    region: String,
    prefix: String,
    endpoint: Option<String>,
    path_style: bool,
    access_key: String,
    secret_key: String,
    session_token: Option<String>,
    cdn_base_url: Option<String>,
    ttl: Duration,
    max_object_bytes: usize,
    hosts: Vec<String>,
    path_prefixes: Vec<String>,
    extensions: Vec<String>,
}

pub struct S3Cache {
    config: S3Config,
    http: reqwest::Client,
    backoff: Mutex<FxHashMap<u64, Instant>>,
    inflight: Mutex<FxHashSet<String>>,
    hits: AtomicU64,
    misses: AtomicU64,
    puts: AtomicU64,
    errors: AtomicU64,
}

impl S3Cache {
    /// Build a live cache from a validated config section. Returns `Ok(None)`
    /// when the section is disabled.
    pub fn from_config(config: &S3CacheConfig) -> Result<Option<Arc<Self>>, String> {
        config.validate()?;
        if !config.enabled {
            return Ok(None);
        }
        let hosts = config
            .hosts
            .iter()
            .map(|host| host.trim().to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect::<Vec<_>>();
        let path_prefixes = config
            .paths
            .iter()
            .map(|value| {
                let value = value.trim().to_string();
                if value.starts_with('/') {
                    value
                } else {
                    format!("/{value}")
                }
            })
            .filter(|value| value != "/")
            .collect::<Vec<_>>();
        let extensions = config
            .extensions
            .iter()
            .map(|value| {
                let value = value.trim().to_ascii_lowercase();
                if value.starts_with('.') {
                    value
                } else {
                    format!(".{value}")
                }
            })
            .filter(|value| value.len() > 1)
            .collect::<Vec<_>>();
        let endpoint = Some(config.endpoint.trim().to_string()).filter(|value| !value.is_empty());
        let cdn_base_url = Some(config.cdn_base_url.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty());
        let path_style = config.path_style
            || endpoint
                .as_ref()
                .map(|value| !value.contains("amazonaws.com"))
                .unwrap_or(false);
        let internal = S3Config {
            bucket: config.bucket.trim().to_string(),
            region: config.region.trim().to_string(),
            prefix: sanitize_prefix(&config.prefix),
            endpoint,
            cdn_base_url,
            path_style,
            access_key: config.access_key.trim().to_string(),
            secret_key: config.secret_key.trim().to_string(),
            session_token: Some(config.session_token.trim().to_string())
                .filter(|value| !value.is_empty()),
            ttl: Duration::from_secs(config.ttl_secs.clamp(1, 7 * 86_400)),
            max_object_bytes: config.max_object_bytes.clamp(64 * 1024, 64 * 1024 * 1024),
            hosts,
            path_prefixes,
            extensions,
        };
        log::info!(
            "S3 cache enabled: bucket={} region={} hosts={} paths={} extensions={} cdn={}",
            internal.bucket,
            internal.region,
            internal.hosts.join(","),
            if internal.path_prefixes.is_empty() {
                "*".to_string()
            } else {
                internal.path_prefixes.join(",")
            },
            if internal.extensions.is_empty() {
                "*".to_string()
            } else {
                internal.extensions.join(",")
            },
            internal.cdn_base_url.as_deref().unwrap_or("-")
        );
        Self::new(internal).map(Arc::new).map(Some)
    }

    fn new(config: S3Config) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(900))
            .user_agent(USER_AGENT)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            config,
            http,
            backoff: Mutex::new(FxHashMap::default()),
            inflight: Mutex::new(FxHashSet::default()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            puts: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        })
    }

    pub fn matches(&self, host: &str, path: &str) -> bool {
        if !self
            .config
            .hosts
            .iter()
            .any(|pattern| host_matches(pattern, host))
        {
            return false;
        }
        if !self.config.path_prefixes.is_empty()
            && !self
                .config
                .path_prefixes
                .iter()
                .any(|prefix| path.starts_with(prefix))
        {
            return false;
        }
        if !self.config.extensions.is_empty()
            && !self
                .config
                .extensions
                .iter()
                .any(|extension| path_ends_with_ignore_case(path, extension))
        {
            return false;
        }
        true
    }

    pub async fn fetch(
        &self,
        host: &str,
        uri: &str,
        accept: &str,
        cfg: &UpstreamConfig,
    ) -> Option<CachedResponse> {
        let path = uri.split('?').next().unwrap_or(uri);
        if !self.matches(host, path) {
            return None;
        }
        let url_key = cache::url_hash(host, uri);
        if self.in_backoff(url_key) {
            return None;
        }
        let preferred = predicted_encoding(cfg, accept);
        let key = self.object_key(host, uri, preferred);
        let result = match &self.config.cdn_base_url {
            Some(base) => self.get_cloudfront(base, &key, preferred).await,
            None => self.get_object(&key).await,
        };
        match result {
            Ok(Some(object)) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Some(object);
            }
            Ok(None) => {}
            Err(error) => {
                self.errors.fetch_add(1, Ordering::Relaxed);
                log::warn!("S3 L2 GET failed for {key}: {error}");
                self.set_backoff(url_key, Duration::from_secs(30));
                return None;
            }
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        log::debug!(
            "S3 L2 miss host={host} uri={uri} enc={} key={key}",
            preferred.as_str()
        );
        self.set_backoff(url_key, Duration::from_secs(5));
        None
    }

    /// Schedule an upload without blocking the response path. Duplicate
    /// uploads of the same key are collapsed.
    pub fn enqueue_put(self: &Arc<Self>, candidate: &cache::CacheCandidate) {
        if candidate.status != 200 || candidate.body.len() > self.config.max_object_bytes {
            return;
        }
        let path = candidate.uri.split('?').next().unwrap_or(&candidate.uri);
        if !self.matches(&candidate.host, path) {
            return;
        }
        let key = self.object_key(&candidate.host, &candidate.uri, candidate.encoding);
        {
            let mut inflight = match self.inflight.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if !inflight.insert(key.clone()) {
                return;
            }
        }
        let body = candidate.body.clone().freeze();
        let value_of = |name: &str| {
            let values = candidate
                .headers
                .iter()
                .filter(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>();
            if values.is_empty() {
                None
            } else {
                Some(values.join(", "))
            }
        };
        let mut headers = Vec::new();
        if let Some(value) = value_of("content-type") {
            headers.push(("Content-Type".to_string(), value));
        }
        if let Some(value) = value_of("content-encoding") {
            headers.push(("Content-Encoding".to_string(), value));
        }
        // CloudFront must expire its edge copy on the same schedule as the
        // object TTL. Keeping the origin's longer max-age made the edge serve
        // copies whose stored metadata had already expired, so every request
        // looked like a miss.
        let ttl = candidate.ttl.min(self.config.ttl);
        let cache_control = value_of("cache-control")
            .map(|value| capped_cache_control(&value, ttl))
            .unwrap_or_else(|| format!("public, max-age={}", ttl.as_secs()));
        headers.push(("Cache-Control".to_string(), cache_control));
        if let Some(value) = value_of("etag") {
            headers.push(("x-amz-meta-origin-etag".to_string(), value));
        }
        if let Some(value) = value_of("vary") {
            headers.push(("x-amz-meta-vary".to_string(), value));
        }
        headers.push(("x-amz-meta-host".to_string(), candidate.host.clone()));
        headers.push(("x-amz-meta-uri".to_string(), candidate.uri.clone()));
        let this = Arc::clone(self);
        let url_key = cache::url_hash(&candidate.host, &candidate.uri);
        tokio::spawn(async move {
            let result = this.put_object(&key, body, headers, ttl).await;
            match result {
                Ok(()) => {
                    this.puts.fetch_add(1, Ordering::Relaxed);
                    this.clear_backoff(url_key);
                }
                Err(error) => {
                    this.errors.fetch_add(1, Ordering::Relaxed);
                    log::warn!("S3 PUT failed for {key}: {error}");
                }
            }
            if let Ok(mut inflight) = this.inflight.lock() {
                inflight.remove(&key);
            }
        });
    }

    pub fn cdn_enabled(&self) -> bool {
        self.config.cdn_base_url.is_some()
    }

    pub fn max_object_bytes(&self) -> usize {
        self.config.max_object_bytes
    }

    /// TTL applied when a selected origin omits `Cache-Control`.
    pub fn default_ttl(&self) -> Duration {
        self.config.ttl
    }

    pub fn stats(&self) -> S3Stats {
        S3Stats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            puts: self.puts.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
        }
    }

    fn object_key(&self, host: &str, uri: &str, encoding: CachedEncoding) -> String {
        let digest = Sha256::digest(format!("{host}\0{uri}").as_bytes());
        let hash = hex::encode(&digest[..16]);
        let host = sanitize_key_part(host);
        format!(
            "{}/{}/{}/{}",
            self.config.prefix,
            host,
            hash,
            encoding.as_str()
        )
    }

    fn in_backoff(&self, key: u64) -> bool {
        let now = Instant::now();
        let backoff = match self.backoff.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        backoff.get(&key).map(|until| *until > now).unwrap_or(false)
    }

    fn set_backoff(&self, key: u64, duration: Duration) {
        let mut backoff = match self.backoff.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if backoff.len() > 8192 {
            backoff.clear();
        }
        backoff.insert(key, Instant::now() + duration);
    }

    fn clear_backoff(&self, key: u64) {
        if let Ok(mut backoff) = self.backoff.lock() {
            backoff.remove(&key);
        }
    }

    async fn put_object(
        &self,
        key: &str,
        body: Bytes,
        mut headers: Vec<(String, String)>,
        ttl: Duration,
    ) -> Result<(), String> {
        let payload_hash = hex::encode(Sha256::digest(&body));
        let now = unix_secs();
        headers.push(("x-amz-meta-stored-at".to_string(), now.to_string()));
        headers.push((
            "x-amz-meta-expires-at".to_string(),
            now.saturating_add(ttl.as_secs()).to_string(),
        ));
        let request = self.signed_request(Method::PUT, key, &payload_hash, &headers)?;
        let response = request
            .timeout(Duration::from_secs(10))
            .body(body)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().is_success() {
            return Ok(());
        }
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        Err(format!(
            "PUT {status}: {}",
            text.chars().take(200).collect::<String>()
        ))
    }

    async fn get_cloudfront(
        &self,
        base: &str,
        key: &str,
        encoding: CachedEncoding,
    ) -> Result<Option<CachedResponse>, String> {
        let url = format!("{base}/{key}");
        let response = self
            .http
            .get(&url)
            .header("accept-encoding", encoding.as_str())
            .timeout(Duration::from_millis(1200))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        log::debug!(
            "CDN GET {url} -> {} server={:?} x-cache={:?} ce={:?} expires={:?}",
            response.status(),
            response.headers().get("server"),
            response.headers().get("x-cache"),
            response.headers().get("content-encoding"),
            response.headers().get("x-amz-meta-expires-at"),
        );
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if response.status() == reqwest::StatusCode::FORBIDDEN {
            // A missing object reaches CloudFront as an S3 403. An edge or WAF
            // denial also returns 403, but it is answered by CloudFront itself,
            // so keep that visible instead of counting it as a cold miss.
            if cdn_edge_denial(response.headers()) {
                let cache = response
                    .headers()
                    .get("x-cache")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("-");
                return Err(format!("CDN GET 403 (edge denial, x-cache={cache})"));
            }
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(format!("CDN GET {}", response.status()));
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(|value| value.to_string())
        };
        let content_encoding = header("content-encoding")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match encoding {
            CachedEncoding::Identity => {
                if !content_encoding.is_empty() {
                    return Ok(None);
                }
            }
            other if content_encoding == other.as_str() => {}
            _ => return Ok(None),
        }
        let age = header("age")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        // The edge copy's `Age` and `Cache-Control` describe the freshness of
        // the body that CloudFront just returned. Prefer them over the object's
        // stored metadata: a stale edge copy can carry an already-expired
        // `x-amz-meta-expires-at`, which used to turn every request into a miss
        // until the edge TTL ran out.
        let remaining = header("cache-control")
            .as_deref()
            .and_then(cache_control_max_age)
            .map(|ttl| ttl.saturating_sub(age))
            .or_else(|| {
                header("x-amz-meta-expires-at")
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(|expires| expires.saturating_sub(unix_secs()))
            })
            .unwrap_or(300);
        if remaining == 0 {
            return Ok(None);
        }
        let mut headers = Vec::new();
        for name in ["content-type", "content-encoding", "cache-control", "etag"] {
            if let Some(value) = header(name) {
                let name = match name {
                    "content-type" => "Content-Type",
                    "content-encoding" => "Content-Encoding",
                    "cache-control" => "Cache-Control",
                    _ => "ETag",
                };
                headers.push((name.to_string(), value));
            }
        }
        headers.push(("Vary".to_string(), "Accept-Encoding".to_string()));
        let body = response.bytes().await.map_err(|error| error.to_string())?;
        let now = Instant::now();
        let stored_at = now
            .checked_sub(Duration::from_secs(age))
            .unwrap_or_else(Instant::now);
        Ok(Some(CachedResponse::new(
            200,
            headers,
            body,
            stored_at,
            now + Duration::from_secs(remaining),
        )))
    }

    async fn get_object(&self, key: &str) -> Result<Option<CachedResponse>, String> {
        let request = self.signed_request(Method::GET, key, EMPTY_SHA256, &[])?;
        let response = request
            .timeout(Duration::from_millis(1200))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if response.status() == reqwest::StatusCode::FORBIDDEN {
            // A missing object returns AccessDenied when the key cannot list
            // the bucket. Bad credentials look similar, but their error code
            // is unambiguous and worth surfacing in the error counter.
            let body = response.text().await.unwrap_or_default();
            if auth_failure(&body) {
                return Err(format!("GET 403: {}", error_code(&body)));
            }
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(format!("GET {}", response.status()));
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(|value| value.to_string())
        };
        let content_type = header("content-type");
        let content_encoding = header("content-encoding");
        let cache_control = header("cache-control");
        let vary = header("x-amz-meta-vary");
        let etag = header("x-amz-meta-origin-etag").or_else(|| header("etag"));
        let stored_at = header("x-amz-meta-stored-at")
            .and_then(|value| value.parse::<u64>().ok())
            .map(|stored| {
                let age = unix_secs().saturating_sub(stored);
                Instant::now()
                    .checked_sub(Duration::from_secs(age))
                    .unwrap_or_else(Instant::now)
            })
            .unwrap_or_else(Instant::now);
        let expires_at = header("x-amz-meta-expires-at")
            .and_then(|value| value.parse::<u64>().ok())
            .map(|expires| {
                let remaining = expires.saturating_sub(unix_secs());
                Instant::now() + Duration::from_secs(remaining)
            })
            .unwrap_or_else(Instant::now);
        // Expired objects are common after a TTL rollover. Do not pull the
        // body down just to throw it away.
        if expires_at <= Instant::now() {
            return Ok(None);
        }
        let body = response.bytes().await.map_err(|error| error.to_string())?;
        let mut headers = Vec::new();
        if let Some(value) = content_type {
            headers.push(("Content-Type".to_string(), value));
        }
        if let Some(value) = content_encoding {
            headers.push(("Content-Encoding".to_string(), value));
        }
        if let Some(value) = cache_control {
            headers.push(("Cache-Control".to_string(), value));
        }
        if let Some(value) = etag {
            headers.push(("ETag".to_string(), value));
        }
        if let Some(value) = vary {
            headers.push(("Vary".to_string(), value));
        }
        Ok(Some(CachedResponse::new(
            200, headers, body, stored_at, expires_at,
        )))
    }

    fn signed_request(
        &self,
        method: Method,
        key: &str,
        payload_hash: &str,
        extra_headers: &[(String, String)],
    ) -> Result<reqwest::RequestBuilder, String> {
        self.signed_request_with_query(method, key, payload_hash, extra_headers, &[])
    }

    fn signed_request_with_query(
        &self,
        method: Method,
        key: &str,
        payload_hash: &str,
        extra_headers: &[(String, String)],
        query: &[(String, String)],
    ) -> Result<reqwest::RequestBuilder, String> {
        let (url, host, path) = self.target(key)?;
        let canonical_query = canonical_query(query);
        let (date, amz_date) = utc_now();
        let mut signed: Vec<(String, String)> = vec![
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), payload_hash.to_string()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];
        if let Some(token) = &self.config.session_token {
            signed.push(("x-amz-security-token".to_string(), token.clone()));
        }
        for (name, value) in extra_headers {
            if name.to_ascii_lowercase().starts_with("x-amz-") {
                signed.push((name.to_ascii_lowercase(), value.trim().to_string()));
            }
        }
        signed.sort_by(|left, right| left.0.cmp(&right.0));
        let canonical_headers = signed
            .iter()
            .map(|(name, value)| format!("{name}:{value}\n"))
            .collect::<String>();
        let signed_headers = signed
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(";");
        let canonical_request = format!(
            "{method}\n{path}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{date}/{}/s3/aws4_request\n{}",
            self.config.region,
            hex::encode(Sha256::digest(canonical_request.as_bytes()))
        );
        let signing_key = signing_key(&self.config.secret_key, &date, &self.config.region, "s3");
        let signature = hex::encode(hmac(&signing_key, string_to_sign.as_bytes()));
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{}/{}/s3/aws4_request, SignedHeaders={signed_headers}, Signature={signature}",
            self.config.access_key, date, self.config.region
        );
        let url = if canonical_query.is_empty() {
            url
        } else {
            format!("{url}?{canonical_query}")
        };
        let mut request = self
            .http
            .request(method, &url)
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", amz_date)
            .header("authorization", authorization);
        if let Some(token) = &self.config.session_token {
            request = request.header("x-amz-security-token", token);
        }
        for (name, value) in extra_headers {
            if name.eq_ignore_ascii_case("host")
                || name.eq_ignore_ascii_case("x-amz-content-sha256")
                || name.eq_ignore_ascii_case("x-amz-date")
                || name.eq_ignore_ascii_case("authorization")
                || name.eq_ignore_ascii_case("x-amz-security-token")
            {
                continue;
            }
            request = request.header(name.as_str(), value.as_str());
        }
        Ok(request)
    }

    fn target(&self, key: &str) -> Result<(String, String, String), String> {
        if let Some(endpoint) = &self.config.endpoint {
            let url = reqwest::Url::parse(endpoint).map_err(|error| error.to_string())?;
            let scheme = url.scheme();
            let host = url
                .host_str()
                .ok_or_else(|| "invalid S3 endpoint host".to_string())?
                .to_string();
            let port = url
                .port()
                .map(|port| format!(":{port}"))
                .unwrap_or_default();
            let host = format!("{host}{port}");
            if self.config.path_style {
                let path = if key.is_empty() {
                    format!("/{}", self.config.bucket)
                } else {
                    format!("/{}/{}", self.config.bucket, key)
                };
                Ok((format!("{scheme}://{host}{path}"), host, path))
            } else {
                let host = format!("{}.{}", self.config.bucket, host);
                Ok((format!("{scheme}://{host}/{key}"), host, format!("/{key}")))
            }
        } else if self.config.path_style {
            let host = format!("s3.{}.amazonaws.com", self.config.region);
            let path = if key.is_empty() {
                format!("/{}", self.config.bucket)
            } else {
                format!("/{}/{}", self.config.bucket, key)
            };
            Ok((format!("https://{host}{path}"), host, path))
        } else {
            let host = format!(
                "{}.s3.{}.amazonaws.com",
                self.config.bucket, self.config.region
            );
            Ok((format!("https://{host}/{key}"), host, format!("/{key}")))
        }
    }

    /// Delete every object under this host's prefix. Returns the count.
    pub async fn purge_domain(&self, host: &str) -> Result<usize, String> {
        let host = sanitize_key_part(&host.trim().to_ascii_lowercase());
        if host.is_empty() {
            return Ok(0);
        }
        let prefix = format!("{}/{host}/", self.config.prefix);
        let mut token: Option<String> = None;
        let mut deleted = 0;
        loop {
            let (keys, next) = self.list_keys(&prefix, token.as_deref()).await?;
            for key in keys {
                self.delete_object(&key).await?;
                deleted += 1;
            }
            match next {
                Some(next) if !next.is_empty() => token = Some(next),
                _ => break,
            }
        }
        Ok(deleted)
    }

    async fn list_keys(
        &self,
        prefix: &str,
        token: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), String> {
        let mut query = vec![
            ("list-type".to_string(), "2".to_string()),
            ("max-keys".to_string(), "1000".to_string()),
            ("prefix".to_string(), prefix.to_string()),
        ];
        if let Some(token) = token {
            query.push(("continuation-token".to_string(), token.to_string()));
        }
        let request = self.signed_request_with_query(Method::GET, "", EMPTY_SHA256, &[], &query)?;
        let response = request
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(format!(
                "LIST {status}: {}",
                text.chars().take(200).collect::<String>()
            ));
        }
        let body = response.text().await.map_err(|error| error.to_string())?;
        let keys = xml_tag_values(&body, "Key");
        let next = xml_tag_value(&body, "NextContinuationToken");
        Ok((keys, next))
    }

    async fn delete_object(&self, key: &str) -> Result<(), String> {
        let request = self.signed_request(Method::DELETE, key, EMPTY_SHA256, &[])?;
        let response = request
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        Err(format!(
            "DELETE {status}: {}",
            text.chars().take(200).collect::<String>()
        ))
    }
}

/// Sorted, RFC 3986-encoded query string used by SigV4 canonical requests.
fn canonical_query(query: &[(String, String)]) -> String {
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(key, value)| (uri_encode(key), uri_encode(value)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn uri_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn xml_tag_values(body: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(&close) else {
            break;
        };
        let value = &after[..end];
        if tag == "Key" || tag == "NextContinuationToken" {
            out.push(value.to_string());
        }
        rest = &after[end + close.len()..];
    }
    out
}

fn xml_tag_value(body: &str, tag: &str) -> Option<String> {
    xml_tag_values(body, tag).into_iter().next()
}

fn predicted_encoding(cfg: &UpstreamConfig, accept: &str) -> CachedEncoding {
    let negotiated = if cfg.wireguard {
        compress::negotiate_strs(accept, &["zstd"], false)
            .or_else(|| compress::negotiate_strs(accept, &["gzip", "br"], false))
    } else {
        compress::negotiate(accept, &cfg.compression, cfg.gzip)
    };
    match negotiated {
        Some(Encoding::Zstd) => CachedEncoding::Zstd,
        Some(Encoding::Gzip) => CachedEncoding::Gzip,
        Some(Encoding::Deflate) => CachedEncoding::Deflate,
        Some(Encoding::Brotli) => CachedEncoding::Brotli,
        None => CachedEncoding::Identity,
    }
}

fn sanitize_prefix(prefix: &str) -> String {
    let prefix = prefix.trim().trim_matches('/');
    let prefix = prefix
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '/') {
                ch
            } else {
                '-'
            }
        })
        .collect::<String>();
    if prefix.is_empty() {
        "pingora-cache".to_string()
    } else {
        prefix
    }
}

fn sanitize_key_part(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn host_matches(pattern: &str, host: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(suffix) = pattern.strip_prefix("*.") {
        return host.len() > suffix.len() && host.ends_with(suffix);
    }
    pattern.eq_ignore_ascii_case(host)
}

fn path_ends_with_ignore_case(path: &str, suffix: &str) -> bool {
    path.len() >= suffix.len() && path[path.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// A missing object reaches CloudFront as an S3 403 (`server: AmazonS3`).
/// A WAF or edge denial is answered by CloudFront itself, so it must not be
/// mistaken for a cold cache miss.
fn cdn_edge_denial(headers: &http::HeaderMap) -> bool {
    !headers
        .get("server")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.eq_ignore_ascii_case("AmazonS3"))
        .unwrap_or(false)
}

fn cache_control_max_age(value: &str) -> Option<u64> {
    for part in value.split(',') {
        let part = part.trim();
        let Some(rest) = part.strip_prefix("max-age=") else {
            continue;
        };
        return rest.trim().trim_matches('"').parse::<u64>().ok();
    }
    None
}

/// Keep client and edge caching in sync with the object TTL. The value is
/// replayed on cache hits, so it must never exceed `ttl`.
fn capped_cache_control(original: &str, ttl: Duration) -> String {
    let mut value = format!("public, max-age={}", ttl.as_secs());
    if original.to_ascii_lowercase().contains("immutable") {
        value.push_str(", immutable");
    }
    value
}

fn auth_failure(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    body.contains("invalidaccesskeyid")
        || body.contains("signaturedoesnotmatch")
        || body.contains("expiredtoken")
        || body.contains("tokenrefreshrequired")
}

fn error_code(body: &str) -> String {
    let lower = body.to_ascii_lowercase();
    for code in [
        "InvalidAccessKeyId",
        "SignatureDoesNotMatch",
        "ExpiredToken",
        "TokenRefreshRequired",
    ] {
        if lower.contains(&code.to_ascii_lowercase()) {
            return code.to_string();
        }
    }
    "AccessDenied".to_string()
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
    let date_key = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let region_key = hmac(&date_key, region.as_bytes());
    let service_key = hmac(&region_key, service.as_bytes());
    hmac(&service_key, b"aws4_request")
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn utc_now() -> (String, String) {
    let secs = unix_secs();
    let days = (secs / 86_400) as i64;
    let remainder = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let date = format!("{year:04}{month:02}{day:02}");
    let time = format!(
        "{:02}{:02}{:02}",
        remainder / 3600,
        (remainder % 3600) / 60,
        remainder % 60
    );
    (date.clone(), format!("{date}T{time}Z"))
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cache_control_max_age() {
        assert_eq!(cache_control_max_age("public, max-age=600"), Some(600));
        assert_eq!(cache_control_max_age("s-maxage=60, max-age=120"), Some(120));
        assert_eq!(cache_control_max_age("no-store"), None);
    }

    #[test]
    fn caps_stored_cache_control_to_the_object_ttl() {
        assert_eq!(
            capped_cache_control("public, max-age=31536000, immutable", Duration::from_secs(86_400)),
            "public, max-age=86400, immutable"
        );
        assert_eq!(
            capped_cache_control("max-age=60", Duration::from_secs(600)),
            "public, max-age=600"
        );
    }

    #[test]
    fn distinguishes_missing_objects_from_bad_credentials() {
        assert!(!auth_failure(
            "<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>"
        ));
        assert!(auth_failure(
            "<Error><Code>InvalidAccessKeyId</Code></Error>"
        ));
        assert!(auth_failure(
            "<Error><Code>SignatureDoesNotMatch</Code></Error>"
        ));
        assert_eq!(
            error_code("<Error><Code>SignatureDoesNotMatch</Code></Error>"),
            "SignatureDoesNotMatch"
        );
    }

    #[test]
    fn distinguishes_cdn_edge_denials_from_missing_objects() {
        let mut headers = http::HeaderMap::new();
        headers.insert("server", "AmazonS3".parse().unwrap());
        assert!(!cdn_edge_denial(&headers));
        headers.insert("server", "CloudFront".parse().unwrap());
        assert!(cdn_edge_denial(&headers));
        assert!(cdn_edge_denial(&http::HeaderMap::new()));
    }

    #[test]
    fn config_section_round_trips_and_redacts_secrets() {
        let json = r#"{
            "enabled": true,
            "bucket": "cache-bucket",
            "region": "ap-southeast-1",
            "hosts": ["*.example.test"],
            "access_key": "AKIAEXAMPLE",
            "secret_key": "very-secret",
            "session_token": "token"
        }"#;
        let config: S3CacheConfig = serde_json::from_str(json).unwrap();
        assert!(config.validate().is_ok());
        assert_eq!(config.prefix, "pingora-cache");
        assert_eq!(config.ttl_secs, 86_400);
        assert!(config.secret_set());
        let redacted = config.redacted();
        assert!(redacted.secret_key.is_empty());
        assert!(redacted.session_token.is_empty());
        assert!(!redacted.secret_set());
        let encoded = serde_json::to_string(&redacted).unwrap();
        assert!(!encoded.contains("very-secret"));
        assert!(!encoded.contains("\"token\""));
    }

    #[test]
    fn config_validation_catches_missing_scope_and_credentials() {
        let disabled = S3CacheConfig::default();
        assert!(disabled.validate().is_ok());
        let mut config = S3CacheConfig {
            enabled: true,
            ..S3CacheConfig::default()
        };
        assert!(config.validate().is_err());
        config.bucket = "bucket".into();
        config.access_key = "key".into();
        config.secret_key = "secret".into();
        config.hosts = vec!["bad host".into()];
        assert!(config.validate().is_err());
        config.hosts = vec!["*.example.test".into()];
        assert!(config.validate().is_ok());
        config.endpoint = "https://s3.example.test/prefix".into();
        assert!(config.validate().is_err());
        config.endpoint.clear();
        config.cdn_base_url = "https://cdn.example.test/path".into();
        assert!(config.validate().is_err());
        config.cdn_base_url = "https://cdn.example.test".into();
        assert!(config.validate().is_ok());
        config.cdn_base_url.clear();
        config.ttl_secs = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn config_normalizes_scope_and_caps_limits() {
        let config = S3CacheConfig {
            enabled: true,
            bucket: " bucket ".into(),
            access_key: "key".into(),
            secret_key: "secret".into(),
            hosts: vec!["*.Example.Test".into()],
            paths: vec!["assets/".into()],
            extensions: vec!["JS".into(), ".".into()],
            ttl_secs: 7 * 86_400,
            max_object_bytes: 64 * 1024 * 1024,
            ..S3CacheConfig::default()
        };
        let cache = S3Cache::from_config(&config)
            .unwrap()
            .expect("enabled config builds");
        assert!(cache.matches("cdn.example.test", "/assets/app.js"));
        assert!(!cache.matches("cdn.example.test", "/other/app.js"));
        assert_eq!(cache.config.ttl, Duration::from_secs(7 * 86_400));
        assert_eq!(cache.max_object_bytes(), 64 * 1024 * 1024);
    }

    #[test]
    fn disabled_config_does_not_build_a_cache() {
        let config = S3CacheConfig {
            enabled: false,
            ..S3CacheConfig::default()
        };
        assert!(S3Cache::from_config(&config).unwrap().is_none());
    }

    #[test]
    fn host_patterns_match() {
        assert!(host_matches("pdf.herlangga.web.id", "pdf.herlangga.web.id"));
        assert!(host_matches("*.herlangga.web.id", "pdf.herlangga.web.id"));
        assert!(!host_matches("*.herlangga.web.id", "herlangga.web.id"));
        assert!(!host_matches(
            "pdf.herlangga.web.id",
            "n8n.herlangga.web.id"
        ));
        assert!(host_matches("*", "anything"));
    }

    #[test]
    fn canonical_query_sorts_and_encodes() {
        let query = vec![
            ("prefix".to_string(), "pingora-cache/a.test/".to_string()),
            ("max-keys".to_string(), "1000".to_string()),
            ("list-type".to_string(), "2".to_string()),
        ];
        assert_eq!(
            canonical_query(&query),
            "list-type=2&max-keys=1000&prefix=pingora-cache%2Fa.test%2F"
        );
    }

    #[test]
    fn parses_list_objects_response() {
        let body = r#"<ListBucketResult>
            <Contents><Key>pingora-cache/a.test/one/identity</Key></Contents>
            <Contents><Key>pingora-cache/a.test/two/gzip</Key></Contents>
            <IsTruncated>true</IsTruncated>
            <NextContinuationToken>tok+en=</NextContinuationToken>
        </ListBucketResult>"#;
        assert_eq!(
            xml_tag_values(body, "Key"),
            vec![
                "pingora-cache/a.test/one/identity".to_string(),
                "pingora-cache/a.test/two/gzip".to_string()
            ]
        );
        assert_eq!(
            xml_tag_value(body, "NextContinuationToken").as_deref(),
            Some("tok+en=")
        );
    }

    #[test]
    fn civil_dates_are_correct() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
    }

    #[test]
    fn extension_filter_is_case_insensitive() {
        let config = S3Config {
            bucket: "bucket".into(),
            region: "ap-southeast-1".into(),
            prefix: "cache".into(),
            endpoint: None,
            cdn_base_url: None,
            path_style: false,
            access_key: "key".into(),
            secret_key: "secret".into(),
            session_token: None,
            ttl: Duration::from_secs(60),
            max_object_bytes: 1024,
            hosts: vec!["*.example.test".into()],
            path_prefixes: vec!["/assets".into()],
            extensions: vec![".js".into(), ".css".into()],
        };
        let cache = S3Cache::new(config).unwrap();
        assert!(cache.matches("cdn.example.test", "/assets/app.JS"));
        assert!(cache.matches("cdn.example.test", "/assets/site.css"));
        assert!(!cache.matches("cdn.example.test", "/api/data.json"));
        assert!(!cache.matches("other.test", "/assets/app.js"));
    }

    #[test]
    fn predicts_only_encodings_the_proxy_will_emit() {
        let mut cfg = UpstreamConfig::plain("10.0.0.1:80");
        cfg.compression.clear();
        cfg.gzip = false;
        assert_eq!(
            predicted_encoding(&cfg, "zstd, gzip"),
            CachedEncoding::Identity
        );
        cfg.compression = vec!["zstd".into()];
        assert_eq!(predicted_encoding(&cfg, "zstd, gzip"), CachedEncoding::Zstd);
        cfg.wireguard = true;
        assert_eq!(predicted_encoding(&cfg, "gzip"), CachedEncoding::Gzip);
        assert_eq!(predicted_encoding(&cfg, ""), CachedEncoding::Identity);
    }

    #[test]
    fn sigv4_matches_aws_test_vector() {
        let canonical_request = "GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:20150830T123600Z\n\nhost;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let canonical_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        assert_eq!(
            canonical_hash,
            "bb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63"
        );
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\n{canonical_hash}"
        );
        assert_eq!(
            string_to_sign,
            "AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\nbb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63"
        );
        let key = signing_key(
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "20150830",
            "us-east-1",
            "service",
        );
        let signature = hex::encode(hmac(&key, string_to_sign.as_bytes()));
        assert_eq!(
            signature,
            "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    #[tokio::test]
    async fn s3_roundtrip_against_endpoint() {
        let Ok(endpoint) = std::env::var("S3_TEST_ENDPOINT") else {
            return;
        };
        let bucket = std::env::var("S3_TEST_BUCKET").unwrap_or_else(|_| "pingora-cache".into());
        let config = S3Config {
            bucket,
            region: "us-east-1".into(),
            prefix: "test".into(),
            endpoint: Some(endpoint),
            cdn_base_url: None,
            path_style: true,
            access_key: std::env::var("S3_TEST_ACCESS_KEY").unwrap_or_else(|_| "minioadmin".into()),
            secret_key: std::env::var("S3_TEST_SECRET_KEY").unwrap_or_else(|_| "minioadmin".into()),
            session_token: None,
            ttl: Duration::from_secs(60),
            max_object_bytes: 1024 * 1024,
            hosts: vec!["*".into()],
            path_prefixes: vec![],
            extensions: vec![],
        };
        let cache = S3Cache::new(config).unwrap();
        let key = "test/roundtrip.bin";
        let body = Bytes::from_static(b"hello-s3-cache");
        cache
            .put_object(
                key,
                body.clone(),
                vec![
                    ("Content-Type".into(), "text/plain".into()),
                    ("Content-Encoding".into(), "zstd".into()),
                ],
                Duration::from_secs(60),
            )
            .await
            .expect("PUT");
        let object = cache
            .get_object(key)
            .await
            .expect("GET")
            .expect("object exists");
        assert!(object.expires_at() > Instant::now());
        assert_eq!(object.body, body);
        assert_eq!(object.header("Content-Encoding"), Some("zstd"));
    }

}
