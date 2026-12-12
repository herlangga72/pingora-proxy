//! SQLite persistence for the control plane.
//!
//! JSON files are convenient for a single writer on a quiet box, but a
//! truncated write or two racing admin requests can lose the whole table. This
//! store keeps every table in one transactional database with WAL enabled, and
//! imports the legacy JSON files exactly once.

use crate::core::config::{CertEntry, UpstreamConfig};
use crate::features::nodes::registry::NodeRecord;
use rusqlite::{params, Connection, OptionalExtension};
use rustc_hash::{FxHashMap, FxHashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Db {
    conn: Mutex<Connection>,
    path: PathBuf,
}

impl Db {
    pub fn open(path: &Path) -> Result<Arc<Self>, String> {
        #[cfg(unix)]
        unsafe {
            // SQLite creates -wal and -shm with the process umask. Keep the
            // whole store private even if the service manager's umask is 022.
            libc::umask(0o077);
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let conn = Connection::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| format!("busy_timeout: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS routes (
                 host TEXT PRIMARY KEY,
                 config TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS users (
                 email TEXT PRIMARY KEY
             );
             CREATE TABLE IF NOT EXISTS nodes (
                 id TEXT PRIMARY KEY,
                 record TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS certs (
                 pattern TEXT PRIMARY KEY,
                 cert_path TEXT NOT NULL,
                 key_path TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )
        .map_err(|e| format!("schema: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for candidate in [
                path.to_path_buf(),
                PathBuf::from(format!("{}-wal", path.display())),
                PathBuf::from(format!("{}-shm", path.display())),
            ] {
                if candidate.exists() {
                    let _ =
                        std::fs::set_permissions(candidate, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
        Ok(Arc::new(Self {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_setting(&self, key: &str) -> Result<Option<String>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn save_setting(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn
            .lock()
            .map_err(|_| "database lock poisoned".to_string())
    }

    pub fn load_routes(&self) -> Result<FxHashMap<String, UpstreamConfig>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT host, config FROM routes")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut map = FxHashMap::default();
        for row in rows {
            let (host, config) = row.map_err(|e| e.to_string())?;
            match serde_json::from_str::<UpstreamConfig>(&config) {
                Ok(mut cfg) => {
                    cfg.ensure_lb_state();
                    map.insert(host, cfg);
                }
                Err(error) => log::error!("ignoring corrupt route {host}: {error}"),
            }
        }
        Ok(map)
    }

    pub fn save_routes(&self, routes: &FxHashMap<String, UpstreamConfig>) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM routes", []).map_err(|e| e.to_string())?;
        {
            let mut insert = tx
                .prepare("INSERT INTO routes (host, config) VALUES (?1, ?2)")
                .map_err(|e| e.to_string())?;
            for (host, cfg) in routes {
                let json = serde_json::to_string(cfg).map_err(|e| e.to_string())?;
                insert.execute(params![host, json]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn routes_initialized(&self) -> Result<bool, String> {
        self.meta_flag("routes_initialized")
    }

    pub fn mark_routes_initialized(&self) -> Result<(), String> {
        self.set_meta("routes_initialized", "1")
    }

    pub fn load_users(&self) -> Result<FxHashSet<String>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT email FROM users")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut set = FxHashSet::default();
        for row in rows {
            set.insert(row.map_err(|e| e.to_string())?);
        }
        Ok(set)
    }

    pub fn save_users(&self, users: &FxHashSet<String>) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM users", []).map_err(|e| e.to_string())?;
        {
            let mut insert = tx
                .prepare("INSERT INTO users (email) VALUES (?1)")
                .map_err(|e| e.to_string())?;
            for email in users {
                insert.execute(params![email]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn users_initialized(&self) -> Result<bool, String> {
        self.meta_flag("users_initialized")
    }

    pub fn mark_users_initialized(&self) -> Result<(), String> {
        self.set_meta("users_initialized", "1")
    }

    pub fn load_nodes(&self) -> Result<FxHashMap<String, NodeRecord>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT id, record FROM nodes")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        let mut map = FxHashMap::default();
        for row in rows {
            let (id, record) = row.map_err(|e| e.to_string())?;
            match serde_json::from_str::<NodeRecord>(&record) {
                Ok(mut node) => {
                    for cfg in node.routes.values_mut() {
                        cfg.ensure_lb_state();
                    }
                    map.insert(id, node);
                }
                Err(error) => log::error!("ignoring corrupt node {id}: {error}"),
            }
        }
        Ok(map)
    }

    pub fn save_nodes(&self, nodes: &FxHashMap<String, NodeRecord>) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM nodes", []).map_err(|e| e.to_string())?;
        {
            let mut insert = tx
                .prepare("INSERT INTO nodes (id, record) VALUES (?1, ?2)")
                .map_err(|e| e.to_string())?;
            for (id, node) in nodes {
                let json = serde_json::to_string(node).map_err(|e| e.to_string())?;
                insert.execute(params![id, json]).map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn nodes_initialized(&self) -> Result<bool, String> {
        self.meta_flag("nodes_initialized")
    }

    pub fn mark_nodes_initialized(&self) -> Result<(), String> {
        self.set_meta("nodes_initialized", "1")
    }

    pub fn load_certs(&self) -> Result<Vec<CertEntry>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT pattern, cert_path, key_path FROM certs ORDER BY pattern")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(CertEntry {
                    pattern: row.get(0)?,
                    cert_path: row.get(1)?,
                    key_path: row.get(2)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn save_certs(&self, certs: &[CertEntry]) -> Result<(), String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM certs", []).map_err(|e| e.to_string())?;
        {
            let mut insert = tx
                .prepare("INSERT INTO certs (pattern, cert_path, key_path) VALUES (?1, ?2, ?3)")
                .map_err(|e| e.to_string())?;
            for cert in certs {
                insert
                    .execute(params![cert.pattern, cert.cert_path, cert.key_path])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn certs_initialized(&self) -> Result<bool, String> {
        self.meta_flag("certs_initialized")
    }

    pub fn mark_certs_initialized(&self) -> Result<(), String> {
        self.set_meta("certs_initialized", "1")
    }

    fn meta_flag(&self, key: &str) -> Result<bool, String> {
        let conn = self.lock()?;
        let value: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())?;
        Ok(value.as_deref() == Some("1"))
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Open the database only when `DB_FILE` is configured. Edge nodes leave it
/// unset and keep their small local route file; the control plane sets it.
pub fn open_from_env() -> Option<Arc<Db>> {
    let path = std::env::var("DB_FILE").ok()?;
    match Db::open(Path::new(&path)) {
        Ok(db) => {
            log::info!("sqlite store: {}", db.path().display());
            Some(db)
        }
        Err(error) => {
            log::error!("sqlite store disabled: {error}");
            None
        }
    }
}

pub fn persist_routes(
    db: Option<&Db>,
    path: &Path,
    routes: &FxHashMap<String, UpstreamConfig>,
) {
    if let Some(db) = db {
        if let Err(error) = db.save_routes(routes) {
            log::error!("cannot save routes to sqlite: {error}");
        }
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(routes) {
        let _ = std::fs::write(path, json);
    }
}

pub fn persist_users(db: Option<&Db>, path: &Path, users: &FxHashSet<String>) {
    if let Some(db) = db {
        if let Err(error) = db.save_users(users) {
            log::error!("cannot save users to sqlite: {error}");
        }
        return;
    }
    if let Ok(json) = serde_json::to_string_pretty(users) {
        let _ = std::fs::write(path, json);
    }
}

pub fn persist_certs(db: Option<&Db>, path: &Path, certs: &[CertEntry]) {
    if let Some(db) = db {
        if let Err(error) = db.save_certs(certs) {
            log::error!("cannot save certs to sqlite: {error}");
        }
        return;
    }
    if let Ok(json) = serde_json::to_string_pretty(certs) {
        let _ = std::fs::write(path, json);
    }
}
