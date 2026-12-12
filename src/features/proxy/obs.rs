use rand::RngCore;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Append-only, day-rotated connection log. The connection id is an opaque
/// hash used only as a lookup key in these private logs; it is never returned
/// to clients.
///
/// Writes are handed to a single background thread over a bounded channel.
/// The request path never touches the log file, which keeps logging latency
/// predictable under load and lets the writer batch many entries into one
/// `write` syscall.
pub struct ConnectionLogger {
    node: String,
    tx: Option<SyncSender<serde_json::Value>>,
    sample: u64,
    counter: AtomicU64,
    dropped: AtomicU64,
}

impl ConnectionLogger {
    pub fn from_env() -> Self {
        let node = std::env::var("NODE_NAME")
            .or_else(|_| std::env::var("NODE_WG_IP"))
            .unwrap_or_else(|_| "control".to_string());
        let sample = std::env::var("CONNECTION_LOG_SAMPLE")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(1)
            .max(1);
        let disabled = std::env::var("CONNECTION_LOG_DISABLED")
            .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let dir = std::env::var("CONNECTION_LOG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/var/log/pingora-proxy"));
        let retention_days = std::env::var("CONNECTION_LOG_RETENTION_DAYS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(7)
            .max(1);
        let queue = std::env::var("CONNECTION_LOG_QUEUE")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1024)
            .clamp(64, 65_536);

        let tx = if disabled {
            None
        } else if let Err(err) = fs::create_dir_all(&dir) {
            eprintln!(
                "connection log disabled: cannot create {}: {}",
                dir.display(),
                err
            );
            None
        } else {
            purge_dir(&dir, retention_days);
            let (tx, rx) = mpsc::sync_channel(queue);
            let writer_dir = dir.clone();
            match std::thread::Builder::new()
                .name("pingora-connlog".to_string())
                .spawn(move || writer_loop(writer_dir, retention_days, rx))
            {
                Ok(_) => Some(tx),
                Err(err) => {
                    eprintln!("connection log disabled: cannot start writer: {err}");
                    None
                }
            }
        };

        Self {
            node,
            tx,
            sample,
            counter: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Decide once, on the request path, whether this request is logged.
    /// Sampling lives here so callers can skip building the trace entirely
    /// for disabled or sampled-out requests.
    pub fn should_log(&self) -> bool {
        if self.tx.is_none() {
            return false;
        }
        if self.sample > 1 {
            let counter = self.counter.fetch_add(1, Ordering::Relaxed);
            return counter.is_multiple_of(self.sample);
        }
        true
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

    /// Enqueue without blocking the request path. If the writer cannot keep
    /// up, the entry is dropped and counted instead of adding latency.
    pub fn write(&self, entry: serde_json::Value) {
        let Some(tx) = self.tx.as_ref() else {
            return;
        };
        match tx.try_send(entry) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn writer_loop(dir: PathBuf, retention_days: u64, rx: mpsc::Receiver<serde_json::Value>) {
    let mut current: Option<(String, File)> = None;
    let mut buffer: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut last_flush = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(value) => {
                let day = utc_day(unix_secs());
                if current
                    .as_ref()
                    .map(|(current_day, _)| current_day != &day)
                    .unwrap_or(true)
                {
                    flush_buffer(&mut current, &mut buffer);
                    current = open_day(&dir, &day);
                    if current.is_some() {
                        purge_dir(&dir, retention_days);
                    }
                }
                if serde_json::to_writer(&mut buffer, &value).is_ok() {
                    buffer.push(b'\n');
                }
                if buffer.len() >= 64 * 1024 || last_flush.elapsed() >= Duration::from_millis(200) {
                    flush_buffer(&mut current, &mut buffer);
                    last_flush = Instant::now();
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if !buffer.is_empty() {
                    flush_buffer(&mut current, &mut buffer);
                    last_flush = Instant::now();
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                flush_buffer(&mut current, &mut buffer);
                break;
            }
        }
    }
}

fn open_day(dir: &Path, day: &str) -> Option<(String, File)> {
    let path = dir.join(format!("connections-{day}.log"));
    match OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(file) => Some((day.to_string(), file)),
        Err(err) => {
            eprintln!(
                "connection log write failed for {}: {}",
                path.display(),
                err
            );
            None
        }
    }
}

fn flush_buffer(current: &mut Option<(String, File)>, buffer: &mut Vec<u8>) {
    if buffer.is_empty() {
        return;
    }
    if let Some((_, file)) = current.as_mut() {
        if file.write_all(buffer).is_ok() {
            let _ = file.flush();
        }
    }
    buffer.clear();
}

fn purge_dir(dir: &Path, retention_days: u64) {
    let now = unix_secs();
    let cutoff = now.saturating_sub(retention_days.saturating_mul(86400));
    let Ok(entries) = fs::read_dir(dir) else {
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
