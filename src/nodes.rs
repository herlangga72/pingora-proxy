use crate::config::UpstreamConfig;
use rand::RngCore;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const ONLINE_WINDOW_SECS: u64 = 120;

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
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Default)]
struct Runtime {
    last_seen_unix: u64,
    hostname: String,
    version: String,
    wg_ip: String,
    port: u16,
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
    pub last_seen_unix: u64,
    pub hostname: String,
    pub version: String,
    pub routes_count: usize,
    pub routes: FxHashMap<String, UpstreamConfig>,
    pub created_unix: u64,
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
}

impl NodeRegistry {
    pub fn load(path: PathBuf) -> Self {
        let mut inner = Inner::default();
        if let Ok(data) = std::fs::read_to_string(&path) {
            if let Ok(mut nodes) = serde_json::from_str::<FxHashMap<String, NodeRecord>>(&data) {
                for node in nodes.values_mut() {
                    for cfg in node.routes.values_mut() {
                        cfg.ensure_lb_state();
                    }
                }
                inner.nodes = nodes;
            }
        }
        Self {
            inner: Arc::new(Mutex::new(inner)),
            path,
        }
    }

    fn save_locked(&self, inner: &Inner) {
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
                Self::view(node, Some(&rt), now)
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
        };
        let mut inner = self.inner.lock().unwrap();
        inner.nodes.insert(id.clone(), record.clone());
        inner.runtime.insert(id.clone(), Runtime::default());
        self.save_locked(&inner);
        let view = Self::view(&record, None, now_unix());
        Some((view, token))
    }

    fn view(node: &NodeRecord, rt: Option<&Runtime>, now: u64) -> NodeView {
        let rt = rt.cloned().unwrap_or_default();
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
                && rt.last_seen_unix > 0
                && now.saturating_sub(rt.last_seen_unix) <= ONLINE_WINDOW_SECS,
            last_seen_unix: rt.last_seen_unix,
            hostname: rt.hostname,
            version: rt.version,
            routes_count: node.routes.len(),
            routes: node.routes.clone(),
            created_unix: node.created_unix,
        }
    }

    pub fn get(&self, id: &str) -> Option<NodeRecord> {
        self.inner.lock().ok()?.nodes.get(id).cloned()
    }

    pub fn update(
        &self,
        id: &str,
        name: &str,
        host: &str,
        wg_ip: &str,
        port: u16,
    ) -> Option<NodeView> {
        let mut inner = self.inner.lock().ok()?;
        let runtime = inner.runtime.get(id).cloned();
        let node = inner.nodes.get_mut(id)?;
        node.name = name.to_string();
        node.host = host.to_string();
        node.wg_ip = wg_ip.to_string();
        node.port = port;
        let view = Self::view(node, runtime.as_ref(), now_unix());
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
        let view = Self::view(node, runtime.as_ref(), now_unix());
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
