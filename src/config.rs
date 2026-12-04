use hmac::{Hmac, Mac};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::path::PathBuf;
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

pub fn load_or_default_users(path: &PathBuf, env_allowed: &FxHashSet<String>) -> FxHashSet<String> {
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

#[derive(Clone, Serialize, Deserialize)]
pub struct UpstreamConfig {
    pub addr: String,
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
            addr: addr.to_string(),
            tls: false,
            sni: String::new(),
            connect_timeout_ms: default_connect_timeout_ms(),
            read_timeout_ms: default_io_timeout_ms(),
            write_timeout_ms: default_io_timeout_ms(),
            idle_timeout_secs: default_idle_timeout_secs(),
            tcp_keepalive: true,
            wireguard: is_wg,
            protocol: default_protocol(),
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

pub fn load_or_default_routes(path: &PathBuf) -> FxHashMap<String, UpstreamConfig> {
    if let Ok(data) = std::fs::read_to_string(path) {
        if let Ok(map) = serde_json::from_str::<FxHashMap<String, UpstreamConfig>>(&data) {
            return map;
        }
    }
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
        routes.insert(k.to_string(), UpstreamConfig::plain(v));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&routes) {
        let _ = std::fs::write(path, json);
    }
    routes
}
