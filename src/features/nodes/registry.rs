use crate::core::config::UpstreamConfig;
use rand::RngCore;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Serialize, Deserialize)]
pub struct NodeRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub host: String,
    pub wg_ip: String,
    pub port: u16,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub token_hash: String,
    #[serde(default)]
    pub created_unix: u64,
    #[serde(default)]
    pub routes: FxHashMap<String, UpstreamConfig>,
    #[serde(default)]
    pub wg_interface: String,
    #[serde(default)]
    pub wg_public_key: String,
    #[serde(default)]
    pub ssh_user: String,
    #[serde(default = "default_ssh_port")]
    pub ssh_port: u16,
}

fn default_true() -> bool {
    true
}

fn default_ssh_port() -> u16 {
    22
}

#[derive(Clone, Default)]
struct Runtime {
    last_seen_unix: u64,
    hostname: String,
    version: String,
    wg_ip: String,
    port: u16,
    tcp_ok: bool,
    tcp_checked_unix: u64,
}

#[derive(Clone, Serialize)]
pub struct NodeView {
    pub id: String,
    pub name: String,
    pub host: String,
    pub wg_ip: String,
    pub port: u16,
    pub enabled: bool,
    pub online: bool,
    pub tcp_ok: bool,
    pub tcp_checked_unix: u64,
    pub last_seen_unix: u64,
    pub hostname: String,
    pub version: String,
    pub routes_count: usize,
    pub routes: FxHashMap<String, UpstreamConfig>,
    pub created_unix: u64,
    #[serde(default)]
    pub wg_interface: String,
    #[serde(default)]
    pub wg_name: String,
    #[serde(default)]
    pub wg_connected: bool,
    #[serde(default)]
    pub wg_handshake_unix: u64,
    #[serde(default)]
    pub wg_endpoint: String,
    #[serde(default)]
    pub ssh_user: String,
    #[serde(default = "default_ssh_port")]
    pub ssh_port: u16,
}

#[derive(Clone, Copy, Default)]
pub struct NodeMeta<'a> {
    pub hostname: &'a str,
    pub version: &'a str,
    pub wg_ip: &'a str,
    pub port: u16,
}

#[derive(Default)]
struct Inner {
    nodes: FxHashMap<String, NodeRecord>,
    runtime: FxHashMap<String, Runtime>,
}

#[derive(Clone)]
pub struct NodeRegistry {
    inner: Arc<Mutex<Inner>>,
    path: PathBuf,
    db: Option<Arc<crate::core::store::Db>>,
    monitor_started: Arc<AtomicBool>,
    tcp_check_interval_secs: u64,
}

impl NodeRegistry {
    pub fn load_with_db(path: PathBuf, db: Option<Arc<crate::core::store::Db>>) -> Self {
        let mut inner = Inner::default();
        if let Some(db) = db.as_deref() {
            let initialized = db.nodes_initialized().unwrap_or(false);
            if initialized {
                match db.load_nodes() {
                    Ok(nodes) => inner.nodes = nodes,
                    Err(error) => log::error!("cannot load nodes from sqlite: {error}"),
                }
            } else {
                if let Ok(data) = std::fs::read_to_string(&path) {
                    if let Ok(mut nodes) =
                        serde_json::from_str::<FxHashMap<String, NodeRecord>>(&data)
                    {
                        for node in nodes.values_mut() {
                            for cfg in node.routes.values_mut() {
                                cfg.ensure_lb_state();
                            }
                        }
                        inner.nodes = nodes;
                    }
                }
                if let Err(error) = db.save_nodes(&inner.nodes) {
                    log::error!("cannot migrate nodes to sqlite: {error}");
                } else {
                    let _ = db.mark_nodes_initialized();
                    log::info!("migrated {} nodes into sqlite", inner.nodes.len());
                }
            }
        } else if let Ok(data) = std::fs::read_to_string(&path) {
            if let Ok(mut nodes) = serde_json::from_str::<FxHashMap<String, NodeRecord>>(&data) {
                for node in nodes.values_mut() {
                    for cfg in node.routes.values_mut() {
                        cfg.ensure_lb_state();
                    }
                }
                inner.nodes = nodes;
            }
        }
        let tcp_check_interval_secs = std::env::var("NODE_TCP_CHECK_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(15)
            .max(2);
        let registry = Self {
            inner: Arc::new(Mutex::new(inner)),
            path,
            db,
            monitor_started: Arc::new(AtomicBool::new(false)),
            tcp_check_interval_secs,
        };
        registry.start_tcp_monitor();
        registry
    }

    /// Probe every enabled node's WireGuard listener. This is deliberately a
    /// TCP check, not a route-pull heartbeat: a node whose sync timer is stuck
    /// should still show offline if its listener is unreachable, and a node
    /// with a working listener should show online even before its next pull.
    pub fn start_tcp_monitor(&self) {
        if std::env::var("DISABLE_NODE_TCP_CHECK")
            .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
            .unwrap_or(false)
        {
            return;
        }
        if self.monitor_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let registry = self.clone();
        std::thread::spawn(move || {
            let interval = registry.tcp_check_interval_secs;
            loop {
                registry.check_tcp_peers();
                std::thread::sleep(Duration::from_secs(interval));
            }
        });
    }

    fn check_tcp_peers(&self) {
        let peers: Vec<(String, String, u16)> = {
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            inner
                .nodes
                .values()
                .filter(|node| node.enabled && !node.wg_ip.is_empty() && node.port != 0)
                .map(|node| (node.id.clone(), node.wg_ip.clone(), node.port))
                .collect()
        };
        if peers.is_empty() {
            return;
        }
        let timeout = std::env::var("NODE_TCP_CHECK_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(1500)
            .clamp(50, 10_000);
        let timeout = Duration::from_millis(timeout);
        let results: Vec<(String, bool)> = std::thread::scope(|scope| {
            let handles: Vec<_> = peers
                .into_iter()
                .map(|(id, host, port)| {
                    scope.spawn(move || (id, tcp_connect(&host, port, timeout)))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap_or_else(|_| (String::new(), false)))
                .collect()
        });
        let now = now_unix();
        if let Ok(mut inner) = self.inner.lock() {
            for (id, ok) in results {
                if let Some(runtime) = inner.runtime.get_mut(&id) {
                    runtime.tcp_ok = ok;
                    runtime.tcp_checked_unix = now;
                }
            }
        }
    }

    fn save_locked(&self, inner: &Inner) {
        if let Some(db) = self.db.as_deref() {
            if let Err(error) = db.save_nodes(&inner.nodes) {
                log::error!("cannot save nodes to sqlite: {error}");
            }
            return;
        }
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&inner.nodes) {
            let _ = std::fs::write(&self.path, json);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    pub fn list(&self) -> Vec<NodeView> {
        let inner = self.inner.lock().unwrap();
        let now = now_unix();
        let mut out: Vec<NodeView> = inner
            .nodes
            .values()
            .map(|node| {
                let rt = inner.runtime.get(&node.id).cloned().unwrap_or_default();
                self.view(node, Some(&rt), now)
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    pub fn create(
        &self,
        name: &str,
        host: &str,
        wg_ip: &str,
        port: u16,
        ssh_user: &str,
        ssh_port: u16,
    ) -> Option<(NodeView, String)> {
        let token = random_hex(32);
        let token_hash = hash_token(&token);
        let id = {
            let inner = self.inner.lock().unwrap();
            let mut candidate;
            loop {
                candidate = format!("node-{}", random_hex(4));
                if !inner.nodes.contains_key(&candidate) {
                    break;
                }
            }
            candidate
        };
        let mut routes = FxHashMap::default();
        if !host.is_empty() {
            let mut cfg = UpstreamConfig::plain("127.0.0.1:1");
            cfg.static_root = Some("/srv/pingora-node".to_string());
            routes.insert(host.to_string(), cfg);
        }
        let record = NodeRecord {
            id: id.clone(),
            name: if name.is_empty() {
                host.to_string()
            } else {
                name.to_string()
            },
            host: host.to_string(),
            wg_ip: wg_ip.to_string(),
            port,
            enabled: true,
            token_hash,
            created_unix: now_unix(),
            routes,
            wg_interface: String::new(),
            wg_public_key: String::new(),
            ssh_user: ssh_user.to_string(),
            ssh_port: if ssh_port == 0 { 22 } else { ssh_port },
        };
        let mut inner = self.inner.lock().unwrap();
        inner.nodes.insert(id.clone(), record.clone());
        inner.runtime.insert(id.clone(), Runtime::default());
        self.save_locked(&inner);
        let view = self.view(&record, None, now_unix());
        Some((view, token))
    }

    fn view(&self, node: &NodeRecord, rt: Option<&Runtime>, now: u64) -> NodeView {
        let rt = rt.cloned().unwrap_or_default();
        let stale_after = self.tcp_check_interval_secs.saturating_mul(3).max(30);
        NodeView {
            id: node.id.clone(),
            name: node.name.clone(),
            host: node.host.clone(),
            wg_ip: if rt.wg_ip.is_empty() {
                node.wg_ip.clone()
            } else {
                rt.wg_ip.clone()
            },
            port: if rt.port == 0 { node.port } else { rt.port },
            enabled: node.enabled,
            online: node.enabled
                && rt.tcp_ok
                && rt.tcp_checked_unix > 0
                && now.saturating_sub(rt.tcp_checked_unix) <= stale_after,
            tcp_ok: rt.tcp_ok,
            tcp_checked_unix: rt.tcp_checked_unix,
            last_seen_unix: rt.last_seen_unix,
            hostname: rt.hostname,
            version: rt.version,
            routes_count: node.routes.len(),
            routes: node.routes.clone(),
            created_unix: node.created_unix,
            wg_interface: String::new(),
            wg_name: String::new(),
            wg_connected: false,
            wg_handshake_unix: 0,
            wg_endpoint: String::new(),
            ssh_user: node.ssh_user.clone(),
            ssh_port: node.ssh_port,
        }
    }

    pub fn get(&self, id: &str) -> Option<NodeRecord> {
        self.inner.lock().ok()?.nodes.get(id).cloned()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &self,
        id: &str,
        name: &str,
        host: &str,
        wg_ip: &str,
        port: u16,
        ssh_user: &str,
        ssh_port: u16,
    ) -> Option<NodeView> {
        let mut inner = self.inner.lock().ok()?;
        let runtime = inner.runtime.get(id).cloned();
        let node = inner.nodes.get_mut(id)?;
        node.name = name.to_string();
        node.host = host.to_string();
        node.wg_ip = wg_ip.to_string();
        node.port = port;
        node.ssh_user = ssh_user.to_string();
        node.ssh_port = if ssh_port == 0 { 22 } else { ssh_port };
        let view = self.view(node, runtime.as_ref(), now_unix());
        self.save_locked(&inner);
        Some(view)
    }

    pub fn rotate_token(&self, id: &str) -> Option<(NodeView, String)> {
        let token = random_hex(32);
        let token_hash = hash_token(&token);
        let mut inner = self.inner.lock().ok()?;
        let runtime = inner.runtime.get(id).cloned();
        let node = inner.nodes.get_mut(id)?;
        node.token_hash = token_hash;
        let view = self.view(node, runtime.as_ref(), now_unix());
        self.save_locked(&inner);
        Some((view, token))
    }

    pub fn set_routes(&self, id: &str, mut routes: FxHashMap<String, UpstreamConfig>) -> bool {
        for cfg in routes.values_mut() {
            cfg.ensure_lb_state();
        }
        let mut inner = self.inner.lock().unwrap();
        let Some(node) = inner.nodes.get_mut(id) else {
            return false;
        };
        node.routes = routes;
        self.save_locked(&inner);
        true
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(node) = inner.nodes.get_mut(id) else {
            return false;
        };
        node.enabled = enabled;
        self.save_locked(&inner);
        true
    }

    pub fn set_wg_identity(
        &self,
        id: &str,
        wg_interface: &str,
        wg_public_key: &str,
    ) -> Option<NodeView> {
        let mut inner = self.inner.lock().ok()?;
        let runtime = inner.runtime.get(id).cloned();
        let node = inner.nodes.get_mut(id)?;
        node.wg_interface = wg_interface.to_string();
        node.wg_public_key = wg_public_key.to_string();
        let view = self.view(node, runtime.as_ref(), now_unix());
        self.save_locked(&inner);
        Some(view)
    }

    pub fn delete(&self, id: &str) -> Option<NodeRecord> {
        let mut inner = self.inner.lock().unwrap();
        let removed = inner.nodes.remove(id)?;
        inner.runtime.remove(id);
        self.save_locked(&inner);
        Some(removed)
    }

    /// Called by the headless node on every config pull. The pull doubles as a
    /// heartbeat, so no separate liveness protocol is needed.
    pub fn config(
        &self,
        token: &str,
        meta: NodeMeta<'_>,
    ) -> Option<(String, FxHashMap<String, UpstreamConfig>)> {
        let hash = hash_token(token);
        let mut inner = self.inner.lock().unwrap();
        let node = inner
            .nodes
            .values()
            .find(|node| node.enabled && node.token_hash == hash)
            .cloned()?;
        let rt = inner.runtime.entry(node.id.clone()).or_default();
        rt.last_seen_unix = now_unix();
        if !meta.hostname.is_empty() {
            rt.hostname = meta.hostname.to_string();
        }
        if !meta.version.is_empty() {
            rt.version = meta.version.to_string();
        }
        if !meta.wg_ip.is_empty() {
            rt.wg_ip = meta.wg_ip.to_string();
        }
        if meta.port != 0 {
            rt.port = meta.port;
        }
        Some((node.id, node.routes))
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn tcp_connect(host: &str, port: u16, timeout: Duration) -> bool {
    let Ok(addresses) = (host, port).to_socket_addrs() else {
        return false;
    };
    addresses
        .into_iter()
        .any(|address| TcpStream::connect_timeout(&address, timeout).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn tcp_check_detects_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(tcp_connect("127.0.0.1", port, Duration::from_millis(500)));
    }
}
