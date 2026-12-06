use rand::RngCore;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Append-only, day-rotated connection log. The connection id is an opaque
/// hash used only as a lookup key in these private logs; it is never returned
/// to clients.
pub struct ConnectionLogger {
    dir: PathBuf,
    retention_days: u64,
    node: String,
    current: Mutex<Option<(String, File)>>,
}

impl ConnectionLogger {
    pub fn from_env() -> Self {
        let dir = std::env::var("CONNECTION_LOG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/var/log/pingora-proxy"));
        let retention_days = std::env::var("CONNECTION_LOG_RETENTION_DAYS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(7)
            .max(1);
        let node = std::env::var("NODE_NAME")
            .or_else(|_| std::env::var("NODE_WG_IP"))
            .unwrap_or_else(|_| "control".to_string());
        let logger = Self {
            dir,
            retention_days,
            node,
            current: Mutex::new(None),
        };
        if let Err(err) = fs::create_dir_all(&logger.dir) {
            eprintln!(
                "connection log disabled: cannot create {}: {}",
                logger.dir.display(),
                err
            );
        }
        logger.purge();
        logger
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    /// Opaque, non-reversible lookup key. A random nonce prevents correlation
    /// from the hash alone; the private log row is what makes it analyzable.
    pub fn new_id(&self, client: &str) -> String {
        let mut nonce = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut nonce);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let mut h = Sha256::new();
        h.update(self.node.as_bytes());
        h.update(b"\0");
        h.update(client.as_bytes());
        h.update(b"\0");
        h.update(now.as_nanos().to_be_bytes());
        h.update(nonce);
        hex::encode(&h.finalize()[..16])
    }

    pub fn write(&self, entry: &serde_json::Value) {
        let now = unix_secs();
        let day = utc_day(now);
        let mut rotated = false;
        {
            let Ok(mut guard) = self.current.lock() else {
                return;
            };
            let need_open = guard
                .as_ref()
                .map(|(current_day, _)| current_day != &day)
                .unwrap_or(true);
            if need_open {
                let path = self.dir.join(format!("connections-{day}.log"));
                match OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(&path)
                {
                    Ok(file) => {
                        *guard = Some((day.clone(), file));
                        rotated = true;
                    }
                    Err(err) => {
                        eprintln!(
                            "connection log write failed for {}: {}",
                            path.display(),
                            err
                        );
                        return;
                    }
                }
            }
        }
        if rotated {
            self.purge();
        }
        let Ok(mut guard) = self.current.lock() else {
            return;
        };
        if let Some((_, file)) = guard.as_mut() {
            if let Ok(line) = serde_json::to_string(entry) {
                let _ = writeln!(file, "{line}");
                let _ = file.flush();
            }
        }
    }

    fn purge(&self) {
        let now = unix_secs();
        let cutoff = now.saturating_sub(self.retention_days.saturating_mul(86400));
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with("connections-") || !name.ends_with(".log") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(now);
            if modified < cutoff {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

pub fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Search the private JSONL logs by connection id, host, or URI. This is
/// intentionally a local admin operation; results are not exposed publicly.
pub fn search_connections(query: &str, limit: usize) -> Vec<serde_json::Value> {
    let dir = std::env::var("CONNECTION_LOG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/var/log/pingora-proxy"));
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if name.starts_with("connections-") && name.ends_with(".log") {
                Some(path)
            } else {
                None
            }
        })
        .collect();
    files.sort();
    files.reverse();
    let mut out = Vec::new();
    for file in files {
        let Ok(data) = fs::read_to_string(&file) else {
            continue;
        };
        for line in data.lines().rev() {
            if out.len() >= limit {
                return out;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let id = value.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let host = value.get("host").and_then(|v| v.as_str()).unwrap_or("");
            let uri = value.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            if id.to_ascii_lowercase().contains(&needle)
                || host.to_ascii_lowercase().contains(&needle)
                || uri.to_ascii_lowercase().contains(&needle)
            {
                out.push(value);
            }
        }
    }
    out
}

/// UTC calendar date without pulling in a date/time crate.
fn utc_day(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::utc_day;

    #[test]
    fn day_format_is_stable() {
        assert_eq!(utc_day(0), "1970-01-01");
        assert_eq!(utc_day(1_796_431_715), "2026-12-05");
    }
}
