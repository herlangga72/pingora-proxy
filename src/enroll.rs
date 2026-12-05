//! One-time node enrollment scripts.
//!
//! The private key is only placed in the short-lived script, never in the
//! admin API response body after creation. A token can be downloaded once.

use rand::RngCore;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const TTL_SECS: u64 = 3600;

struct Enroll {
    script: String,
    used: bool,
    expires_unix: u64,
}

fn registry() -> &'static Mutex<HashMap<String, Enroll>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Enroll>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn create(script: String) -> (String, u64) {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let token = hex::encode(bytes);
    let expires_unix = now_unix() + TTL_SECS;
    if let Ok(mut map) = registry().lock() {
        let now = now_unix();
        map.retain(|_, entry| !entry.used && entry.expires_unix > now);
        map.insert(
            token.clone(),
            Enroll {
                script,
                used: false,
                expires_unix,
            },
        );
    }
    (token, expires_unix)
}

/// Consume a token. The caller is responsible for serving the script after
/// this returns; a second request gets `None`.
pub fn take(token: &str) -> Option<String> {
    let mut map = registry().lock().ok()?;
    let now = now_unix();
    let entry = map.get_mut(token)?;
    if entry.used || entry.expires_unix <= now {
        map.remove(token);
        return None;
    }
    entry.used = true;
    let script = entry.script.clone();
    map.remove(token);
    Some(script)
}

pub fn url(admin_host: &str, token: &str) -> String {
    format!("https://{admin_host}/node-enroll/{token}.sh")
}

pub fn one_liner(admin_host: &str, token: &str) -> String {
    format!("curl -fsSL {} | sudo bash", url(admin_host, token))
}

pub fn script(client_config: &str) -> String {
    format!(
        r#"#!/usr/bin/env bash
set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
    echo "Run as root (use sudo)." >&2
    exit 1
fi

if ! command -v wg >/dev/null 2>&1; then
    if command -v apt-get >/dev/null 2>&1; then
        apt-get update -y
        DEBIAN_FRONTEND=noninteractive apt-get install -y wireguard-tools
    elif command -v dnf >/dev/null 2>&1; then
        dnf install -y wireguard-tools
    else
        echo "Install wireguard-tools manually, then rerun." >&2
        exit 1
    fi
fi

install -d -m 700 /etc/wireguard
WG_INTERFACE="${{WG_INTERFACE:-wg0}}"
WG_CONFIG="${{WG_CONFIG:-/etc/wireguard/${{WG_INTERFACE}}.conf}}"
cat >"$WG_CONFIG" <<'PINGORA_WG'
{client_config}PINGORA_WG
chmod 600 "$WG_CONFIG"

if [ "${{WG_NO_SYSTEMD:-0}}" = "1" ]; then
    wg-quick up "$WG_CONFIG"
else
    systemctl enable --now "wg-quick@$WG_INTERFACE"
fi
wg show "$WG_INTERFACE"
echo "WireGuard enrollment complete."
"#,
        client_config = client_config
    )
}
