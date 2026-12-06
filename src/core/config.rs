use hmac::{Hmac, Mac};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct OAuthConfig {
    pub admin_host: String,
    pub client_id: String,
    pub client_secret: String,
    pub session_secret: String,
    pub allowed_emails: FxHashSet<String>,
}

impl OAuthConfig {
    pub fn from_env() -> Self {
        let admin_host = std::env::var("ADMIN_HOST")
            .unwrap_or_else(|_| "proxy-admin.example.com".to_string());
        let client_id = std::env::var("GOOGLE_CLIENT_ID").unwrap_or_default();
        let client_secret = std::env::var("GOOGLE_CLIENT_SECRET").unwrap_or_default();
        let session_secret = std::env::var("SESSION_SECRET")
            .unwrap_or_else(|_| "change-me-in-production-32-bytes!".to_string());
        let allowed_emails = std::env::var("ALLOWED_EMAILS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        Self {
            admin_host,
            client_id,
            client_secret,
            session_secret,
            allowed_emails,
        }
    }

    pub fn sign_session(&self, email: &str) -> String {
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            + 86400; // 24h TTL
        let payload = format!("{}|{}", email, exp);
        let mut mac = HmacSha256::new_from_slice(self.session_secret.as_bytes()).unwrap();
        mac.update(payload.as_bytes());
        let sig = hex::encode(mac.finalize().into_bytes());
        format!("{}|{}", payload, sig)
    }

    pub fn verify_session(&self, cookie_val: &str, allowed: &FxHashSet<String>) -> Option<String> {
        let parts: Vec<&str> = cookie_val.split('|').collect();
        if parts.len() != 3 {
            return None;
        }
        let (email, exp_str, sig_hex) = (parts[0], parts[1], parts[2]);
        let exp: u64 = exp_str.parse().ok()?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if now > exp {
            return None;
        }
        let payload = format!("{}|{}", email, exp_str);
        let mut mac = HmacSha256::new_from_slice(self.session_secret.as_bytes()).ok()?;
        mac.update(payload.as_bytes());
        let expected = hex::encode(mac.finalize().into_bytes());
        if expected == sig_hex && allowed.contains(&email.to_lowercase()) {
            Some(email.to_string())
        } else {
            None
        }
    }
}

pub fn load_or_default_users(
    path: &PathBuf,
    env_allowed: &FxHashSet<String>,
    db: Option<&crate::core::store::Db>,
) -> FxHashSet<String> {
    if let Some(db) = db {
        match db.users_initialized() {
            Ok(true) => return db.load_users().unwrap_or_else(|_| env_allowed.clone()),
            Ok(false) => {}
            Err(error) => log::error!("cannot read users state: {error}"),
        }
        let legacy = std::fs::read_to_string(path)
            .ok()
            .and_then(|data| serde_json::from_str::<FxHashSet<String>>(&data).ok())
            .filter(|set| !set.is_empty());
        let set = legacy.unwrap_or_else(|| env_allowed.clone());
        if let Err(error) = db.save_users(&set) {
            log::error!("cannot save users to sqlite: {error}");
        }
        let _ = db.mark_users_initialized();
        return set;
    }
    if let Ok(data) = std::fs::read_to_string(path) {
        if let Ok(set) = serde_json::from_str::<FxHashSet<String>>(&data) {
            if !set.is_empty() {
                return set;
            }
        }
    }
    let set = env_allowed.clone();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&set) {
        let _ = std::fs::write(path, json);
    }
    set
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LoadBalanceMode {
    #[default]
    RoundRobin,
    LeastConn,
    IpHash,
    Random,
}

/// Per-route load-balancer state. Shared across config clones so counters
/// survive an ArcSwap reload of the routes map.
#[derive(Default)]
pub(crate) struct LbState {
    pub(crate) rr: AtomicUsize,
    pub(crate) active: Vec<AtomicUsize>,
    pub(crate) rng: AtomicU64,
}

impl LbState {
    fn with_len(n: usize) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;
        Self {
            rr: AtomicUsize::new(0),
            active: (0..n).map(|_| AtomicUsize::new(0)).collect(),
            rng: AtomicU64::new(seed),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct UpstreamConfig {
    #[serde(default)]
    pub description: String,
    pub addr: String,
    #[serde(default)]
    pub backends: Vec<String>,
    #[serde(default)]
    pub lb_mode: LoadBalanceMode,
    #[serde(default)]
    pub tls: bool,
    #[serde(default)]
    pub sni: String,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_io_timeout_ms")]
    pub read_timeout_ms: u64,
    #[serde(default = "default_io_timeout_ms")]
    pub write_timeout_ms: u64,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub tcp_keepalive: bool,
    #[serde(default)]
    pub wireguard: bool,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default)]
    pub path_prefix: Option<String>,
    #[serde(default)]
    pub strip_prefix: bool,
    #[serde(default)]
    pub request_headers: FxHashMap<String, String>,
    #[serde(default)]
    pub response_headers: FxHashMap<String, String>,
    #[serde(default)]
    pub max_body_size_mb: Option<u64>,
    #[serde(default)]
    pub redirect_url: Option<String>,
    #[serde(default)]
    pub redirect_code: Option<u16>,
    #[serde(default)]
    pub gzip: bool,
    #[serde(default)]
    pub compression: Vec<String>,
    #[serde(default)]
    pub allowed_ips: Vec<String>,
    #[serde(default)]
    pub blocked_ips: Vec<String>,
    #[serde(default)]
    pub rate_limit_rps: Option<u32>,
    #[serde(default)]
    pub static_root: Option<String>,
    #[serde(skip)]
    pub(crate) lb_state: Arc<LbState>,
}

fn default_protocol() -> String {
    "auto".to_string()
}

fn default_connect_timeout_ms() -> u64 {
    5_000
}
fn default_io_timeout_ms() -> u64 {
    30_000
}
fn default_idle_timeout_secs() -> u64 {
    60
}
fn default_true() -> bool {
    true
}

impl UpstreamConfig {
    pub fn plain(addr: &str) -> Self {
        let is_wg = addr.starts_with("10.8.");
        Self {
            description: String::new(),
            addr: addr.to_string(),
            backends: Vec::new(),
            lb_mode: LoadBalanceMode::default(),
            tls: false,
            sni: String::new(),
            connect_timeout_ms: default_connect_timeout_ms(),
            read_timeout_ms: default_io_timeout_ms(),
            write_timeout_ms: default_io_timeout_ms(),
            idle_timeout_secs: default_idle_timeout_secs(),
            tcp_keepalive: true,
            wireguard: is_wg,
            protocol: default_protocol(),
            path_prefix: None,
            strip_prefix: false,
            request_headers: FxHashMap::default(),
            response_headers: FxHashMap::default(),
            max_body_size_mb: None,
            redirect_url: None,
            redirect_code: None,
            gzip: false,
            compression: Vec::new(),
            allowed_ips: Vec::new(),
            blocked_ips: Vec::new(),
            rate_limit_rps: None,
            static_root: None,
            lb_state: Arc::new(LbState::with_len(0)),
        }
    }

    /// Resize/initialize the per-route LB state after a config load or edit.
    /// Existing state is kept when the backend count is unchanged so counters
    /// are not reset on every admin save.
    pub(crate) fn ensure_lb_state(&mut self) {
        if self.lb_state.active.len() != self.backends.len() {
            self.lb_state = Arc::new(LbState::with_len(self.backends.len()));
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct UpstreamStatus {
    pub last_seen_unix: u64,
    pub status: u16,
    pub ok: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CertEntry {
    pub pattern: String,
    pub cert_path: String,
    pub key_path: String,
}

#[derive(Serialize, Deserialize)]
pub struct RouteEntry {
    pub host: String,
    pub upstream: UpstreamConfig,
}

pub fn load_or_default_routes(
    path: &PathBuf,
    db: Option<&crate::core::store::Db>,
) -> FxHashMap<String, UpstreamConfig> {
    if let Some(db) = db {
        match db.routes_initialized() {
            Ok(true) => return db.load_routes().unwrap_or_default(),
            Ok(false) => {}
            Err(error) => log::error!("cannot read routes state: {error}"),
        }
        let legacy = std::fs::read_to_string(path)
            .ok()
            .and_then(|data| serde_json::from_str::<FxHashMap<String, UpstreamConfig>>(&data).ok());
        let mut routes = match legacy {
            Some(mut map) => {
                for cfg in map.values_mut() {
                    cfg.ensure_lb_state();
                }
                map
            }
            None => default_routes(),
        };
        for cfg in routes.values_mut() {
            cfg.ensure_lb_state();
        }
        if let Err(error) = db.save_routes(&routes) {
            log::error!("cannot save routes to sqlite: {error}");
        }
        let _ = db.mark_routes_initialized();
        return routes;
    }
    if let Ok(data) = std::fs::read_to_string(path) {
        if let Ok(mut map) = serde_json::from_str::<FxHashMap<String, UpstreamConfig>>(&data) {
            for cfg in map.values_mut() {
                cfg.ensure_lb_state();
            }
            return map;
        }
    }
    let routes = default_routes();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&routes) {
        let _ = std::fs::write(path, json);
    }
    routes
}

fn default_routes() -> FxHashMap<String, UpstreamConfig> {
    let mut routes = FxHashMap::default();
    let defaults = [
        ("server.example.com", "127.0.0.1:9090"),
        ("uptime.example.com", "10.8.0.2:80"),
        ("app.example.com", "10.8.0.2:80"),
        ("dev-app.example.com", "10.8.0.2:80"),
        ("grafana.example.com", "10.8.0.2:80"),
        ("newsletter.example.com", "10.8.0.2:80"),
        ("airflow.example.com", "10.8.0.2:80"),
        ("pdf.example.com", "10.8.0.2:80"),
        ("notes.example.com", "10.8.0.2:80"),
        ("email.example.com", "127.0.0.1:3000"),
        ("home.example.com", "10.8.0.2:9090"),
        ("etl.example.com", "10.8.0.2:12000"),
        ("automation.example.com", "10.8.0.2:5678"),
        ("llm.example.com", "10.8.0.2:80"),
        ("clickhouse.example.com", "10.8.0.2:30000"),
        ("wireguard.example.com", "127.0.0.1:51821"),
        ("vault.example.com", "127.0.0.1:5002"),
        ("wireguard-client.example.com", "127.0.0.1:12001"),
        ("example.com", "127.0.0.1:5100"),
    ];
    for (k, v) in defaults {
        let mut cfg = UpstreamConfig::plain(v);
        cfg.ensure_lb_state();
        routes.insert(k.to_string(), cfg);
    }
    routes
}
