use crate::admin::{handle_admin, send_response};
use crate::config::{
    load_or_default_routes, load_or_default_users, LbState, LoadBalanceMode, OAuthConfig,
    UpstreamConfig, UpstreamStatus,
};
use crate::nodes::NodeRegistry;
use arc_swap::ArcSwap;
use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use futures_util::FutureExt;
use pingora::http::ResponseHeader;
use pingora::prelude::*;
use pingora::proxy::{ProxyHttp, Session};
use rustc_hash::{FxHashMap, FxHashSet};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncReadExt;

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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

#[derive(Default)]
pub struct ProxyCtx {
    lb: Option<(Arc<LbState>, usize)>,
    body_limit: Option<u64>,
    body_bytes: u64,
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

async fn serve_static(session: &mut Session, root: &str) -> Result<bool> {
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
    let mut resp = ResponseHeader::build(200, None)?;
    resp.insert_header("Content-Type", content_type.as_str())?;
    let len = meta.len().to_string();
    resp.insert_header("Content-Length", len.as_str())?;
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
        let chunk = buf.split().freeze();
        session.write_response_body(Some(chunk), false).await?;
        buf = BytesMut::with_capacity(STREAM_CHUNK_SIZE);
    }
    session.write_response_body(None, true).await?;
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
    oauth: OAuthConfig,
    http_client: reqwest::Client,
    https_port: u16,
    trust_forwarded_proto: bool,
    nodes: NodeRegistry,
}

impl BastionProxy {
    pub fn new(routes_path: PathBuf, https_port: u16) -> Self {
        let routes = load_or_default_routes(&routes_path);
        let oauth = OAuthConfig::from_env();
        let users_path = PathBuf::from("/etc/pingora-proxy/users.json");
        let users = load_or_default_users(&users_path, &oauth.allowed_emails);
        let nodes_path = std::env::var("NODES_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/etc/pingora-proxy/nodes.json"));
        Self {
            routes: Arc::new(ArcSwap::from_pointee(routes)),
            users: Arc::new(ArcSwap::from_pointee(users)),
            statuses: Arc::new(std::sync::Mutex::new(FxHashMap::default())),
            active_conns: Arc::new(AtomicU64::new(0)),
            total_reqs: Arc::new(AtomicU64::new(0)),
            started_at: Instant::now(),
            write_lock: Mutex::new(()),
            routes_path,
            oauth,
            http_client: reqwest::Client::new(),
            https_port,
            trust_forwarded_proto: std::env::var("TRUST_FORWARDED_PROTO")
                .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
                .unwrap_or(false),
            nodes: NodeRegistry::load(nodes_path),
        }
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
        let host = session
            .req_header()
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .or_else(|| session.req_header().uri.host())
            .unwrap_or("")
            .to_string();
        let host_no_port = host.split(':').next().unwrap_or(&host);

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

        let is_admin = host_no_port == self.oauth.admin_host;
        let known_route = self.routes.load().contains_key(host_no_port);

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
            let location = format!("https://{}{}", host, uri);
            let mut resp = ResponseHeader::build(301, None)?;
            resp.insert_header("Location", location)?;
            resp.insert_header("Content-Length", "0")?;
            session.write_response_header(Box::new(resp), true).await?;
            return Ok(true);
        }

        if !is_admin {
            let routes = self.routes.load();
            if let Some(cfg) = routes.get(host_no_port) {
                ctx.body_limit = cfg.max_body_size_mb.map(|m| m.saturating_mul(1024 * 1024));
                ctx.body_bytes = 0;
                let client_ip = session
                    .client_addr()
                    .and_then(|a| a.as_inet())
                    .map(|a| a.ip().to_string())
                    .unwrap_or_default();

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
                    return serve_static(session, root).await;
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
        let host_no_port = host.split(':').next().unwrap_or(host);

        let routes = self.routes.load();
        let cfg = routes
            .get(host_no_port)
            .ok_or_else(|| Error::new_str("Unknown host"))?;

        release_lb(ctx);
        let client_ip = session
            .client_addr()
            .and_then(|a| a.as_inet())
            .map(|a| a.ip().to_string())
            .unwrap_or_default();
        let (backend_idx, backend_addr) = select_backend(cfg, &client_ip);
        if cfg.lb_mode == LoadBalanceMode::LeastConn && cfg.backends.len() > 1 {
            ctx.lb = Some((Arc::clone(&cfg.lb_state), backend_idx));
        }
        let mut peer = Box::new(HttpPeer::new(backend_addr, cfg.tls, cfg.sni.clone()));
        if cfg.protocol == "h2" && cfg.tls {
            peer.options.set_http_version(2, 2);
        } else if cfg.protocol == "h1" {
            peer.options.set_http_version(1, 1);
        } else if cfg.protocol == "auto" {
            // Lock protocol on first connection: probe h2 (if TLS) else lock h1
            let routes = Arc::clone(&self.routes);
            let routes_path = self.routes_path.clone();
            let host_key = host_no_port.to_string();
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
                        if let Ok(json) = serde_json::to_string_pretty(&next) {
                            let _ = std::fs::write(&routes_path, json);
                        }
                        routes.store(Arc::new(next));
                    }
                }
            });
        }
        peer.options.connection_timeout = Some(Duration::from_millis(cfg.connect_timeout_ms));
        peer.options.read_timeout = Some(Duration::from_millis(cfg.read_timeout_ms));
        peer.options.write_timeout = Some(Duration::from_millis(cfg.write_timeout_ms));
        peer.options.idle_timeout = Some(Duration::from_secs(cfg.idle_timeout_secs));
        peer.options.tcp_fast_open = false;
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
        let host_no_port = host.split(':').next().unwrap_or(host);
        if let Some(cfg) = self.routes.load().get(host_no_port) {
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
        _ctx: &mut Self::CTX,
    ) -> Result<()> {
        let host = session
            .req_header()
            .headers
            .get("host")
            .and_then(|v| v.to_str().ok())
            .or_else(|| session.req_header().uri.host())
            .unwrap_or("");
        let host_no_port = host.split(':').next().unwrap_or(host);
        if let Some(cfg) = self.routes.load().get(host_no_port) {
            for (k, v) in &cfg.response_headers {
                let _ = upstream_response.insert_header(k.clone(), v.as_str());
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
        let host_no_port = host.split(':').next().unwrap_or(host);
        if host_no_port == self.oauth.admin_host || host_no_port.is_empty() {
            return;
        }
        let status = session
            .response_written()
            .map(|r| r.status.as_u16())
            .unwrap_or(if e.is_some() { 502 } else { 0 });
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let entry = UpstreamStatus {
            last_seen_unix: now,
            status,
            ok: e.is_none() && status > 0 && status < 500,
        };
        if let Ok(mut guard) = self.statuses.lock() {
            guard.insert(host_no_port.to_string(), entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
