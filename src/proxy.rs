use crate::admin::{handle_admin, send_response};
use crate::config::{load_or_default_routes, load_or_default_users, OAuthConfig, UpstreamConfig, UpstreamStatus};
use arc_swap::ArcSwap;
use async_trait::async_trait;
use futures_util::FutureExt;
use pingora::http::ResponseHeader;
use pingora::prelude::*;
use pingora::proxy::{ProxyHttp, Session};
use rustc_hash::{FxHashMap, FxHashSet};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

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
}

impl BastionProxy {
    pub fn new(routes_path: PathBuf) -> Self {
        let routes = load_or_default_routes(&routes_path);
        let oauth = OAuthConfig::from_env();
        let users_path = PathBuf::from("/etc/pingora-proxy/users.json");
        let users = load_or_default_users(&users_path, &oauth.allowed_emails);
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
        }
    }
}

#[async_trait]
impl ProxyHttp for BastionProxy {
    type CTX = ();
    fn new_ctx(&self) -> Self::CTX {}

    async fn request_filter(&self, session: &mut Session, _ctx: &mut Self::CTX) -> Result<bool> {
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

        let is_tls = session
            .server_addr()
            .and_then(|a| a.as_inet())
            .map(|a| a.port() == 443)
            .unwrap_or(true);

        let is_admin = host_no_port == self.oauth.admin_host;
        let known_route = self.routes.load().contains_key(host_no_port);

        if !is_admin && !known_route {
            return Err(Error::new_str("Unknown host"));
        }

        let path = session.req_header().uri.path();
        if let Some(token) = path.strip_prefix("/.well-known/acme-challenge/") {
            let safe_token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
            let challenge_file = format!("/var/www/certbot/.well-known/acme-challenge/{}", safe_token);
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
            ))
            .catch_unwind()
            .await
            {
                Ok(res) => res,
                Err(_) => send_response(session, 500, "text/plain", "Internal Server Error", &[]).await,
            };
        }

        Ok(false)
    }

    async fn upstream_peer(
        &self,
        session: &mut Session,
        _ctx: &mut Self::CTX,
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

        let mut peer = Box::new(HttpPeer::new(cfg.addr.as_str(), cfg.tls, cfg.sni.clone()));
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
        Ok(())
    }

    async fn logging(
        &self,
        session: &mut Session,
        e: Option<&Error>,
        _ctx: &mut Self::CTX,
    ) {
        self.active_conns.fetch_sub(1, Ordering::Relaxed);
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
