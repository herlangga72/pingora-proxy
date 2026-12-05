use base64::Engine;
use serde::Serialize;
use rustc_hash::FxHashMap;
use std::io::Write;
use std::net::IpAddr;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default, Serialize)]
struct InterfaceStatus {
    name: String,
    public_key: String,
    listen_port: u16,
    fwmark: String,
    peers: Vec<PeerStatus>,
}

#[derive(Default, Serialize)]
struct PeerStatus {
    public_key: String,
    /// Friendly name read from the peer's config file, never the raw key.
    name: String,
    /// First AllowedIP without its prefix, used as the management target.
    wg_ip: String,
    preshared: bool,
    endpoint: String,
    allowed_ips: Vec<String>,
    latest_handshake_unix: u64,
    rx_bytes: u64,
    tx_bytes: u64,
    persistent_keepalive: u16,
}

fn run(program: &str, args: &[String]) -> Result<(bool, String), String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(stderr.trim());
    }
    Ok((output.status.success(), text.trim().to_string()))
}

fn wg(args: &[String]) -> Result<String, String> {
    let (ok, text) = run("wg", args)?;
    if ok {
        Ok(text)
    } else {
        Err(if text.is_empty() {
            "wg command failed".to_string()
        } else {
            text
        })
    }
}

/// Build `public key -> friendly name` from the files that define peers.
///
/// `wg` itself only stores keys, but both the wgc client metadata files and
/// hand-written client configs carry a name in the filename. The filename is
/// the stable label the operator chose, so use it instead of the key.
fn peer_name_map(interface: &str) -> FxHashMap<String, String> {
    let mut names = FxHashMap::default();
    let wgc_dir = format!("/etc/wireguard/wgc-{interface}");
    if let Ok(entries) = std::fs::read_dir(&wgc_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !file_name.ends_with(".toml") || file_name.contains(".bak") {
                continue;
            }
            let Some(public_key) = read_config_key(&path) else {
                continue;
            };
            let stem = file_name.trim_end_matches(".toml");
            let name = stem
                .split_once('-')
                .map(|(_, rest)| rest)
                .unwrap_or(stem)
                .trim();
            if !name.is_empty() {
                names.insert(public_key, name.to_string());
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir("/etc/wireguard/clients") {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !file_name.contains(".conf") || file_name.ends_with(".disabled") {
                continue;
            }
            let Some(public_key) = read_config_key(&path) else {
                continue;
            };
            let name = file_name
                .split_once(".conf")
                .map(|(stem, _)| stem)
                .unwrap_or(file_name);
            if !name.is_empty() {
                names.insert(public_key, name.to_string());
            }
        }
    }
    names
}

fn read_config_key(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    for raw in text.lines() {
        let line = raw.trim();
        let Some((key, value)) = line
            .split_once('=')
            .or_else(|| line.split_once(':'))
        else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("PublicKey") {
            let value = value.trim().trim_matches('"').trim();
            if valid_key(value) {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn fallback_peer_name(allowed_ips: &[String]) -> String {
    allowed_ips
        .first()
        .and_then(|cidr| cidr.split('/').next())
        .map(|ip| format!("peer-{ip}"))
        .unwrap_or_else(|| "unnamed-peer".to_string())
}

pub fn status() -> Result<serde_json::Value, String> {
    let output = wg(&["show".to_string(), "all".to_string(), "dump".to_string()])?;
    let mut interfaces: Vec<InterfaceStatus> = Vec::new();
    for line in output.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() == 5 {
            interfaces.push(InterfaceStatus {
                name: parts[0].to_string(),
                public_key: parts[2].to_string(),
                listen_port: parts[3].parse().unwrap_or(0),
                fwmark: parts[4].to_string(),
                peers: Vec::new(),
            });
        } else if parts.len() == 9 {
            let Some(interface) = interfaces.last_mut() else {
                continue;
            };
            if interface.name != parts[0] {
                continue;
            }
            let allowed_ips: Vec<String> = parts[4]
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            interface.peers.push(PeerStatus {
                public_key: parts[1].to_string(),
                name: String::new(),
                wg_ip: allowed_ips
                    .first()
                    .and_then(|cidr| cidr.split('/').next())
                    .unwrap_or("")
                    .to_string(),
                preshared: parts[2] != "(none)",
                endpoint: if parts[3] == "(none)" {
                    String::new()
                } else {
                    parts[3].to_string()
                },
                allowed_ips,
                latest_handshake_unix: parts[5].parse().unwrap_or(0),
                rx_bytes: parts[6].parse().unwrap_or(0),
                tx_bytes: parts[7].parse().unwrap_or(0),
                persistent_keepalive: parts[8].parse().unwrap_or(0),
            });
        }
    }
    for interface in &mut interfaces {
        let names = peer_name_map(&interface.name);
        for peer in &mut interface.peers {
            peer.name = names
                .get(&peer.public_key)
                .cloned()
                .unwrap_or_else(|| fallback_peer_name(&peer.allowed_ips));
        }
    }
    Ok(serde_json::json!({ "interfaces": interfaces }))
}

#[derive(Clone, Serialize)]
pub struct PeerLink {
    pub interface: String,
    pub name: String,
    pub public_key: String,
    pub wg_ip: String,
    pub endpoint: String,
    pub latest_handshake_unix: u64,
}

/// Flatten all peers for node/management target pickers.
pub fn peer_links() -> Vec<PeerLink> {
    let Ok(value) = status() else {
        return Vec::new();
    };
    let mut links = Vec::new();
    let Some(interfaces) = value["interfaces"].as_array() else {
        return links;
    };
    for interface in interfaces {
        let iface = interface["name"].as_str().unwrap_or("").to_string();
        let Some(peers) = interface["peers"].as_array() else {
            continue;
        };
        for peer in peers {
            links.push(PeerLink {
                interface: iface.clone(),
                name: peer["name"].as_str().unwrap_or("").to_string(),
                public_key: peer["public_key"].as_str().unwrap_or("").to_string(),
                wg_ip: peer["wg_ip"].as_str().unwrap_or("").to_string(),
                endpoint: peer["endpoint"].as_str().unwrap_or("").to_string(),
                latest_handshake_unix: peer["latest_handshake_unix"].as_u64().unwrap_or(0),
            });
        }
    }
    links
}

pub fn add_peer(value: &serde_json::Value) -> Result<serde_json::Value, String> {
    let interface = value["interface"].as_str().unwrap_or("").trim();
    if !valid_interface(interface) {
        return Err("invalid WireGuard interface".to_string());
    }
    let allowed = parse_allowed_ips(value)?;
    if allowed.is_empty() {
        return Err("allowed_ips is required".to_string());
    }
    let generate = value["generate"].as_bool().unwrap_or(false);
    let (public_key, private_key) =
        if generate || value["public_key"].as_str().unwrap_or("").trim().is_empty() {
            let private = genkey()?;
            let public = pubkey(&private)?;
            (public, Some(private))
        } else {
            let key = value["public_key"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_string();
            if !valid_key(&key) {
                return Err("invalid WireGuard public key".to_string());
            }
            (key, None)
        };

    let mut args = vec![
        "set".to_string(),
        interface.to_string(),
        "peer".to_string(),
        public_key.clone(),
        "allowed-ips".to_string(),
        allowed.join(","),
    ];
    if let Some(endpoint) = value["endpoint"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if endpoint.chars().any(char::is_whitespace) {
            return Err("invalid endpoint".to_string());
        }
        args.push("endpoint".to_string());
        args.push(endpoint.to_string());
    }
    if let Some(keepalive) = value["persistent_keepalive"].as_u64() {
        if keepalive > 65535 {
            return Err("persistent_keepalive is too large".to_string());
        }
        if keepalive > 0 {
            args.push("persistent-keepalive".to_string());
            args.push(keepalive.to_string());
        }
    }

    let generate_psk = value["generate_psk"].as_bool().unwrap_or(false);
    let supplied_psk = value["preshared_key"].as_str().unwrap_or("").trim();
    let preshared_key = if generate_psk {
        Some(genpsk()?)
    } else if !supplied_psk.is_empty() {
        if !valid_key(supplied_psk) {
            return Err("invalid preshared key".to_string());
        }
        Some(supplied_psk.to_string())
    } else {
        None
    };
    let mut psk_path = None;
    if let Some(ref psk) = preshared_key {
        let path = std::env::temp_dir().join(format!(
            "pingora-wg-psk-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .map_err(|e| format!("cannot create psk file: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        file.write_all(psk.as_bytes())
            .and_then(|_| file.write_all(b"\n"))
            .map_err(|e| format!("cannot write psk file: {e}"))?;
        args.push("preshared-key".to_string());
        args.push(path.to_string_lossy().to_string());
        psk_path = Some(path);
    }

    let result = wg(&args);
    if let Some(path) = psk_path {
        let _ = std::fs::remove_file(path);
    }
    result?;
    let persisted = save_interface(interface);

    Ok(serde_json::json!({
        "ok": true,
        "interface": interface,
        "public_key": public_key,
        "private_key": private_key,
        "preshared_key": preshared_key,
        "persisted": persisted,
        "warning": if persisted { "" } else { "runtime updated only; could not save wg-quick config" }
    }))
}

pub fn remove_peer(value: &serde_json::Value) -> Result<serde_json::Value, String> {
    let interface = value["interface"].as_str().unwrap_or("").trim();
    let public_key = value["public_key"].as_str().unwrap_or("").trim();
    if !valid_interface(interface) {
        return Err("invalid WireGuard interface".to_string());
    }
    if !valid_key(public_key) {
        return Err("invalid WireGuard public key".to_string());
    }
    wg(&[
        "set".to_string(),
        interface.to_string(),
        "peer".to_string(),
        public_key.to_string(),
        "remove".to_string(),
    ])?;
    let persisted = save_interface(interface);
    Ok(serde_json::json!({ "ok": true, "persisted": persisted }))
}

fn parse_allowed_ips(value: &serde_json::Value) -> Result<Vec<String>, String> {
    let items: Vec<String> = if let Some(text) = value["allowed_ips"].as_str() {
        text.split(|c: char| c == ',' || c.is_whitespace())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    } else if let Some(array) = value["allowed_ips"].as_array() {
        array
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    for item in &items {
        if !valid_cidr(item) {
            return Err(format!("invalid allowed IP: {item}"));
        }
    }
    Ok(items)
}

fn valid_cidr(value: &str) -> bool {
    let Some((ip, prefix)) = value.split_once('/') else {
        return false;
    };
    let Ok(ip) = ip.parse::<IpAddr>() else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    match ip {
        IpAddr::V4(_) => prefix <= 32,
        IpAddr::V6(_) => prefix <= 128,
    }
}

fn valid_interface(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 15
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

fn valid_key(value: &str) -> bool {
    if value.len() != 44 || !value.ends_with('=') {
        return false;
    }
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .map(|bytes| bytes.len() == 32)
        .unwrap_or(false)
}

fn genkey() -> Result<String, String> {
    let (ok, text) = run("wg", &["genkey".to_string()])?;
    if ok && valid_key(&text) {
        Ok(text)
    } else {
        Err("wg genkey failed".to_string())
    }
}

fn genpsk() -> Result<String, String> {
    let (ok, text) = run("wg", &["genpsk".to_string()])?;
    if ok && valid_key(&text) {
        Ok(text)
    } else {
        Err("wg genpsk failed".to_string())
    }
}

fn pubkey(private: &str) -> Result<String, String> {
    let mut child = Command::new("wg")
        .arg("pubkey")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run wg pubkey: {e}"))?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin
            .write_all(private.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .map_err(|e| format!("cannot write private key: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("wg pubkey failed: {e}"))?;
    let public = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if output.status.success() && valid_key(&public) {
        Ok(public)
    } else {
        Err("wg pubkey failed".to_string())
    }
}

fn save_interface(interface: &str) -> bool {
    let config = format!("/etc/wireguard/{interface}.conf");
    if !std::path::Path::new(&config).is_file() {
        return false;
    }
    run("wg-quick", &["save".to_string(), interface.to_string()])
        .map(|(ok, _)| ok)
        .unwrap_or(false)
}
