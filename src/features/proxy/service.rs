use crate::core::config::{
    load_or_default_routes, load_or_default_users, LbState, LoadBalanceMode, OAuthConfig,
    UpstreamConfig, UpstreamStatus,
};
use crate::features::admin::api::{handle_admin, send_response};
use crate::features::nodes::registry::NodeRegistry;
use crate::features::proxy::cache::{
    self, CacheCandidate, CachedEncoding, CachedResponse, ResponseCache,
};
use crate::features::proxy::compress::{self, Encoder};
use crate::features::proxy::obs::{unix_secs, ConnectionLogger};
use crate::features::proxy::s3::{self, S3Cache};
use arc_swap::{ArcSwap, ArcSwapOption};
use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use futures_util::FutureExt;
use pingora::http::ResponseHeader;
use pingora::prelude::*;
use pingora::proxy::{ProxyHttp, Session};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncReadExt;

fn tfo_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("TFO_BACKLOG")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .map(|v| v > 0)
            .unwrap_or(true)
    })
}

/// HTTP host matching is case-insensitive and ignores a trailing root dot.
/// Normalizing once also gives cache keys a canonical form.
fn host_key(host: &str) -> Cow<'_, str> {
    let host = host.split(':').next().unwrap_or(host);
    let host = host.trim_end_matches('.');
    if host.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(host.to_ascii_lowercase())
    } else {
        Cow::Borrowed(host)
    }
}

fn next_rand(state: &AtomicU64) -> u64 {
    let mut x = state.load(Ordering::Relaxed);
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    state.store(x, Ordering::Relaxed);
    x
}

/// Pick a backend and return `(index, address)`. For LeastConn the selected
/// backend's in-flight counter is incremented; the caller must release it via
/// `release_lb` when the request completes.
fn select_backend<'a>(cfg: &'a UpstreamConfig, client_ip: &str) -> (usize, &'a str) {
    if cfg.backends.is_empty() {
        return (0, cfg.addr.as_str());
    }
    if cfg.backends.len() == 1 {
        return (0, cfg.backends[0].as_str());
    }
    let n = cfg.backends.len();
    let idx = match cfg.lb_mode {
        LoadBalanceMode::RoundRobin => cfg.lb_state.rr.fetch_add(1, Ordering::Relaxed) % n,
        LoadBalanceMode::LeastConn => {
            let mut best = 0usize;
            let mut best_load = usize::MAX;
            for (i, active) in cfg.lb_state.active.iter().enumerate() {
                let load = active.load(Ordering::Relaxed);
                if load < best_load {
                    best_load = load;
                    best = i;
                }
            }
            if let Some(active) = cfg.lb_state.active.get(best) {
                active.fetch_add(1, Ordering::Relaxed);
            }
            best
        }
        LoadBalanceMode::IpHash => {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for b in client_ip.as_bytes() {
                hash ^= *b as u64;
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            (hash as usize) % n
        }
        LoadBalanceMode::Random => (next_rand(&cfg.lb_state.rng) as usize) % n,
    };
    (idx, cfg.backends[idx].as_str())
}
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

#[derive(Default)]
pub struct ProxyCtx {
    lb: Option<(Arc<LbState>, usize)>,
    body_limit: Option<u64>,
    body_bytes: u64,
    trace: Option<TraceInfo>,
    body_sample: Vec<u8>,
    compressor: Option<Encoder>,
    decoder: Option<compress::Decoder>,
    cache_request: Option<CacheRequest>,
    cache_candidate: Option<CacheCandidate>,
}

struct CacheRequest {
    host: String,
    uri: String,
    /// Set when the URL is S3-eligible, so a response without an origin TTL
    /// can still be stored using the S3 cache's configured TTL.
    s3_ttl: Option<Duration>,
}

struct TraceInfo {
    id: String,
    node: String,
    ts_unix: u64,
    start: Instant,
    client: String,
    method: String,
    scheme: String,
    host: String,
    uri: String,
    request_headers: Vec<(String, String)>,
    response_headers: Vec<(String, String)>,
    stripped_headers: Vec<(String, String)>,
    upstream: String,
    status: u16,
    compression: String,
}

fn header_is_sensitive(name: &str) -> bool {
    matches!(
        name,
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "x-auth-token"
            | "x-csrf-token"
            | "x-xsrf-token"
    ) || name.contains("token")
        || name.contains("secret")
        || name.contains("password")
        || name.contains("api-key")
}

fn is_tag_header(name: &str) -> bool {
    name == "tag" || name.ends_with("-tag")
}

/// Case-insensitive substring test without the allocation of
/// `to_ascii_lowercase`.
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Ensure a `Vary` header advertises `Accept-Encoding` without allocating
/// when it is already present.
fn ensure_vary_accept_encoding(response: &mut ResponseHeader) -> Result<()> {
    let has_accept_encoding = response
        .headers
        .get_all("vary")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case("accept-encoding"))
        });
    if has_accept_encoding {
        return Ok(());
    }
    let vary = response
        .headers
        .get("vary")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if vary.is_empty() {
        response.insert_header("Vary", "Accept-Encoding")?;
    } else {
        response.insert_header("Vary", format!("{vary}, Accept-Encoding"))?;
    }
    Ok(())
}

fn cap_trace_value(value: &str) -> String {
    const MAX: usize = 512;
    if value.len() <= MAX {
        return value.to_string();
    }
    let mut out = String::with_capacity(MAX + 4);
    out.extend(value.chars().take(MAX));
    out.push('…');
    out
}

fn redacted_headers(headers: &http::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .take(64)
        .map(|(name, value)| {
            let name = name.as_str().to_string();
            let value = if header_is_sensitive(&name) {
                "<redacted>".to_string()
            } else {
                cap_trace_value(value.to_str().unwrap_or("<binary>"))
            };
            (name, value)
        })
        .collect()
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

fn metric_label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

fn release_lb(ctx: &mut ProxyCtx) {
    if let Some((state, idx)) = ctx.lb.take() {
        if let Some(active) = state.active.get(idx) {
            active.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

const STREAM_CHUNK_SIZE: usize = 64 * 1024;

/// Resolve a request path under a static root without allowing traversal or
/// symlink escape. Returns the canonical file path.
async fn resolve_static_path(root: &str, req_path: &str) -> Option<PathBuf> {
    let rel = req_path.trim_start_matches('/');
    let rel_path = Path::new(rel);
    if rel_path
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    let root = tokio::fs::canonicalize(root).await.ok()?;
    let mut candidate = root.join(rel_path);
    match tokio::fs::metadata(&candidate).await {
        Ok(meta) if meta.is_dir() => candidate.push("index.html"),
        Ok(_) => {}
        Err(_) => return None,
    }
    let resolved = tokio::fs::canonicalize(&candidate).await.ok()?;
    if !resolved.starts_with(&root) {
        return None;
    }
    Some(resolved)
}

fn static_cache_control(path: &Path) -> &'static str {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if name.ends_with(".html") {
        "no-cache"
    } else if path
        .components()
        .any(|component| component.as_os_str() == "immutable")
    {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    }
}

async fn serve_static(
    session: &mut Session,
    root: &str,
    configured: &[String],
    gzip: bool,
) -> Result<bool> {
    let method = session.req_header().method.as_str();
    if method != "GET" && method != "HEAD" {
        return send_response(
            session,
            405,
            "text/plain",
            b"Method Not Allowed".to_vec(),
            &[("Allow", "GET, HEAD")],
        )
        .await;
    }
    let req_path = session.req_header().uri.path().to_string();
    let Some(file_path) = resolve_static_path(root, &req_path).await else {
        return send_response(session, 404, "text/plain", b"Not Found".to_vec(), &[]).await;
    };
    let meta = match tokio::fs::metadata(&file_path).await {
        Ok(meta) => meta,
        Err(_) => {
            return send_response(session, 404, "text/plain", b"Not Found".to_vec(), &[]).await;
        }
    };
    if !meta.is_file() {
        return send_response(session, 404, "text/plain", b"Not Found".to_vec(), &[]).await;
    }
    let mut file = match tokio::fs::File::open(&file_path).await {
        Ok(file) => file,
        Err(_) => {
            return send_response(session, 404, "text/plain", b"Not Found".to_vec(), &[]).await;
        }
    };
    let content_type = mime_guess::from_path(&file_path)
        .first_or_octet_stream()
        .to_string();
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let etag = format!("\"{:x}-{:x}\"", modified, meta.len());
    let cache_control = static_cache_control(&file_path);
    let compressible = meta.len() >= 512 && compress::is_compressible(&content_type);
    if let Some(if_none_match) = session
        .req_header()
        .headers
        .get("if-none-match")
        .and_then(|v| v.to_str().ok())
    {
        if cache::etag_matches(if_none_match, &etag) {
            let mut resp = ResponseHeader::build(304, None)?;
            resp.insert_header("ETag", etag.as_str())?;
            resp.insert_header("Cache-Control", cache_control)?;
            if compressible {
                resp.insert_header("Vary", "Accept-Encoding")?;
            }
            session.write_response_header(Box::new(resp), true).await?;
            return Ok(true);
        }
    }
    let accept = session
        .req_header()
        .headers
        .get("accept-encoding")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let encoding = if compressible {
        compress::negotiate(accept, configured, gzip)
    } else {
        None
    };
    let mut compressor = encoding.and_then(|enc| Encoder::new(enc).ok());
    let encoding = if compressor.is_some() { encoding } else { None };
    let mut resp = ResponseHeader::build(200, None)?;
    resp.insert_header("Content-Type", content_type.as_str())?;
    resp.insert_header("ETag", etag.as_str())?;
    resp.insert_header("Cache-Control", cache_control)?;
    resp.insert_header("X-Content-Type-Options", "nosniff")?;
    if compressible {
        resp.insert_header("Vary", "Accept-Encoding")?;
    }
    if let Some(encoding) = encoding {
        resp.insert_header("Content-Encoding", encoding.as_str())?;
    } else {
        let len = meta.len().to_string();
        resp.insert_header("Content-Length", len.as_str())?;
    }
    if method == "HEAD" {
        session.write_response_header(Box::new(resp), true).await?;
        return Ok(true);
    }
    session.write_response_header(Box::new(resp), false).await?;

    let mut remaining = meta.len();
    let mut buf = BytesMut::with_capacity(STREAM_CHUNK_SIZE);
    while remaining > 0 {
        let to_read = remaining.min(STREAM_CHUNK_SIZE as u64) as usize;
        buf.resize(to_read, 0);
        let n = file.read(&mut buf).await.map_err(|e| {
            Error::because(pingora::ErrorType::InternalError, "read static file", e)
        })?;
        if n == 0 {
            break;
        }
        remaining = remaining.saturating_sub(n as u64);
        buf.truncate(n);
        if let Some(encoder) = compressor.as_mut() {
            let out = encoder.encode(&buf[..n], remaining == 0).map_err(|e| {
                Error::because(pingora::ErrorType::InternalError, "compress static file", e)
            })?;
            if !out.is_empty() {
                session
                    .write_response_body(Some(Bytes::from(out)), false)
                    .await?;
            }
            if remaining == 0 {
                compressor = None;
            }
        } else {
            let chunk = buf.split().freeze();
            session.write_response_body(Some(chunk), false).await?;
        }
        buf = BytesMut::with_capacity(STREAM_CHUNK_SIZE);
    }
    if let Some(mut encoder) = compressor {
        let out = encoder.encode(&[], true).map_err(|e| {
            Error::because(
                pingora::ErrorType::InternalError,
                "finish static compression",
                e,
            )
        })?;
        if !out.is_empty() {
            session
                .write_response_body(Some(Bytes::from(out)), false)
                .await?;
        }
    }
    session.write_response_body(None, true).await?;
    Ok(true)
}

async fn serve_cached(
    session: &mut Session,
    cached: &CachedResponse,
    method: &str,
    cache_label: &str,
) -> Result<bool> {
    if let Some(etag) = cached.header("etag") {
        if let Some(if_none_match) = session
            .req_header()
            .headers
            .get("if-none-match")
            .and_then(|v| v.to_str().ok())
        {
            if cache::etag_matches(if_none_match, etag) {
                let mut resp = ResponseHeader::build(304, None)?;
                let _ = resp.append_header("ETag", etag.to_string());
                if let Some(cache_control) = cached.header("cache-control") {
                    let _ = resp.append_header("Cache-Control", cache_control.to_string());
                }
                if let Some(vary) = cached.header("vary") {
                    let _ = resp.append_header("Vary", vary.to_string());
                }
                session.write_response_header(Box::new(resp), true).await?;
                return Ok(true);
            }
        }
    }
    let mut resp = ResponseHeader::build(cached.status, None)?;
    for (name, value) in &cached.headers {
        let _ = resp.append_header(name.to_string(), value.to_string());
    }
    resp.insert_header("Content-Length", cached.body.len().to_string())?;
    resp.insert_header("X-Cache", cache_label)?;
    resp.insert_header("Age", cached.stored_at.elapsed().as_secs().to_string())?;
    let head = method.eq_ignore_ascii_case("HEAD");
    session
        .write_response_header(Box::new(resp), head || cached.body.is_empty())
        .await?;
    if !head && !cached.body.is_empty() {
        session
            .write_response_body(Some(cached.body.clone()), true)
            .await?;
    }
    Ok(true)
}

pub struct BastionProxy {
    routes: Arc<ArcSwap<FxHashMap<String, UpstreamConfig>>>,
    users: Arc<ArcSwap<FxHashSet<String>>>,
    statuses: Arc<std::sync::Mutex<FxHashMap<String, UpstreamStatus>>>,
    active_conns: Arc<AtomicU64>,
    total_reqs: Arc<AtomicU64>,
    started_at: Instant,
    write_lock: Mutex<()>,
    routes_path: PathBuf,
    db: Option<Arc<crate::core::store::Db>>,
    oauth: OAuthConfig,
    http_client: reqwest::Client,
    https_port: u16,
    trust_forwarded_proto: bool,
    nodes: NodeRegistry,
    conn_log: ConnectionLogger,
    cache: ResponseCache,
    s3: ArcSwapOption<S3Cache>,
    auto_probes: Arc<std::sync::Mutex<FxHashSet<String>>>,
    strip_headers: FxHashSet<String>,
    log_bodies: bool,
}

impl BastionProxy {
    pub fn new(routes_path: PathBuf, https_port: u16) -> Self {
        let db = crate::core::store::open_from_env();
        let routes = load_or_default_routes(&routes_path, db.as_deref());
        let oauth = OAuthConfig::from_env();
        let users_path = PathBuf::from("/etc/pingora-proxy/users.json");
        let users = load_or_default_users(&users_path, &oauth.allowed_emails, db.as_deref());
        let nodes_path = std::env::var("NODES_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/etc/pingora-proxy/nodes.json"));
        let s3_config = s3::load_config(db.as_deref());
        let s3_cache = match S3Cache::from_config(&s3_config) {
            Ok(cache) => cache,
            Err(error) => {
                log::error!("S3 cache disabled: {error}");
                None
            }
        };
        let strip_headers = std::env::var("STRIP_RESPONSE_HEADERS")
            .unwrap_or_else(|_| {
                "x-tag,x-node-tag,x-node-id,x-connection-id,x-request-id,server,x-powered-by"
                    .to_string()
            })
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        Self {
            routes: Arc::new(ArcSwap::from_pointee(routes)),
            users: Arc::new(ArcSwap::from_pointee(users)),
            statuses: Arc::new(std::sync::Mutex::new(FxHashMap::default())),
            active_conns: Arc::new(AtomicU64::new(0)),
            total_reqs: Arc::new(AtomicU64::new(0)),
            started_at: Instant::now(),
            write_lock: Mutex::new(()),
            routes_path,
            db: db.clone(),
            oauth,
            http_client: reqwest::Client::new(),
            https_port,
            trust_forwarded_proto: std::env::var("TRUST_FORWARDED_PROTO")
                .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            nodes: NodeRegistry::load_with_db(nodes_path, db),
            conn_log: ConnectionLogger::from_env(),
            cache: ResponseCache::from_env(),
            s3: ArcSwapOption::new(s3_cache),
            auto_probes: Arc::new(std::sync::Mutex::new(FxHashSet::default())),
            strip_headers,
            log_bodies: std::env::var("CONNECTION_LOG_BODIES")
                .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
        }
    }

    fn capture_cache_body(&self, ctx: &mut ProxyCtx, body: Option<&Bytes>, end_of_stream: bool) {
        let Some(mut candidate) = ctx.cache_candidate.take() else {
            return;
        };
        if let Some(body) = body {
            if candidate.body.len().saturating_add(body.len()) > candidate.max_object {
                return;
            }
            candidate.body.extend_from_slice(body);
        }
        if end_of_stream {
            let s3 = self.s3.load_full();
            let s3_match = s3
                .as_ref()
                .map(|s3| {
                    s3.matches(
                        &candidate.host,
                        candidate.uri.split('?').next().unwrap_or(&candidate.uri),
                    )
                })
                .unwrap_or(false);
            if s3_match {
                if let Some(s3) = &s3 {
                    s3.enqueue_put(&candidate);
                }
            } else {
                self.cache.store(candidate);
            }
        } else {
            ctx.cache_candidate = Some(candidate);
        }
    }

    fn metrics_allowed(&self, session: &Session) -> bool {
        let private_client = session
            .client_addr()
            .and_then(|a| a.as_inet())
            .map(|a| is_private_ip(a.ip()))
            .unwrap_or(false);
        if private_client {
            return true;
        }
        let Ok(expected) = std::env::var("METRICS_TOKEN") else {
            return false;
        };
        if expected.is_empty() {
            return false;
        }
        session
            .req_header()
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(|v| v == format!("Bearer {expected}"))
            .unwrap_or(false)
    }

    fn management_allowed(&self, session: &Session) -> bool {
        let expected = std::env::var("CONTROL_WG_IP").unwrap_or_else(|_| "10.8.0.1".to_string());
        session
            .client_addr()
            .and_then(|a| a.as_inet())
            .map(|a| a.ip().to_string() == expected)
            .unwrap_or(false)
    }

    fn render_metrics(&self) -> String {
        let node = metric_label(self.conn_log.node());
        let mut out = String::new();
        out.push_str("# HELP pingora_build_info Build information.\n");
        out.push_str("# TYPE pingora_build_info gauge\n");
        out.push_str(&format!(
            "pingora_build_info{{version=\"{}\"}} 1\n",
            metric_label(env!("PINGORA_VERSION"))
        ));
        out.push_str("# HELP pingora_node_info Node identity.\n");
        out.push_str("# TYPE pingora_node_info gauge\n");
        out.push_str(&format!("pingora_node_info{{node=\"{node}\"}} 1\n"));
        out.push_str("# HELP pingora_uptime_seconds Process uptime.\n");
        out.push_str("# TYPE pingora_uptime_seconds gauge\n");
        out.push_str(&format!(
            "pingora_uptime_seconds {}\n",
            self.started_at.elapsed().as_secs()
        ));
        out.push_str("# HELP pingora_active_connections In-flight connections.\n");
        out.push_str("# TYPE pingora_active_connections gauge\n");
        out.push_str(&format!(
            "pingora_active_connections {}\n",
            self.active_conns.load(Ordering::Relaxed)
        ));
        out.push_str("# HELP pingora_requests_total Requests observed.\n");
        out.push_str("# TYPE pingora_requests_total counter\n");
        out.push_str(&format!(
            "pingora_requests_total {}\n",
            self.total_reqs.load(Ordering::Relaxed)
        ));
        out.push_str("# HELP pingora_route_last_status Last upstream status per route.\n");
        out.push_str("# TYPE pingora_route_last_status gauge\n");
        out.push_str("# HELP pingora_route_ok Last route result (1 ok, 0 error).\n");
        out.push_str("# TYPE pingora_route_ok gauge\n");
        if let Ok(statuses) = self.statuses.lock() {
            for (host, status) in statuses.iter() {
                let host = metric_label(host);
                out.push_str(&format!(
                    "pingora_route_last_status{{host=\"{host}\"}} {}\n",
                    status.status
                ));
                out.push_str(&format!(
                    "pingora_route_ok{{host=\"{host}\"}} {}\n",
                    if status.ok { 1 } else { 0 }
                ));
            }
        }
        let cache_stats = self.cache.stats();
        out.push_str("# HELP pingora_cache_hits_total Cache hits.\n");
        out.push_str("# TYPE pingora_cache_hits_total counter\n");
        out.push_str(&format!("pingora_cache_hits_total {}\n", cache_stats.hits));
        out.push_str("# HELP pingora_cache_misses_total Cache misses.\n");
        out.push_str("# TYPE pingora_cache_misses_total counter\n");
        out.push_str(&format!(
            "pingora_cache_misses_total {}\n",
            cache_stats.misses
        ));
        out.push_str("# HELP pingora_cache_evictions_total Evicted cache entries.\n");
        out.push_str("# TYPE pingora_cache_evictions_total counter\n");
        out.push_str(&format!(
            "pingora_cache_evictions_total {}\n",
            cache_stats.evictions
        ));
        out.push_str("# HELP pingora_cache_entries Cached response entries.\n");
        out.push_str("# TYPE pingora_cache_entries gauge\n");
        out.push_str(&format!("pingora_cache_entries {}\n", cache_stats.entries));
        out.push_str("# HELP pingora_cache_bytes Cached response bytes.\n");
        out.push_str("# TYPE pingora_cache_bytes gauge\n");
        out.push_str(&format!("pingora_cache_bytes {}\n", cache_stats.bytes));
        if let Some(s3) = self.s3.load_full() {
            let stats = s3.stats();
            out.push_str("# HELP pingora_s3_cache_hits_total S3 L2 cache hits.\n");
            out.push_str("# TYPE pingora_s3_cache_hits_total counter\n");
            out.push_str(&format!("pingora_s3_cache_hits_total {}\n", stats.hits));
            out.push_str("# HELP pingora_s3_cache_misses_total S3 L2 cache misses.\n");
            out.push_str("# TYPE pingora_s3_cache_misses_total counter\n");
            out.push_str(&format!("pingora_s3_cache_misses_total {}\n", stats.misses));
            out.push_str("# HELP pingora_s3_cache_puts_total S3 uploads completed.\n");
            out.push_str("# TYPE pingora_s3_cache_puts_total counter\n");
            out.push_str(&format!("pingora_s3_cache_puts_total {}\n", stats.puts));
            out.push_str("# HELP pingora_s3_cache_errors_total S3 request errors.\n");
            out.push_str("# TYPE pingora_s3_cache_errors_total counter\n");
            out.push_str(&format!("pingora_s3_cache_errors_total {}\n", stats.errors));
        }
        out.push_str(
            "# HELP pingora_connection_log_dropped_total Dropped connection log entries.\n",
        );
        out.push_str("# TYPE pingora_connection_log_dropped_total counter\n");
        out.push_str(&format!(
            "pingora_connection_log_dropped_total {}\n",
            self.conn_log.dropped()
        ));
        out
    }
}

#[async_trait]
impl ProxyHttp for BastionProxy {
    type CTX = ProxyCtx;
    fn new_ctx(&self) -> Self::CTX {
        ProxyCtx::default()
    }

    async fn request_filter(&self, session: &mut Session, ctx: &mut Self::CTX) -> Result<bool> {
        self.active_conns.fetch_add(1, Ordering::Relaxed);
        self.total_reqs.fetch_add(1, Ordering::Relaxed);
        if session
            .req_header()
            .uri
            .path()
            .starts_with("/node-api/manage/")
        {
            if !self.management_allowed(session) {
                return send_response(session, 403, "text/plain", b"Forbidden".to_vec(), &[]).await;
            }
            return crate::features::nodes::manage::handle_local(session).await;
        }
        if session.req_header().uri.path() == "/metrics" {
            if !self.metrics_allowed(session) {
                return send_response(session, 404, "text/plain", b"Not Found".to_vec(), &[]).await;
            }
            if session.req_header().method.as_str() != "GET" {
                return send_response(
                    session,
                    405,
                    "text/plain",
                    b"Method Not Allowed".to_vec(),
                    &[("Allow", "GET")],
                )
                .await;
            }
            return send_response(
                session,
                200,
                "text/plain; version=0.0.4",
                self.render_metrics().into_bytes(),
                &[],
            )
            .await;
        }
        let host = session
            .req_header()
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .or_else(|| session.req_header().uri.host())
            .unwrap_or("")
            .to_string();
        let host_no_port = host_key(&host);

        let is_tls = self.https_port != 0
            && session
                .server_addr()
                .and_then(|a| a.as_inet())
                .map(|a| a.port() == self.https_port)
                .unwrap_or(false);
        // A headless node sits behind the TLS-terminating edge. The edge
        // already sets this header; only enable this on listeners that are
        // reachable exclusively from the trusted control plane.
        let is_tls = is_tls
            || (self.trust_forwarded_proto
                && session
                    .req_header()
                    .headers
                    .get("x-forwarded-proto")
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v.eq_ignore_ascii_case("https"))
                    .unwrap_or(false));

        let client_ip = session
            .client_addr()
            .and_then(|a| a.as_inet())
            .map(|a| a.ip().to_string())
            .unwrap_or_default();
        let method_owned = session.req_header().method.clone();
        let method = method_owned.as_str();
        // Building the trace copies headers and hashes a random nonce, so do
        // it only for requests that will actually reach the connection log.
        if self.conn_log.should_log() {
            let uri = session
                .req_header()
                .uri
                .path_and_query()
                .map(|p| p.as_str())
                .unwrap_or("/")
                .to_string();
            // Terminal polling and keystrokes are high frequency and would
            // dominate the private request log, so skip tracing them entirely.
            if !uri.contains("/terminal/") {
                ctx.trace = Some(TraceInfo {
                    id: self.conn_log.new_id(&client_ip),
                    node: self.conn_log.node().to_string(),
                    ts_unix: unix_secs(),
                    start: Instant::now(),
                    client: client_ip.clone(),
                    method: method.to_string(),
                    scheme: if is_tls { "https" } else { "http" }.to_string(),
                    host: host.clone(),
                    uri,
                    request_headers: redacted_headers(&session.req_header().headers),
                    response_headers: Vec::new(),
                    stripped_headers: Vec::new(),
                    upstream: String::new(),
                    status: 0,
                    compression: String::new(),
                });
            }
        }

        let is_admin = host_no_port.as_ref() == self.oauth.admin_host.as_str();
        let known_route = self.routes.load().contains_key(host_no_port.as_ref());

        if !is_admin && !known_route {
            return Err(Error::new_str("Unknown host"));
        }

        let path = session.req_header().uri.path();
        if let Some(token) = path.strip_prefix("/.well-known/acme-challenge/") {
            let safe_token =
                token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
            let challenge_file =
                format!("/var/www/certbot/.well-known/acme-challenge/{}", safe_token);
            if let Ok(content) = std::fs::read(&challenge_file) {
                return send_response(session, 200, "text/plain", content, &[]).await;
            }
        }

        if !is_tls {
            let uri = session
                .req_header()
                .uri
                .path_and_query()
                .map(|p| p.as_str())
                .unwrap_or("/");
            let location = format!("https://{}{}", host_no_port, uri);
            let mut resp = ResponseHeader::build(301, None)?;
            resp.insert_header("Location", location)?;
            resp.insert_header("Content-Length", "0")?;
            session.write_response_header(Box::new(resp), true).await?;
            return Ok(true);
        }

        if !is_admin {
            let routes = self.routes.load();
            if let Some(cfg) = routes.get(host_no_port.as_ref()) {
                ctx.body_limit = cfg.max_body_size_mb.map(|m| m.saturating_mul(1024 * 1024));
                ctx.body_bytes = 0;

                // IP access control
                if (!cfg.blocked_ips.is_empty() && cfg.blocked_ips.contains(&client_ip))
                    || (!cfg.allowed_ips.is_empty() && !cfg.allowed_ips.contains(&client_ip))
                {
                    return send_response(session, 403, "text/plain", b"Forbidden".to_vec(), &[])
                        .await;
                }

                // Body size limit
                if let Some(max_mb) = cfg.max_body_size_mb {
                    if let Some(cl) = session
                        .req_header()
                        .headers
                        .get("content-length")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        if cl > max_mb.saturating_mul(1024 * 1024) {
                            return send_response(
                                session,
                                413,
                                "text/plain",
                                b"Payload Too Large".to_vec(),
                                &[],
                            )
                            .await;
                        }
                    }
                }

                // Redirects
                if let Some(ref url) = cfg.redirect_url {
                    let code = cfg.redirect_code.unwrap_or(301);
                    return send_response(
                        session,
                        code,
                        "text/plain",
                        b"Redirecting".to_vec(),
                        &[("Location", url.as_str())],
                    )
                    .await;
                }

                // Static file serving
                if let Some(ref root) = cfg.static_root {
                    return serve_static(session, root, &cfg.compression, cfg.gzip).await;
                }

                let s3 = self.s3.load_full();
                if (method == "GET" || method == "HEAD")
                    && (self.cache.enabled() || s3.is_some())
                    && cache::request_allows_cache(&session.req_header().headers)
                {
                    let uri = session
                        .req_header()
                        .uri
                        .path_and_query()
                        .map(|p| p.as_str())
                        .unwrap_or("/")
                        .to_string();
                    let accept = session
                        .req_header()
                        .headers
                        .get("accept-encoding")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let s3_allowed = s3
                        .as_ref()
                        .map(|s3| s3.matches(host_no_port.as_ref(), path))
                        .unwrap_or(false);
                    let memory_allowed = !s3_allowed
                        && self.cache.enabled()
                        && self.cache.should_attempt(host_no_port.as_ref(), &uri);
                    if memory_allowed {
                        if let Some(hit) = self.cache.lookup(
                            host_no_port.as_ref(),
                            &uri,
                            accept,
                            &cfg.compression,
                            cfg.gzip,
                        ) {
                            if let Some(trace) = ctx.trace.as_mut() {
                                trace.status = hit.status;
                                trace.upstream = "cache".to_string();
                                trace.compression = "cache".to_string();
                            }
                            return serve_cached(session, &hit, method, "HIT").await;
                        }
                    }
                    if method == "GET" {
                        if let Some(s3) = &s3 {
                            if let Some(object) =
                                s3.fetch(host_no_port.as_ref(), &uri, accept, cfg).await
                            {
                                let label = if s3.cdn_enabled() { "CDN" } else { "S3" };
                                if let Some(trace) = ctx.trace.as_mut() {
                                    trace.status = object.status;
                                    trace.upstream = label.to_ascii_lowercase();
                                    trace.compression = label.to_ascii_lowercase();
                                }
                                return serve_cached(session, &object, method, label).await;
                            }
                        }
                    }
                    if memory_allowed || s3_allowed {
                        let s3_ttl = if s3_allowed {
                            s3.as_ref().map(|s3| s3.default_ttl())
                        } else {
                            None
                        };
                        ctx.cache_request = Some(CacheRequest {
                            host: host_no_port.to_string(),
                            uri: uri.clone(),
                            s3_ttl,
                        });
                    }
                }
            }
        }

        if is_admin {
            return match AssertUnwindSafe(handle_admin(
                session,
                &self.routes,
                &self.users,
                &self.statuses,
                &self.active_conns,
                &self.total_reqs,
                self.started_at.elapsed().as_secs(),
                &self.write_lock,
                &self.routes_path,
                self.db.as_deref(),
                &self.s3,
                &self.cache,
                &self.oauth,
                &self.http_client,
                &self.nodes,
            ))
            .catch_unwind()
            .await
            {
                Ok(res) => res,
                Err(_) => {
                    send_response(session, 500, "text/plain", "Internal Server Error", &[]).await
                }
            };
        }

        Ok(false)
    }

    async fn request_body_filter(
        &self,
        _session: &mut Session,
        body: &mut Option<Bytes>,
        _end_of_stream: bool,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        if self.log_bodies {
            if let Some(chunk) = body {
                let room = 4096usize.saturating_sub(ctx.body_sample.len());
                if room > 0 {
                    ctx.body_sample
                        .extend_from_slice(&chunk[..chunk.len().min(room)]);
                }
            }
        }
        if let Some(limit) = ctx.body_limit {
            if let Some(chunk) = body {
                ctx.body_bytes = ctx.body_bytes.saturating_add(chunk.len() as u64);
                if ctx.body_bytes > limit {
                    return Err(Error::new_str("request body exceeds configured limit"));
                }
            }
        }
        Ok(())
    }

    fn response_body_filter(
        &self,
        _session: &mut Session,
        body: &mut Option<Bytes>,
        end_of_stream: bool,
        ctx: &mut Self::CTX,
    ) -> Result<Option<Duration>> {
        if ctx.decoder.is_some() {
            let input = body.take().unwrap_or_default();
            let decoded = ctx
                .decoder
                .as_mut()
                .expect("decoder checked")
                .decode(&input, end_of_stream);
            let decoded = match decoded {
                Ok(decoded) => decoded,
                Err(err) => {
                    log::error!("response decompression failed: {err}");
                    ctx.decoder = None;
                    ctx.compressor = None;
                    return Err(Error::new_str("response decompression failed"));
                }
            };
            if let Some(encoder) = ctx.compressor.as_mut() {
                match encoder.encode(&decoded, end_of_stream) {
                    Ok(out) => {
                        if !out.is_empty() {
                            *body = Some(Bytes::from(out));
                        }
                    }
                    Err(err) => {
                        log::error!("response recompression failed: {err}");
                        ctx.decoder = None;
                        ctx.compressor = None;
                        return Err(Error::new_str("response recompression failed"));
                    }
                }
            } else if !decoded.is_empty() {
                *body = Some(Bytes::from(decoded));
            }
            if end_of_stream {
                ctx.decoder = None;
                ctx.compressor = None;
            }
            self.capture_cache_body(ctx, body.as_ref(), end_of_stream);
            return Ok(None);
        }
        if ctx.compressor.is_none() {
            self.capture_cache_body(ctx, body.as_ref(), end_of_stream);
            return Ok(None);
        }
        let encoder = ctx
            .compressor
            .as_mut()
            .expect("compressor checked immediately above");
        let input = body.take().unwrap_or_default();
        match encoder.encode(&input, end_of_stream) {
            Ok(out) => {
                if !out.is_empty() {
                    *body = Some(Bytes::from(out));
                }
            }
            Err(err) => {
                log::error!("response compression failed: {err}");
                ctx.compressor = None;
                return Err(Error::new_str("response compression failed"));
            }
        }
        if end_of_stream {
            ctx.compressor = None;
        }
        self.capture_cache_body(ctx, body.as_ref(), end_of_stream);
        Ok(None)
    }

    async fn upstream_peer(
        &self,
        session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> Result<Box<HttpPeer>> {
        let host = session
            .req_header()
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .or_else(|| session.req_header().uri.host())
            .unwrap_or("");
        let host_no_port = host_key(host);

        let routes = self.routes.load();
        let cfg = routes
            .get(host_no_port.as_ref())
            .ok_or_else(|| Error::new_str("Unknown host"))?;

        release_lb(ctx);
        let client_ip = session
            .client_addr()
            .and_then(|a| a.as_inet())
            .map(|a| a.ip().to_string())
            .unwrap_or_default();
        let (backend_idx, backend_addr) = select_backend(cfg, &client_ip);
        if let Some(trace) = ctx.trace.as_mut() {
            trace.upstream = backend_addr.to_string();
        }
        if cfg.lb_mode == LoadBalanceMode::LeastConn && cfg.backends.len() > 1 {
            ctx.lb = Some((Arc::clone(&cfg.lb_state), backend_idx));
        }
        let mut peer = Box::new(HttpPeer::new(backend_addr, cfg.tls, cfg.sni.clone()));
        if cfg.protocol == "h2" && cfg.tls {
            peer.options.set_http_version(2, 2);
        } else if cfg.protocol == "h1" {
            peer.options.set_http_version(1, 1);
        } else if cfg.protocol == "auto" {
            let host_key = host_no_port.to_string();
            // One probe per host is enough. Without this guard, every request
            // clones the whole route table and opens another probe socket.
            let should_probe = match self.auto_probes.lock() {
                Ok(mut guard) => guard.insert(host_key.clone()),
                Err(poisoned) => poisoned.into_inner().insert(host_key.clone()),
            };
            if should_probe {
                let routes = Arc::clone(&self.routes);
                let routes_path = self.routes_path.clone();
                let db = self.db.clone();
                let probes = Arc::clone(&self.auto_probes);
                let is_tls = cfg.tls;
                let addr = cfg.addr.clone();
                tokio::spawn(async move {
                    let chosen = if is_tls && tokio::net::TcpStream::connect(&addr).await.is_ok() {
                        "h2"
                    } else {
                        "h1"
                    };
                    let mut next = (**routes.load()).clone();
                    if let Some(entry) = next.get_mut(&host_key) {
                        if entry.protocol == "auto" {
                            entry.protocol = chosen.to_string();
                            crate::core::store::persist_routes(db.as_deref(), &routes_path, &next);
                            routes.store(Arc::new(next));
                        }
                    }
                    if let Ok(mut guard) = probes.lock() {
                        guard.remove(&host_key);
                    }
                });
            }
        }
        peer.options.connection_timeout = Some(Duration::from_millis(cfg.connect_timeout_ms));
        peer.options.read_timeout = Some(Duration::from_millis(cfg.read_timeout_ms));
        peer.options.write_timeout = Some(Duration::from_millis(cfg.write_timeout_ms));
        peer.options.idle_timeout = Some(Duration::from_secs(cfg.idle_timeout_secs));
        peer.options.tcp_fast_open = cfg.wireguard && tfo_enabled();
        if cfg.tcp_keepalive || cfg.wireguard {
            let (idle, interval) = if cfg.wireguard {
                (Duration::from_secs(15), Duration::from_secs(5))
            } else {
                (Duration::from_secs(30), Duration::from_secs(10))
            };
            peer.options.tcp_keepalive = Some(pingora::protocols::l4::ext::TcpKeepalive {
                idle,
                interval,
                count: 3,
                #[cfg(target_os = "linux")]
                user_timeout: Duration::from_secs(0),
            });
        }
        Ok(peer)
    }

    async fn upstream_request_filter(
        &self,
        session: &mut Session,
        upstream_request: &mut RequestHeader,
        _ctx: &mut Self::CTX,
    ) -> Result<()> {
        if let Some(client_ip) = session
            .client_addr()
            .and_then(|a| a.as_inet())
            .map(|a| a.ip().to_string())
        {
            upstream_request.insert_header("X-Real-IP", &client_ip)?;
            upstream_request.insert_header("X-Forwarded-For", &client_ip)?;
        }
        upstream_request.insert_header("X-Forwarded-Proto", "https")?;

        let host = session
            .req_header()
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .or_else(|| session.req_header().uri.host())
            .unwrap_or("");
        let host_no_port = host_key(host);
        if let Some(cfg) = self.routes.load().get(host_no_port.as_ref()) {
            if cfg.strip_prefix {
                if let Some(ref prefix) = cfg.path_prefix {
                    let path = upstream_request.uri.path();
                    if let Some(stripped) = path.strip_prefix(prefix.as_str()) {
                        let new_path = if stripped.is_empty() { "/" } else { stripped };
                        let pq = match upstream_request.uri.query() {
                            Some(q) => format!("{}?{}", new_path, q),
                            None => new_path.to_string(),
                        };
                        if let Ok(new_uri) = pq.parse() {
                            upstream_request.set_uri(new_uri);
                        }
                    }
                }
            }
            // WireGuard peers sit behind the zstd compression proxy, so force
            // zstd on the tunnel. The response filter decodes it for clients
            // that cannot accept zstd. Explicit request headers below can
            // override this.
            if cfg.wireguard {
                upstream_request.insert_header("accept-encoding", "zstd")?;
            }
            for (k, v) in &cfg.request_headers {
                let _ = upstream_request.insert_header(k.clone(), v.as_str());
            }
        }
        Ok(())
    }

    async fn response_filter(
        &self,
        session: &mut Session,
        upstream_response: &mut ResponseHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        let host = session
            .req_header()
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .or_else(|| session.req_header().uri.host())
            .unwrap_or("");
        let host_no_port = host_key(host);
        if let Some(cfg) = self.routes.load().get(host_no_port.as_ref()) {
            for (k, v) in &cfg.response_headers {
                let _ = upstream_response.insert_header(k.clone(), v.as_str());
            }
            let status = upstream_response.status.as_u16();
            let accept = session
                .req_header()
                .headers
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let content_type = upstream_response
                .headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let content_is_compressible = compress::is_compressible(content_type);
            let already_encoded = upstream_response.headers.contains_key("content-encoding");
            let has_range = upstream_response.headers.contains_key("content-range");
            let no_transform = upstream_response
                .headers
                .get("cache-control")
                .and_then(|v| v.to_str().ok())
                .map(|v| contains_ignore_ascii_case(v, "no-transform"))
                .unwrap_or(false);
            let content_length = upstream_response
                .headers
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            let small_body = content_length.map(|v| v < 512).unwrap_or(false);
            // If the upstream sent zstd but the client cannot decode it, drop
            // the header, decode the body, and optionally re-encode to gzip
            // (preferred, much cheaper on the hub) or br.
            let upstream_is_zstd = upstream_response
                .headers
                .get("content-encoding")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.eq_ignore_ascii_case("zstd"))
                .unwrap_or(false);
            if upstream_is_zstd
                && (200..300).contains(&status)
                && session.req_header().method.as_str() != "HEAD"
            {
                let client_accepts_zstd =
                    compress::negotiate_strs(accept, &["zstd"], false).is_some();
                if !client_accepts_zstd {
                    match compress::Decoder::new() {
                        Ok(decoder) => {
                            ctx.decoder = Some(decoder);
                            upstream_response.remove_header("content-length");
                            upstream_response.remove_header("content-encoding");
                            let reencode = compress::negotiate_strs(accept, &["gzip", "br"], false);
                            if let Some(encoding) = reencode {
                                if let Ok(encoder) = Encoder::new(encoding) {
                                    upstream_response
                                        .insert_header("Content-Encoding", encoding.as_str())?;
                                    ctx.compressor = Some(encoder);
                                    if let Some(trace) = ctx.trace.as_mut() {
                                        trace.compression = format!("zstd->{}", encoding.as_str());
                                    }
                                }
                            } else if let Some(trace) = ctx.trace.as_mut() {
                                trace.compression = "zstd->identity".to_string();
                            }
                            ensure_vary_accept_encoding(upstream_response)?;
                        }
                        Err(err) => log::error!("cannot create zstd decoder: {err}"),
                    }
                }
            }
            let compressible = (200..300).contains(&status)
                && session.req_header().method.as_str() != "HEAD"
                && !already_encoded
                && !has_range
                && !no_transform
                && !small_body
                && content_is_compressible;
            if compressible {
                if let Some(encoding) = compress::negotiate(accept, &cfg.compression, cfg.gzip) {
                    let zstd_level = compress::zstd_level_for(content_length);
                    if let Ok(encoder) = Encoder::new_with_zstd_level(encoding, zstd_level) {
                        upstream_response.remove_header("content-length");
                        upstream_response.insert_header("Content-Encoding", encoding.as_str())?;
                        ensure_vary_accept_encoding(upstream_response)?;
                        ctx.compressor = Some(encoder);
                        if let Some(trace) = ctx.trace.as_mut() {
                            trace.compression = encoding.as_str().to_string();
                        }
                    }
                }
            }
        }
        let status = upstream_response.status.as_u16();
        let names: Vec<http::HeaderName> = upstream_response.headers.keys().cloned().collect();
        for name in names {
            // `HeaderName` is already normalized to lowercase, so no
            // per-header allocation is needed to test the strip list.
            let lower = name.as_str();
            if self.strip_headers.contains(lower) || is_tag_header(lower) {
                if let Some(trace) = ctx.trace.as_mut() {
                    let value = upstream_response
                        .headers
                        .get(&name)
                        .and_then(|v| v.to_str().ok())
                        .map(cap_trace_value)
                        .unwrap_or_default();
                    trace.stripped_headers.push((lower.to_string(), value));
                }
                upstream_response.remove_header(lower);
                continue;
            }
            if let Some(trace) = ctx.trace.as_mut() {
                let value = upstream_response
                    .headers
                    .get(&name)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                trace.response_headers.push((
                    lower.to_string(),
                    if header_is_sensitive(lower) {
                        "<redacted>".to_string()
                    } else {
                        cap_trace_value(value)
                    },
                ));
            }
        }
        if let Some(trace) = ctx.trace.as_mut() {
            trace.status = status;
        }
        if let Some(request) = ctx.cache_request.take() {
            let method = session.req_header().method.as_str();
            match cache::response_policy_with_default(
                &session.req_header().headers,
                &upstream_response.headers,
                status,
                method,
                request.s3_ttl,
            ) {
                Some(ttl) => {
                    let s3 = self.s3.load_full();
                    let max_object = self
                        .cache
                        .max_object_bytes()
                        .max(s3.as_ref().map(|s3| s3.max_object_bytes()).unwrap_or(0));
                    let too_large = upstream_response
                        .headers
                        .get("content-length")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .map(|len| len > max_object as u64)
                        .unwrap_or(false);
                    if !too_large {
                        let encoding = match upstream_response
                            .headers
                            .get("content-encoding")
                            .and_then(|v| v.to_str().ok())
                        {
                            Some(value) => match CachedEncoding::from_header(value) {
                                Some(encoding) => encoding,
                                None => return Ok(()),
                            },
                            None => CachedEncoding::Identity,
                        };
                        ctx.cache_candidate = Some(CacheCandidate {
                            host: request.host,
                            uri: request.uri,
                            encoding,
                            status,
                            headers: cache::store_headers(&upstream_response.headers),
                            ttl,
                            body: BytesMut::new(),
                            max_object,
                        });
                    }
                }
                None => {
                    if status == 200 && !cache::has_explicit_ttl(&upstream_response.headers) {
                        self.cache.mark_uncacheable(&request.host, &request.uri);
                    }
                }
            }
        }
        Ok(())
    }

    async fn logging(&self, session: &mut Session, e: Option<&Error>, ctx: &mut Self::CTX) {
        self.active_conns.fetch_sub(1, Ordering::Relaxed);
        release_lb(ctx);
        let host = session
            .req_header()
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .or_else(|| session.req_header().uri.host())
            .unwrap_or("");
        let host_no_port = host_key(host);
        let status = session
            .response_written()
            .map(|r| r.status.as_u16())
            .unwrap_or(if e.is_some() { 502 } else { 0 });
        if host_no_port.as_ref() != self.oauth.admin_host.as_str() && !host_no_port.is_empty() {
            let now = unix_secs();
            let entry = UpstreamStatus {
                last_seen_unix: now,
                status,
                ok: e.is_none() && status > 0 && status < 500,
            };
            if let Ok(mut guard) = self.statuses.lock() {
                match guard.get_mut(host_no_port.as_ref()) {
                    Some(existing) => *existing = entry,
                    None => {
                        guard.insert(host_no_port.to_string(), entry);
                    }
                }
            }
        }
        if let Some(trace) = ctx.trace.take() {
            let status = if status == 0 { trace.status } else { status };
            let duration_ms = trace.start.elapsed().as_millis() as u64;
            let body_hash = if ctx.body_sample.is_empty() {
                None
            } else {
                Some(hex::encode(Sha256::digest(&ctx.body_sample)))
            };
            let body_preview = if self.log_bodies && !ctx.body_sample.is_empty() {
                Some(String::from_utf8_lossy(&ctx.body_sample).to_string())
            } else {
                None
            };
            let entry = json!({
                "ts_unix": trace.ts_unix,
                "id": trace.id,
                "node": trace.node,
                "client": trace.client,
                "method": trace.method,
                "scheme": trace.scheme,
                "host": trace.host,
                "uri": trace.uri,
                "status": status,
                "duration_ms": duration_ms,
                "upstream": trace.upstream,
                "compression": trace.compression,
                "request_headers": trace.request_headers,
                "response_headers": trace.response_headers,
                "stripped_headers": trace.stripped_headers,
                "request_body_bytes": ctx.body_sample.len(),
                "request_body_sha256": body_hash,
                "request_body_preview": body_preview,
                "error": e.map(|err| err.to_string()).unwrap_or_default(),
            });
            self.conn_log.write(entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn lb_cfg(mode: LoadBalanceMode) -> UpstreamConfig {
        let mut cfg = UpstreamConfig::plain("10.0.0.1:80");
        cfg.backends = vec![
            "10.0.0.1:80".to_string(),
            "10.0.0.2:80".to_string(),
            "10.0.0.3:80".to_string(),
        ];
        cfg.lb_mode = mode;
        cfg.ensure_lb_state();
        cfg
    }

    #[test]
    fn round_robin_cycles_per_route() {
        let cfg = lb_cfg(LoadBalanceMode::RoundRobin);
        let seen: Vec<usize> = (0..6)
            .map(|_| select_backend(&cfg, "203.0.113.9").0)
            .collect();
        assert_eq!(seen, vec![0, 1, 2, 0, 1, 2]);
    }

    #[test]
    fn least_conn_balances_inflight_requests() {
        let cfg = lb_cfg(LoadBalanceMode::LeastConn);
        let mut counts = [0usize; 3];
        for _ in 0..9 {
            let (idx, _) = select_backend(&cfg, "203.0.113.9");
            counts[idx] += 1;
        }
        assert_eq!(counts, [3, 3, 3]);
        for (idx, active) in cfg.lb_state.active.iter().enumerate() {
            for _ in 0..counts[idx] {
                active.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn ip_hash_is_stable() {
        let cfg = lb_cfg(LoadBalanceMode::IpHash);
        let first = select_backend(&cfg, "203.0.113.9").0;
        for _ in 0..20 {
            assert_eq!(select_backend(&cfg, "203.0.113.9").0, first);
        }
    }

    #[test]
    fn random_stays_in_range() {
        let cfg = lb_cfg(LoadBalanceMode::Random);
        for _ in 0..50 {
            let (idx, _) = select_backend(&cfg, "203.0.113.9");
            assert!(idx < cfg.backends.len());
        }
    }

    #[test]
    fn release_lb_decrements_active() {
        let cfg = lb_cfg(LoadBalanceMode::LeastConn);
        let (idx, _) = select_backend(&cfg, "203.0.113.9");
        assert_eq!(cfg.lb_state.active[idx].load(Ordering::Relaxed), 1);
        let mut ctx = ProxyCtx {
            lb: Some((Arc::clone(&cfg.lb_state), idx)),
            ..Default::default()
        };
        release_lb(&mut ctx);
        assert_eq!(cfg.lb_state.active[idx].load(Ordering::Relaxed), 0);
        assert!(ctx.lb.is_none());
    }

    #[test]
    fn sensitive_headers_are_redacted() {
        let mut headers = http::HeaderMap::new();
        headers.insert("authorization", http::HeaderValue::from_static("Bearer x"));
        headers.insert("x-tag", http::HeaderValue::from_static("node-a"));
        let pairs = redacted_headers(&headers);
        assert_eq!(
            pairs
                .iter()
                .find(|(name, _)| name == "authorization")
                .map(|(_, value)| value.as_str()),
            Some("<redacted>")
        );
        assert_eq!(
            pairs
                .iter()
                .find(|(name, _)| name == "x-tag")
                .map(|(_, value)| value.as_str()),
            Some("node-a")
        );
    }

    #[test]
    fn metric_labels_escape_quotes_and_newlines() {
        assert_eq!(metric_label("a\"b\nc"), "a\\\"b\\nc");
    }

    #[test]
    fn tag_headers_are_detected() {
        assert!(is_tag_header("x-tag"));
        assert!(is_tag_header("x-backend-tag"));
        assert!(is_tag_header("tag"));
        assert!(!is_tag_header("x-target"));
    }

    #[test]
    fn static_paths_reject_traversal_and_symlink_escape() {
        let base = std::env::temp_dir().join(format!(
            "pingora-static-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = base.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("index.html"), b"ok").unwrap();
        std::fs::write(base.join("secret.txt"), b"secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("secret.txt"), root.join("escape")).unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let root_s = root.to_string_lossy().to_string();
        assert!(rt
            .block_on(resolve_static_path(&root_s, "/index.html"))
            .is_some());
        assert!(rt.block_on(resolve_static_path(&root_s, "/")).is_some());
        assert!(rt
            .block_on(resolve_static_path(&root_s, "/../secret.txt"))
            .is_none());
        #[cfg(unix)]
        assert!(rt
            .block_on(resolve_static_path(&root_s, "/escape"))
            .is_none());

        std::fs::remove_dir_all(&base).unwrap();
    }
}
