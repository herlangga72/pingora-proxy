//! SSH transport for managing enrolled nodes without the Pingora agent.

use std::path::PathBuf;
use std::process::Command;

#[derive(Clone, Debug)]
pub struct Target {
    pub user: String,
    pub host: String,
    pub port: u16,
}

pub fn key_path() -> PathBuf {
    std::env::var("SSH_KEY_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/pingora-proxy/ssh/id_ed25519"))
}

pub fn valid_user(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

pub fn valid_host(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
}

impl Target {
    pub fn new(user: &str, host: &str, port: u16) -> Result<Self, String> {
        if !valid_user(user) {
            return Err("invalid SSH user".to_string());
        }
        if !valid_host(host) {
            return Err("invalid SSH host".to_string());
        }
        if port == 0 {
            return Err("invalid SSH port".to_string());
        }
        Ok(Self {
            user: user.to_string(),
            host: host.to_string(),
            port,
        })
    }

    pub fn ssh_args(&self) -> Vec<String> {
        vec![
            "-i".to_string(),
            key_path().to_string_lossy().to_string(),
            "-p".to_string(),
            self.port.to_string(),
            "-o".to_string(),
            "BatchMode=yes".to_string(),
            "-o".to_string(),
            "StrictHostKeyChecking=accept-new".to_string(),
            "-o".to_string(),
            "ConnectTimeout=8".to_string(),
            "-o".to_string(),
            "ServerAliveInterval=15".to_string(),
            "-o".to_string(),
            "ServerAliveCountMax=3".to_string(),
            "-o".to_string(),
            "LogLevel=ERROR".to_string(),
            format!("{}@{}", self.user, self.host),
        ]
    }

    pub fn run(&self, command: &[&str]) -> Result<String, String> {
        if let Some(home) = std::env::var_os("HOME") {
            let dir = PathBuf::from(home).join(".ssh");
            if !dir.is_dir() {
                let _ = std::fs::create_dir_all(&dir);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
                }
            }
        }
        let remote = command
            .iter()
            .map(|arg| shell_quote(arg))
            .collect::<Vec<_>>()
            .join(" ");
        let mut args = self.ssh_args();
        args.push(remote);
        let output = Command::new("ssh")
            .args(&args)
            .output()
            .map_err(|e| format!("cannot run ssh: {e}"))?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(stderr.trim());
        }
        if output.status.success() {
            Ok(text)
        } else if text.trim().is_empty() {
            Err("ssh command failed".to_string())
        } else {
            Err(text.trim().to_string())
        }
    }
}

pub fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '=' | '@'))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Generate the control-plane SSH key once. Returns the public key line that
/// the enrollment script installs on the node.
pub fn ensure_keypair() -> Result<String, String> {
    let key = key_path();
    let public = PathBuf::from(format!("{}.pub", key.display()));
    if !key.exists() {
        if let Some(parent) = key.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let status = Command::new("ssh-keygen")
            .args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "pingora-control",
                "-f",
                &key.to_string_lossy(),
            ])
            .status()
            .map_err(|e| format!("cannot run ssh-keygen: {e}"))?;
        if !status.success() {
            return Err("ssh-keygen failed".to_string());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600));
            let _ = std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o644));
        }
    }
    std::fs::read_to_string(&public)
        .map(|value| value.trim().to_string())
        .map_err(|e| format!("cannot read {}: {e}", public.display()))
}
