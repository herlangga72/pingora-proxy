//! Signed GitHub release webhook for automatic server updates.
//!
//! Served by pingora-proxy itself on the admin host at `/webhook/github`
//! before the OAuth gate. A valid request is a `release` event with a
//! published `v*` tag and a matching `X-Hub-Signature-256` HMAC. The updater
//! script is then started in the background with `TAG` set to the release.

use hmac::{Hmac, Mac};
use pingora::prelude::*;
use pingora::proxy::Session;
use sha2::Sha256;
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::process::Command;

type HmacSha256 = Hmac<Sha256>;

pub const WEBHOOK_PATH: &str = "/webhook/github";
const DEFAULT_ENV_FILE: &str = "/etc/pingora-proxy/webhook.env";
const DEFAULT_UPDATE_SCRIPT: &str = "/usr/local/sbin/pingora-update";
const DEFAULT_LOCK_FILE: &str = "/run/pingora-update.lock";

#[derive(Clone, Debug)]
struct Config {
    secret: String,
    update_script: String,
    lock_file: String,
}

fn parse_env_file(content: &str) -> Vec<(String, String)> {
    content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            let value = value.trim().trim_matches('"').trim_matches('\'');
            if key.is_empty() {
                None
            } else {
                Some((key.to_string(), value.to_string()))
            }
        })
        .collect()
}

fn config_lookup(key: &str) -> Option<String> {
    if let Ok(value) = std::env::var(key) {
        if !value.is_empty() {
            return Some(value);
        }
    }
    let content = std::fs::read_to_string(DEFAULT_ENV_FILE).ok()?;
    parse_env_file(&content)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

fn load_config() -> Config {
    Config {
        secret: config_lookup("GITHUB_WEBHOOK_SECRET").unwrap_or_default(),
        update_script: config_lookup("UPDATE_SCRIPT")
            .unwrap_or_else(|| DEFAULT_UPDATE_SCRIPT.to_string()),
        lock_file: config_lookup("UPDATE_LOCK")
            .unwrap_or_else(|| DEFAULT_LOCK_FILE.to_string()),
    }
}

pub fn valid_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let (core, suffix) = match rest.find(['-', '+']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    if let Some(suffix) = suffix {
        if suffix.is_empty()
            || !suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        {
            return false;
        }
    }
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

pub fn verify_signature(secret: &str, body: &[u8], header: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Some(sig_hex) = header.strip_prefix("sha256=") else {
        return false;
    };
    let Ok(sig) = hex::decode(sig_hex) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}

fn parse_release(body: &[u8]) -> Option<String> {
    let payload: serde_json::Value = serde_json::from_slice(body).ok()?;
    if payload.get("action").and_then(|v| v.as_str()) != Some("published") {
        return None;
    }
    let tag = payload
        .get("release")
        .and_then(|r| r.get("tag_name"))
        .and_then(|v| v.as_str())?;
    if valid_tag(tag) {
        Some(tag.to_string())
    } else {
        None
    }
}

fn try_lock(path: &str) -> std::io::Result<Option<File>> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(Some(file))
    } else {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(err)
        }
    }
}

fn spawn_update(tag: Option<String>, script: String, lock: File) {
    std::thread::spawn(move || {
        let label = tag.as_deref().unwrap_or("latest");
        log::info!("release webhook: starting update for {label}");
        let mut cmd = Command::new(&script);
        if let Some(tag) = &tag {
            cmd.env("TAG", tag);
        }
        match cmd.status() {
            Ok(status) => log::info!("release webhook: update {label} exited with {status}"),
            Err(err) => log::error!("release webhook: cannot run {script}: {err}"),
        }
        drop(lock);
    });
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    Running,
    Lock(String),
}

/// Start the updater in the background. `tag` of `None` installs the latest
/// release. Returns an error when another update already holds the lock.
pub fn start_update(tag: Option<&str>) -> Result<(), StartError> {
    let config = load_config();
    let lock = match try_lock(&config.lock_file) {
        Ok(Some(lock)) => lock,
        Ok(None) => return Err(StartError::Running),
        Err(err) => return Err(StartError::Lock(err.to_string())),
    };
    spawn_update(
        tag.map(str::to_string),
        config.update_script.clone(),
        lock,
    );
    Ok(())
}

async fn json_response(
    session: &mut Session,
    status: u16,
    payload: serde_json::Value,
) -> Result<bool> {
    let body = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    crate::features::admin::api::send_response(
        session,
        status,
        "application/json",
        body,
        &[("Cache-Control", "no-store")],
    )
    .await
}

pub async fn handle(session: &mut Session) -> Result<bool> {
    let method = session.req_header().method.as_str().to_string();
    if method != "POST" {
        return crate::features::admin::api::send_response(
            session,
            405,
            "application/json",
            r#"{"error":"method not allowed"}"#,
            &[("Allow", "POST")],
        )
        .await;
    }

    let Some(body) = crate::features::admin::api::read_admin_body(session).await? else {
        return json_response(session, 413, serde_json::json!({"error": "body too large"})).await;
    };

    let config = load_config();
    if config.secret.is_empty() {
        log::warn!("release webhook: GITHUB_WEBHOOK_SECRET is not configured");
        return json_response(
            session,
            503,
            serde_json::json!({"error": "webhook not configured"}),
        )
        .await;
    }

    let signature = session
        .req_header()
        .headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !verify_signature(&config.secret, &body, &signature) {
        log::warn!("release webhook: rejected bad signature");
        return json_response(session, 401, serde_json::json!({"error": "bad signature"})).await;
    }

    let event = session
        .req_header()
        .headers
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if event != "release" {
        return json_response(
            session,
            202,
            serde_json::json!({"ok": true, "ignored": "not a release event"}),
        )
        .await;
    }

    let Some(tag) = parse_release(&body) else {
        return json_response(
            session,
            202,
            serde_json::json!({"ok": true, "ignored": "not a published v* release"}),
        )
        .await;
    };

    let lock = match try_lock(&config.lock_file) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            log::warn!("release webhook: update already running, ignoring {tag}");
            return json_response(
                session,
                409,
                serde_json::json!({"error": "update already running"}),
            )
            .await;
        }
        Err(err) => {
            log::error!("release webhook: cannot open lock {}: {err}", config.lock_file);
            return json_response(
                session,
                500,
                serde_json::json!({"error": "cannot lock update"}),
            )
            .await;
        }
    };

    // The spawned thread holds the lock File until the updater exits.
    log::info!("release webhook: accepted {tag}");
    spawn_update(Some(tag.clone()), config.update_script.clone(), lock);
    json_response(session, 202, serde_json::json!({"ok": true, "tag": tag})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(secret: &str, body: &[u8]) -> String {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    }

    #[test]
    fn signatures_are_verified() {
        let body = br#"{"action":"published","release":{"tag_name":"v1.2.3"}}"#;
        let header = sign("secret", body);
        assert!(verify_signature("secret", body, &header));
        assert!(!verify_signature("other", body, &header));
        assert!(!verify_signature("secret", body, "sha256=00"));
        assert!(!verify_signature("", body, &header));
        assert!(!verify_signature("secret", body, "md5=abc"));
    }

    #[test]
    fn tags_must_be_versioned() {
        assert!(valid_tag("v0.1.0"));
        assert!(valid_tag("v1.2.3-rc.1"));
        assert!(valid_tag("v1.2.3+build.4"));
        assert!(!valid_tag("1.2.3"));
        assert!(!valid_tag("v1.2"));
        assert!(!valid_tag("v1.2.x"));
        assert!(!valid_tag("v1.2.3-"));
        assert!(!valid_tag("v1.2.3/../../x"));
        assert!(!valid_tag(""));
    }

    #[test]
    fn release_payloads_are_filtered() {
        let published =
            br#"{"action":"published","release":{"tag_name":"v2.0.0"}}"#;
        assert_eq!(parse_release(published).as_deref(), Some("v2.0.0"));
        let edited = br#"{"action":"edited","release":{"tag_name":"v2.0.0"}}"#;
        assert_eq!(parse_release(edited), None);
        let bad_tag = br#"{"action":"published","release":{"tag_name":"main"}}"#;
        assert_eq!(parse_release(bad_tag), None);
        assert_eq!(parse_release(b"not json"), None);
    }

    #[test]
    fn env_file_lines_are_parsed() {
        let parsed = parse_env_file("# comment\nGITHUB_WEBHOOK_SECRET=\"abc\"\n\nUPDATE_SCRIPT=/x/y\n");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].1, "abc");
        assert_eq!(parsed[1], ("UPDATE_SCRIPT".to_string(), "/x/y".to_string()));
    }
}
