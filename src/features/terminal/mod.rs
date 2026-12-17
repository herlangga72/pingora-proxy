use base64::Engine;
use nix::pty::{openpty, Winsize};
use rand::RngCore;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_SESSIONS: usize = 4;
const SESSION_IDLE_SECS: u64 = 3600;

struct OutputBuffer {
    data: VecDeque<u8>,
    total: u64,
}

impl OutputBuffer {
    fn new() -> Self {
        Self {
            data: VecDeque::new(),
            total: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len() as u64);
        self.data.extend(bytes);
        while self.data.len() > MAX_OUTPUT_BYTES {
            self.data.pop_front();
        }
    }

    fn read_from(&self, cursor: u64) -> (u64, Vec<u8>) {
        let start = self.total.saturating_sub(self.data.len() as u64);
        let from = cursor.clamp(start, self.total);
        let offset = (from - start) as usize;
        (self.total, self.data.iter().skip(offset).copied().collect())
    }
}

struct Session {
    master: Arc<Mutex<std::fs::File>>,
    child: Arc<Mutex<Child>>,
    output: Arc<Mutex<OutputBuffer>>,
    alive: Arc<AtomicBool>,
    notify: Arc<Notify>,
    last_active: AtomicU64,
}

pub struct TerminalManager {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

impl TerminalManager {
    fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn global() -> &'static TerminalManager {
        static MANAGER: OnceLock<TerminalManager> = OnceLock::new();
        MANAGER.get_or_init(TerminalManager::new)
    }

    pub fn create(&self, cols: u16, rows: u16) -> Result<String, String> {
        self.create_with(cols, rows, "/bin/bash".to_string(), vec!["-l".to_string()])
    }

    pub fn create_ssh(
        &self,
        target: &crate::features::nodes::ssh::Target,
        cols: u16,
        rows: u16,
    ) -> Result<String, String> {
        let mut args = vec!["-tt".to_string()];
        args.extend(target.ssh_args());
        self.create_with(cols, rows, "ssh".to_string(), args)
    }

    fn create_with(
        &self,
        cols: u16,
        rows: u16,
        program: String,
        args: Vec<String>,
    ) -> Result<String, String> {
        if disabled() {
            return Err("terminal is disabled".to_string());
        }
        let mut sessions = self.sessions.lock().map_err(|_| "terminal lock poisoned")?;
        reap(&mut sessions);
        if sessions.len() >= MAX_SESSIONS {
            return Err(format!("too many terminal sessions (max {MAX_SESSIONS})"));
        }

        let cols = cols.clamp(40, 300);
        let rows = rows.clamp(10, 100);
        let winsize = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pair = openpty(Some(&winsize), None).map_err(|e| format!("openpty: {e}"))?;
        let master = std::fs::File::from(pair.master);
        let slave: OwnedFd = pair.slave;
        let mut reader = master
            .try_clone()
            .map_err(|e| format!("pty reader clone: {e}"))?;
        let output = Arc::new(Mutex::new(OutputBuffer::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let notify = Arc::new(Notify::new());
        let read_output = Arc::clone(&output);
        let read_alive = Arc::clone(&alive);
        let read_notify = Arc::clone(&notify);
        let (spawn_tx, spawn_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut command = Command::new(&program);
            for arg in &args {
                command.arg(arg);
            }
            command
                .env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor")
                .stdin(match slave.try_clone() {
                    Ok(fd) => Stdio::from(fd),
                    Err(error) => {
                        let _ = spawn_tx.send(Err(format!("pty clone: {error}")));
                        return;
                    }
                })
                .stdout(match slave.try_clone() {
                    Ok(fd) => Stdio::from(fd),
                    Err(error) => {
                        let _ = spawn_tx.send(Err(format!("pty clone: {error}")));
                        return;
                    }
                })
                .stderr(Stdio::from(slave));
            unsafe {
                use std::os::unix::process::CommandExt;
                command.pre_exec(|| {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    // The reader thread is intentionally long-lived. If the
                    // proxy process exits, the kernel kills the shell with it
                    // instead of leaving it in the systemd cgroup.
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            match command.spawn() {
                Ok(child) => {
                    let _ = spawn_tx.send(Ok(child));
                }
                Err(error) => {
                    let _ = spawn_tx.send(Err(format!("spawn shell: {error}")));
                    read_alive.store(false, Ordering::SeqCst);
                    return;
                }
            }
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = read_output.lock() {
                            guard.push(&buf[..n]);
                        }
                        read_notify.notify_one();
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            read_alive.store(false, Ordering::SeqCst);
            read_notify.notify_one();
        });
        let child = spawn_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| "timed out spawning shell".to_string())??;

        let id = new_id();
        let session = Arc::new(Session {
            master: Arc::new(Mutex::new(master)),
            child: Arc::new(Mutex::new(child)),
            output,
            alive,
            notify,
            last_active: AtomicU64::new(now_unix()),
        });
        sessions.insert(id.clone(), session);
        Ok(id)
    }

    pub fn input(&self, id: &str, data: &[u8]) -> Result<(), String> {
        let session = self.session(id)?;
        session.last_active.store(now_unix(), Ordering::Relaxed);
        if !session.alive.load(Ordering::SeqCst) {
            return Err("terminal session has exited".to_string());
        }
        let mut master = session
            .master
            .lock()
            .map_err(|_| "terminal write lock poisoned")?;
        master
            .write_all(data)
            .and_then(|_| master.flush())
            .map_err(|e| format!("terminal write: {e}"))
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        let session = self.session(id)?;
        session.last_active.store(now_unix(), Ordering::Relaxed);
        let winsize = Winsize {
            ws_row: rows.clamp(10, 100),
            ws_col: cols.clamp(40, 300),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let master = session
            .master
            .lock()
            .map_err(|_| "terminal lock poisoned")?;
        let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &winsize) };
        if rc != 0 {
            return Err(format!(
                "terminal resize: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    pub fn output(&self, id: &str, cursor: u64) -> Result<(u64, Vec<u8>, bool), String> {
        let session = self.session(id)?;
        self.read_output(&session, cursor)
    }

    /// Wait up to `wait` for new output past `cursor`. Used by the HTTP
    /// long-poll endpoint so the browser gets bytes as soon as the PTY reader
    /// sees them instead of sleeping between fixed-interval polls.
    pub async fn wait_output(
        &self,
        id: &str,
        cursor: u64,
        wait: Duration,
    ) -> Result<(u64, Vec<u8>, bool), String> {
        let session = self.session(id)?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let (total, data, alive) = self.read_output(&session, cursor)?;
            if !data.is_empty() || !alive || wait.is_zero() {
                return Ok((total, data, alive));
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok((total, data, alive));
            }
            // `notify_one` stores a permit when no waiter is registered, so a
            // push between the read above and this await is not lost.
            if tokio::time::timeout(remaining, session.notify.notified())
                .await
                .is_err()
            {
                return self.read_output(&session, cursor);
            }
        }
    }

    fn read_output(
        &self,
        session: &Arc<Session>,
        cursor: u64,
    ) -> Result<(u64, Vec<u8>, bool), String> {
        session.last_active.store(now_unix(), Ordering::Relaxed);
        let (total, data) = session
            .output
            .lock()
            .map_err(|_| "terminal output lock poisoned")?
            .read_from(cursor);
        let alive = if session.alive.load(Ordering::SeqCst) {
            session
                .child
                .lock()
                .ok()
                .and_then(|mut child| child.try_wait().ok().flatten())
                .is_none()
        } else {
            false
        };
        Ok((total, data, alive))
    }

    pub fn close(&self, id: &str) -> Result<(), String> {
        let session = {
            let mut sessions = self.sessions.lock().map_err(|_| "terminal lock poisoned")?;
            sessions.remove(id)
        };
        if let Some(session) = session {
            if let Ok(mut child) = session.child.lock() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        Ok(())
    }

    fn session(&self, id: &str) -> Result<Arc<Session>, String> {
        let sessions = self.sessions.lock().map_err(|_| "terminal lock poisoned")?;
        sessions
            .get(id)
            .cloned()
            .ok_or_else(|| "terminal session not found".to_string())
    }
}

fn disabled() -> bool {
    std::env::var("DISABLE_TERMINAL")
        .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn reap(sessions: &mut HashMap<String, Arc<Session>>) {
    let now = now_unix();
    let stale: Vec<String> = sessions
        .iter()
        .filter(|(_, session)| {
            now.saturating_sub(session.last_active.load(Ordering::Relaxed)) > SESSION_IDLE_SECS
                || !session.alive.load(Ordering::SeqCst)
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in stale {
        if let Some(session) = sessions.remove(&id) {
            if let Ok(mut child) = session.child.lock() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn new_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn encode_output(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn decode_input(data: &str) -> Result<Vec<u8>, String> {
    if data.len() > 128 * 1024 {
        return Err("terminal input is too large".to_string());
    }
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| format!("invalid base64 input: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_buffer_returns_only_new_bytes() {
        let mut buffer = OutputBuffer::new();
        buffer.push(b"hello");
        assert_eq!(buffer.read_from(0).1, b"hello");
        buffer.push(b" world");
        assert_eq!(buffer.read_from(5).1, b" world");
        assert_eq!(buffer.read_from(0).0, 11);
    }

    #[test]
    fn input_guard_blocks_huge_payloads() {
        assert!(decode_input(&"A".repeat(140 * 1024)).is_err());
        assert!(decode_input("aGVsbG8=").is_ok());
    }

    #[test]
    fn shell_session_round_trip() {
        let manager = TerminalManager::new();
        let id = manager.create(80, 24).unwrap();
        manager.input(&id, b"printf 'terminal-ok\\n'\r").unwrap();
        let mut seen = false;
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let (_, data, _) = manager.output(&id, 0).unwrap();
            if String::from_utf8_lossy(&data).contains("terminal-ok") {
                seen = true;
                break;
            }
        }
        manager.close(&id).unwrap();
        assert!(seen);
    }

    #[test]
    fn long_poll_wakes_when_output_arrives() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let manager = Arc::new(TerminalManager::new());
            let id = manager.create(80, 24).unwrap();
            // Drain the shell prompt so the wait below blocks on new output.
            std::thread::sleep(Duration::from_millis(200));
            let (drained, _, _) = manager.output(&id, 0).unwrap();
            let started = std::time::Instant::now();
            let writer_manager = Arc::clone(&manager);
            let writer_id = id.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                writer_manager
                    .input(&writer_id, b"printf 'wake-ok\\n'\r")
                    .unwrap();
            });
            let (_, data, alive) = manager
                .wait_output(&id, drained, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(alive);
            assert!(String::from_utf8_lossy(&data).contains("wake-ok"));
            assert!(started.elapsed() < Duration::from_secs(1));
            manager.close(&id).unwrap();
        });
    }
}
