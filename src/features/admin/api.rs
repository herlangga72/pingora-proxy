use crate::core::config::{CertEntry, OAuthConfig, RouteEntry, UpstreamConfig, UpstreamStatus};
use crate::features::nodes::registry::{NodeMeta, NodeRegistry, NodeView};
use crate::features::nodes::{enroll, manage as node_manage, ssh};
use crate::features::proxy::cache;
use crate::features::proxy::compress;
use crate::features::proxy::obs::search_connections;
use crate::features::proxy::s3::{self, S3Cache, S3CacheConfig};
use crate::features::{certs, docker, terminal, wireguard};
use arc_swap::{ArcSwap, ArcSwapOption};
use bytes::Bytes;
use pingora::http::ResponseHeader;
use pingora::prelude::*;
use pingora::proxy::Session;
use rust_embed::RustEmbed;
use rustc_hash::{FxHashMap, FxHashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(RustEmbed)]
#[folder = "frontend/build/"]
struct Assets;

pub async fn send_response(
    session: &mut Session,
    status: u16,
    content_type: &str,
    body: impl Into<Bytes>,
    extra_headers: &[(&'static str, &str)],
) -> Result<bool> {
    let body_bytes: Bytes = body.into();
    let mut resp = ResponseHeader::build(status, None)?;
    resp.insert_header("Content-Type", content_type.to_string())?;
    resp.insert_header("Content-Length", body_bytes.len().to_string())?;
    for (k, v) in extra_headers {
        resp.insert_header(*k, v.to_string())?;
    }
    session.write_response_header(Box::new(resp), false).await?;
    session.write_response_body(Some(body_bytes), true).await?;
    Ok(true)
}

fn embedded_cache_control(path: &str) -> &'static str {
    if path.starts_with("_app/immutable/") || path.contains("/immutable/") {
        "public, max-age=31536000, immutable"
    } else if path.ends_with(".html") {
        "no-cache"
    } else {
        "public, max-age=86400"
    }
}

async fn send_embedded_asset(
    session: &mut Session,
    path: &str,
    data: Bytes,
    etag: &str,
) -> Result<bool> {
    let cache_control = embedded_cache_control(path);
    if let Some(if_none_match) = session
        .req_header()
        .headers
        .get("if-none-match")
        .and_then(|v| v.to_str().ok())
    {
        if cache::etag_matches(if_none_match, etag) {
            let mut resp = ResponseHeader::build(304, None)?;
            resp.insert_header("ETag", etag)?;
            resp.insert_header("Cache-Control", cache_control)?;
            session.write_response_header(Box::new(resp), true).await?;
            return Ok(true);
        }
    }

    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let accept = session
        .req_header()
        .headers
        .get("accept-encoding")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // Compressing multi-megabyte encoder windows for a few large, immutable
    // chunks costs more RAM than it saves. The browser caches these anyway.
    const MAX_EMBEDDED_COMPRESS: usize = 256 * 1024;
    let compressible = (512..=MAX_EMBEDDED_COMPRESS).contains(&data.len())
        && compress::is_compressible(mime.as_ref());
    let encoding = if compressible {
        // Skip brotli here: its multi-megabyte window is a poor RAM trade for
        // small admin assets. Every browser that requests these accepts gzip.
        compress::negotiate_strs(accept, &["zstd", "gzip"], false)
    } else {
        None
    };
    let (body, encoding) = match encoding {
        Some(encoding) => match compress::Encoder::new(encoding) {
            Ok(mut encoder) => match encoder.encode(&data, true) {
                Ok(output) => (Bytes::from(output), Some(encoding)),
                Err(_) => (data, None),
            },
            Err(_) => (data, None),
        },
        None => (data, None),
    };

    let mut resp = ResponseHeader::build(200, None)?;
    resp.insert_header("Content-Type", mime.as_ref())?;
    resp.insert_header("ETag", etag)?;
    resp.insert_header("Cache-Control", cache_control)?;
    resp.insert_header("X-Content-Type-Options", "nosniff")?;
    if compressible {
        resp.insert_header("Vary", "Accept-Encoding")?;
    }
    if let Some(encoding) = encoding {
        resp.insert_header("Content-Encoding", encoding.as_str())?;
    }
    resp.insert_header("Content-Length", body.len().to_string())?;
    let head = session.req_header().method.as_str() == "HEAD";
    session
        .write_response_header(Box::new(resp), head || body.is_empty())
        .await?;
    if !head && !body.is_empty() {
        session.write_response_body(Some(body), true).await?;
    }
    Ok(true)
}

const MAX_ADMIN_BODY: usize = 1024 * 1024;

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        if key == name {
            Some(urlencoding::decode(value).ok()?.into_owned())
        } else {
            None
        }
    })
}

fn load_certs(db: Option<&crate::core::store::Db>) -> Vec<CertEntry> {
    if let Some(db) = db {
        if !db.certs_initialized().unwrap_or(false) {
            let legacy: Vec<CertEntry> = std::fs::read_to_string("/etc/pingora-proxy/certs.json")
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            if let Err(error) = db.save_certs(&legacy) {
                log::error!("cannot migrate certs to sqlite: {error}");
            } else {
                let _ = db.mark_certs_initialized();
            }
            return legacy;
        }
        return db.load_certs().unwrap_or_default();
    }
    std::fs::read_to_string("/etc/pingora-proxy/certs.json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn enrich_nodes_with_wireguard(nodes: &mut [NodeView]) {
    let links = wireguard::peer_links();
    for node in nodes {
        if let Some(link) = links.iter().find(|link| link.wg_ip == node.wg_ip) {
            node.wg_interface = link.interface.clone();
            node.wg_name = link.name.clone();
            node.wg_connected = link.latest_handshake_unix > 0;
            node.wg_handshake_unix = link.latest_handshake_unix;
            node.wg_endpoint = link.endpoint.clone();
        }
    }
}

fn install_command(admin_host: &str, token: &str, node: &NodeView) -> String {
    if node.host.is_empty() {
        format!(
            "NODE_CONFIG_URL=https://{}/node-api/config NODE_CONFIG_TOKEN={} NODE_LISTEN={}:{} bash install-node.sh",
            admin_host, token, node.wg_ip, node.port
        )
    } else {
        format!(
            "NODE_CONFIG_URL=https://{}/node-api/config NODE_CONFIG_TOKEN={} NODE_HOST={} NODE_LISTEN={}:{} bash install-node.sh",
            admin_host, token, node.host, node.wg_ip, node.port
        )
    }
}

pub(crate) async fn read_admin_body(session: &mut Session) -> Result<Option<Vec<u8>>> {
    let mut body = Vec::new();
    while let Some(chunk) = session.read_request_body().await? {
        if body.len().saturating_add(chunk.len()) > MAX_ADMIN_BODY {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

fn get_session_email(
    oauth: &OAuthConfig,
    users: &Arc<ArcSwap<FxHashSet<String>>>,
    session: &Session,
) -> Option<String> {
    let cookie_hdr = session
        .req_header()
        .headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())?;
    let allowed = users.load();
    for part in cookie_hdr.split(';') {
        if let Some(val) = part.trim().strip_prefix("pingora_session=") {
            return oauth.verify_session(val, &allowed);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_admin(
    session: &mut Session,
    routes: &Arc<ArcSwap<FxHashMap<String, UpstreamConfig>>>,
    users: &Arc<ArcSwap<FxHashSet<String>>>,
    statuses: &Arc<std::sync::Mutex<FxHashMap<String, UpstreamStatus>>>,
    active_conns: &Arc<AtomicU64>,
    total_reqs: &Arc<AtomicU64>,
    uptime_secs: u64,
    write_lock: &Mutex<()>,
    routes_path: &Path,
    db: Option<&crate::core::store::Db>,
    s3: &ArcSwapOption<S3Cache>,
    response_cache: &cache::ResponseCache,
    oauth: &OAuthConfig,
    http_client: &reqwest::Client,
    nodes: &NodeRegistry,
) -> Result<bool> {
    let path = session.req_header().uri.path().to_string();
    let method = session.req_header().method.as_str().to_string();
    let query = session.req_header().uri.query().unwrap_or("").to_string();

    if let Some(file) = path.strip_prefix("/node-enroll/") {
        if method != "GET" {
            return send_response(
                session,
                405,
                "text/plain",
                "Method Not Allowed",
                &[("Allow", "GET")],
            )
            .await;
        }
        let Some(token) = file.strip_suffix(".sh") else {
            return send_response(session, 404, "text/plain", "Not Found", &[]).await;
        };
        if token.len() != 64 || !token.chars().all(|c| c.is_ascii_hexdigit()) {
            return send_response(session, 404, "text/plain", "Not Found", &[]).await;
        }
        let Some(script) = enroll::take(token) else {
            return send_response(
                session,
                410,
                "text/plain",
                "This enrollment link has expired or was already used.",
                &[],
            )
            .await;
        };
        log::info!("served one-time node enrollment script");
        return send_response(
            session,
            200,
            "text/x-shellscript; charset=utf-8",
            script,
            &[
                ("Cache-Control", "no-store"),
                (
                    "Content-Disposition",
                    "attachment; filename=\"pingora-node.sh\"",
                ),
            ],
        )
        .await;
    }

    if path == "/node-api/config" {
        let token = session
            .req_header()
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("");
        let header = |name: &str| {
            session
                .req_header()
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
        };
        let meta = NodeMeta {
            hostname: header("x-node-hostname"),
            version: header("x-node-version"),
            wg_ip: header("x-node-wg-ip"),
            port: header("x-node-port").parse().unwrap_or(0),
        };
        return match nodes.config(token, meta) {
            Some((_id, routes)) => {
                let json = serde_json::to_string(&routes).unwrap_or_else(|_| "{}".to_string());
                send_response(session, 200, "application/json", json, &[]).await
            }
            None => send_response(session, 401, "text/plain", "Unauthorized", &[]).await,
        };
    }

    // Headless nodes pull their local route table from the control plane.
    // This endpoint is intentionally separate from the OAuth admin session.
    if path == "/node-config" {
        let expected = std::env::var("NODE_CONFIG_TOKEN").unwrap_or_default();
        let provided = session
            .req_header()
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if expected.is_empty() || provided != format!("Bearer {}", expected) {
            return send_response(session, 401, "text/plain", "Unauthorized", &[]).await;
        }
        let config_path = std::env::var("NODE_ROUTES_FILE")
            .unwrap_or_else(|_| "/etc/pingora-proxy/node-routes.json".to_string());
        match std::fs::read(&config_path) {
            Ok(body) => {
                return send_response(session, 200, "application/json", body, &[]).await;
            }
            Err(e) => {
                log::error!("cannot read node routes {config_path}: {e}");
                return send_response(session, 404, "text/plain", "Node config not found", &[])
                    .await;
            }
        }
    }

    if path == crate::features::webhook::WEBHOOK_PATH {
        return crate::features::webhook::handle(session).await;
    }

    if path == "/auth/login" {
        let state = oauth.sign_session("oauth_state");
        let redirect_uri = format!("https://{}/auth/callback", oauth.admin_host);
        let auth_url = format!(
            "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope=openid%20email&prompt=select_account&state={}",
            urlencoding::encode(&oauth.client_id),
            urlencoding::encode(&redirect_uri),
            urlencoding::encode(&state),
        );
        let mut resp = ResponseHeader::build(302, None)?;
        resp.insert_header("Location", auth_url)?;
        resp.insert_header(
            "Set-Cookie",
            format!("pingora_state={}; Path=/auth/callback; HttpOnly; Secure; SameSite=Lax; Max-Age=300", state),
        )?;
        resp.insert_header("Content-Length", "0")?;
        session.write_response_header(Box::new(resp), true).await?;
        return Ok(true);
    }

    if path == "/auth/callback" {
        let code = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("code="))
            .map(|v| urlencoding::decode(v).unwrap_or_default().into_owned())
            .unwrap_or_default();
        let state = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("state="))
            .map(|v| urlencoding::decode(v).unwrap_or_default().into_owned())
            .unwrap_or_default();

        let state_cookie = session
            .req_header()
            .headers
            .get("cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|c| {
                c.split(';')
                    .find_map(|p| p.trim().strip_prefix("pingora_state="))
            })
            .unwrap_or("");

        if code.is_empty() || state.is_empty() || state != state_cookie {
            return send_response(
                session,
                400,
                "text/plain",
                "Invalid OAuth state or code",
                &[],
            )
            .await;
        }

        let redirect_uri = format!("https://{}/auth/callback", oauth.admin_host);
        let token_res = http_client
            .post("https://oauth2.googleapis.com/token")
            .form(&[
                ("code", code.as_str()),
                ("client_id", oauth.client_id.as_str()),
                ("client_secret", oauth.client_secret.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("grant_type", "authorization_code"),
            ])
            .send()
            .await;

        let token_json: serde_json::Value = match token_res {
            Ok(r) => r.json().await.unwrap_or_default(),
            Err(_) => {
                return send_response(
                    session,
                    502,
                    "text/plain",
                    "Failed to contact Google OAuth",
                    &[],
                )
                .await;
            }
        };

        let access_token = token_json["access_token"].as_str().unwrap_or("");
        if access_token.is_empty() {
            return send_response(
                session,
                401,
                "text/plain",
                "OAuth token exchange failed",
                &[],
            )
            .await;
        }

        let user_res = http_client
            .get("https://www.googleapis.com/oauth2/v2/userinfo")
            .bearer_auth(access_token)
            .send()
            .await;

        let user_json: serde_json::Value = match user_res {
            Ok(r) => r.json().await.unwrap_or_default(),
            Err(_) => {
                return send_response(
                    session,
                    502,
                    "text/plain",
                    "Failed to fetch Google userinfo",
                    &[],
                )
                .await;
            }
        };

        let email = user_json["email"].as_str().unwrap_or("").to_lowercase();
        if !users.load().contains(&email) {
            return send_response(
                session,
                403,
                "text/plain",
                format!("Access denied for {}", email),
                &[],
            )
            .await;
        }

        let signed = oauth.sign_session(&email);
        let cookie = format!(
            "pingora_session={}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=86400",
            signed
        );
        let mut resp = ResponseHeader::build(302, None)?;
        resp.insert_header("Location", "/")?;
        resp.insert_header("Set-Cookie", cookie)?;
        resp.insert_header("Content-Length", "0")?;
        session.write_response_header(Box::new(resp), true).await?;
        return Ok(true);
    }

    if path == "/auth/logout" {
        let mut resp = ResponseHeader::build(302, None)?;
        resp.insert_header("Location", "/")?;
        resp.insert_header(
            "Set-Cookie",
            "pingora_session=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0",
        )?;
        resp.insert_header("Content-Length", "0")?;
        session.write_response_header(Box::new(resp), true).await?;
        return Ok(true);
    }

    let Some(user_email) = get_session_email(oauth, users, session) else {
        return send_response(session, 401, "text/html; charset=utf-8", LOGIN_HTML, &[]).await;
    };

    // Origin check for mutating API requests
    if path.starts_with("/api/") && (method == "POST" || method == "DELETE") {
        let expected_origin = format!("https://{}", oauth.admin_host);
        if let Some(origin) = session
            .req_header()
            .headers
            .get("origin")
            .and_then(|v| v.to_str().ok())
        {
            if origin != expected_origin {
                return send_response(
                    session,
                    403,
                    "text/plain",
                    "Cross-origin request blocked",
                    &[],
                )
                .await;
            }
        }
    }

    if path.starts_with("/api/manage/") {
        return node_manage::proxy(session, http_client, nodes).await;
    }

    if path == "/api/users" && method == "GET" {
        let list: Vec<String> = users.load().iter().cloned().collect();
        return send_response(
            session,
            200,
            "application/json",
            serde_json::to_string(&list).unwrap_or_default(),
            &[],
        )
        .await;
    }

    if path == "/api/wireguard" && method == "GET" {
        return match wireguard::status() {
            Ok(value) => {
                send_response(session, 200, "application/json", value.to_string(), &[]).await
            }
            Err(error) => send_response(session, 500, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/wireguard/peers" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        return match wireguard::add_peer(&value) {
            Ok(response) => {
                send_response(session, 200, "application/json", response.to_string(), &[]).await
            }
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/wireguard/peers" && method == "DELETE" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        return match wireguard::remove_peer(&value) {
            Ok(response) => {
                send_response(session, 200, "application/json", response.to_string(), &[]).await
            }
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/docker" && method == "GET" {
        return send_response(
            session,
            200,
            "application/json",
            docker::list().to_string(),
            &[],
        )
        .await;
    }

    if path == "/api/docker/action" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        return match docker::action(&value) {
            Ok(response) => {
                send_response(session, 200, "application/json", response.to_string(), &[]).await
            }
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/docker/logs" && method == "GET" {
        let id = query_param(&query, "id").unwrap_or_default();
        let tail = query_param(&query, "tail")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(200);
        let value = serde_json::json!({ "id": id, "tail": tail });
        return match docker::logs(&value) {
            Ok(response) => {
                send_response(session, 200, "application/json", response.to_string(), &[]).await
            }
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/terminal/sessions" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let value: serde_json::Value =
            serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
        let cols = value["cols"].as_u64().unwrap_or(120) as u16;
        let rows = value["rows"].as_u64().unwrap_or(32) as u16;
        return match terminal::TerminalManager::global().create(cols, rows) {
            Ok(id) => {
                let response = serde_json::json!({ "id": id });
                send_response(session, 200, "application/json", response.to_string(), &[]).await
            }
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/terminal/sessions" && method == "DELETE" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let value: serde_json::Value =
            serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
        let id = value["id"].as_str().unwrap_or("");
        return match terminal::TerminalManager::global().close(id) {
            Ok(()) => send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await,
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/terminal/input" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let value: serde_json::Value =
            serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
        let id = value["id"].as_str().unwrap_or("");
        let data = value["data"].as_str().unwrap_or("");
        return match terminal::decode_input(data)
            .and_then(|bytes| terminal::TerminalManager::global().input(id, &bytes))
        {
            Ok(()) => send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await,
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/terminal/resize" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let value: serde_json::Value =
            serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
        let id = value["id"].as_str().unwrap_or("");
        let cols = value["cols"].as_u64().unwrap_or(120) as u16;
        let rows = value["rows"].as_u64().unwrap_or(32) as u16;
        return match terminal::TerminalManager::global().resize(id, cols, rows) {
            Ok(()) => send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await,
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/terminal/output" && method == "GET" {
        let id = query_param(&query, "id").unwrap_or_default();
        let cursor = query_param(&query, "cursor")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let wait_ms = query_param(&query, "wait")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            .min(25_000);
        let result = if wait_ms > 0 {
            terminal::TerminalManager::global()
                .wait_output(&id, cursor, Duration::from_millis(wait_ms))
                .await
        } else {
            terminal::TerminalManager::global().output(&id, cursor)
        };
        return match result {
            Ok((cursor, data, alive)) => {
                let response = serde_json::json!({
                    "cursor": cursor,
                    "data": terminal::encode_output(&data),
                    "alive": alive
                });
                send_response(session, 200, "application/json", response.to_string(), &[]).await
            }
            Err(error) => send_response(session, 404, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/users" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) {
            let email = val["email"].as_str().unwrap_or("").trim().to_lowercase();
            if email.contains('@') {
                let _lock = write_lock.lock().await;
                let mut next = (**users.load()).clone();
                next.insert(email);
                crate::core::store::persist_users(
                    db,
                    std::path::Path::new("/etc/pingora-proxy/users.json"),
                    &next,
                );
                users.store(Arc::new(next));
                return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[])
                    .await;
            }
        }
        return send_response(session, 400, "text/plain", "Invalid email", &[]).await;
    }

    if path == "/api/users" && method == "DELETE" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) {
            let email = val["email"].as_str().unwrap_or("").trim().to_lowercase();
            if email == user_email.to_lowercase() {
                return send_response(session, 400, "text/plain", "Cannot remove yourself", &[])
                    .await;
            }
            let _lock = write_lock.lock().await;
            let mut next = (**users.load()).clone();
            next.remove(&email);
            crate::core::store::persist_users(
                db,
                std::path::Path::new("/etc/pingora-proxy/users.json"),
                &next,
            );
            users.store(Arc::new(next));
            return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await;
        }
        return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
    }

    if path == "/api/s3-cache" && method == "GET" {
        let config = s3::load_config(db);
        let stats = s3
            .load_full()
            .map(|cache| cache.stats())
            .unwrap_or_default();
        let response = serde_json::json!({
            "config": config.redacted(),
            "secret_key_set": config.secret_set(),
            "session_token_set": !config.session_token.is_empty(),
            "active": s3.load().is_some(),
            "stats": stats,
        });
        return send_response(
            session,
            200,
            "application/json",
            response.to_string(),
            &[("Cache-Control", "no-store")],
        )
        .await;
    }

    if path == "/api/s3-cache" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(mut next) = serde_json::from_slice::<S3CacheConfig>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let previous = s3::load_config(db);
        // A blank secret means "keep the stored one", so the UI never has to
        // round-trip credentials.
        if next.secret_key.trim().is_empty() {
            next.secret_key = previous.secret_key;
        }
        if next.session_token.trim().is_empty() {
            next.session_token = previous.session_token;
        }
        if let Err(error) = next.validate() {
            return send_response(session, 400, "text/plain", error, &[]).await;
        }
        let built = match S3Cache::from_config(&next) {
            Ok(cache) => cache,
            Err(error) => return send_response(session, 400, "text/plain", error, &[]).await,
        };
        let _lock = write_lock.lock().await;
        if let Err(error) = s3::save_config(db, &next) {
            return send_response(session, 500, "text/plain", error, &[]).await;
        }
        s3.store(built);
        log::info!("s3 cache configuration updated");
        let response = serde_json::json!({
            "config": next.redacted(),
            "secret_key_set": next.secret_set(),
            "session_token_set": !next.session_token.is_empty(),
            "active": s3.load().is_some(),
            "stats": s3.load_full().map(|cache| cache.stats()).unwrap_or_default(),
        });
        return send_response(session, 200, "application/json", response.to_string(), &[]).await;
    }

    if path == "/api/cache/purge" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let host = serde_json::from_slice::<serde_json::Value>(&body_buf)
            .ok()
            .and_then(|value| {
                value
                    .get("host")
                    .and_then(|host| host.as_str())
                    .map(str::trim)
                    .filter(|host| !host.is_empty())
                    .map(str::to_string)
            });
        let Some(host) = host else {
            return send_response(session, 400, "text/plain", "host is required", &[]).await;
        };
        let memory_purged = response_cache.purge_domain(&host);
        let mut s3_purged = 0usize;
        let mut s3_error = None;
        if let Some(s3_cache) = s3.load_full() {
            match s3_cache.purge_domain(&host).await {
                Ok(count) => s3_purged = count,
                Err(error) => {
                    log::warn!("S3 purge failed for {host}: {error}");
                    s3_error = Some(error);
                }
            }
        }
        let response = serde_json::json!({
            "ok": s3_error.is_none(),
            "memory_purged": memory_purged,
            "s3_purged": s3_purged,
            "s3_error": s3_error,
        });
        return send_response(
            session,
            200,
            "application/json",
            response.to_string(),
            &[("Cache-Control", "no-store")],
        )
        .await;
    }

    if path == "/api/routes" && method == "GET" {
        let guard = routes.load();
        let json = serde_json::to_string(&**guard).unwrap_or_else(|_| "{}".to_string());
        return send_response(session, 200, "application/json", json, &[]).await;
    }

    if path == "/api/nodes" && method == "GET" {
        let mut list = nodes.list();
        enrich_nodes_with_wireguard(&mut list);
        let json = serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string());
        return send_response(session, 200, "application/json", json, &[]).await;
    }

    if path == "/api/nodes" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let name = val["name"].as_str().unwrap_or("").trim();
        let host = val["host"].as_str().unwrap_or("").trim();
        let wg_ip = val["wg_ip"]
            .as_str()
            .unwrap_or("")
            .trim()
            .split('/')
            .next()
            .unwrap_or("")
            .trim();
        let port = val["port"].as_u64().unwrap_or(18080) as u16;
        let ssh_user = val["ssh_user"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("root");
        let ssh_port = val["ssh_port"].as_u64().unwrap_or(22).clamp(1, 65535) as u16;
        if wg_ip.is_empty() {
            return send_response(session, 400, "text/plain", "wg_ip is required", &[]).await;
        }
        if wg_ip.parse::<std::net::IpAddr>().is_err() {
            return send_response(session, 400, "text/plain", "wg_ip is not a valid IP", &[]).await;
        }
        let interface = val["wg_interface"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(wireguard::first_interface)
            .unwrap_or_default();
        if interface.is_empty() {
            return send_response(
                session,
                400,
                "text/plain",
                "no WireGuard interface is available",
                &[],
            )
            .await;
        }
        if !ssh::valid_user(ssh_user) {
            return send_response(session, 400, "text/plain", "invalid SSH user", &[]).await;
        }
        let ssh_pubkey = match ssh::ensure_keypair() {
            Ok(key) => key,
            Err(error) => {
                return send_response(session, 500, "text/plain", error, &[]).await;
            }
        };
        if wireguard::peer_links()
            .iter()
            .any(|link| link.wg_ip == wg_ip)
        {
            return send_response(
                session,
                409,
                "text/plain",
                "that WireGuard IP already has a peer",
                &[],
            )
            .await;
        }

        // Adding a node primarily enrolls a WireGuard peer. The edge
        // agent is optional; plain services are reachable through the tunnel.
        let peer_value = serde_json::json!({
            "interface": interface,
            "allowed_ips": [format!("{wg_ip}/32")],
            "generate": true,
            "generate_psk": true
        });
        let peer = match wireguard::add_peer(&peer_value) {
            Ok(peer) => peer,
            Err(error) => {
                return send_response(session, 400, "text/plain", error, &[]).await;
            }
        };
        let public_key = peer["public_key"].as_str().unwrap_or("").to_string();
        let private_key = peer["private_key"].as_str().unwrap_or("").to_string();
        let preshared_key = peer["preshared_key"].as_str().unwrap_or("").to_string();
        let client_config =
            match wireguard::client_config(&interface, &private_key, wg_ip, &preshared_key) {
                Ok(config) => config,
                Err(error) => {
                    let _ = wireguard::remove_peer(&serde_json::json!({
                        "interface": interface,
                        "public_key": public_key
                    }));
                    return send_response(session, 500, "text/plain", error, &[]).await;
                }
            };
        let peer_name = if name.is_empty() { wg_ip } else { name };
        let metadata_file =
            wireguard::write_peer_metadata(&interface, peer_name, &public_key, &private_key)
                .unwrap_or_default();
        let (enroll_token, enroll_expires_unix) = enroll::create(enroll::script(
            &client_config,
            ssh_user,
            ssh_port,
            &ssh_pubkey,
        ));
        let enroll_url = enroll::url(&oauth.admin_host, &enroll_token);
        let enroll_one_liner = enroll::one_liner(&oauth.admin_host, &enroll_token);

        let Some((mut view, token)) = nodes.create(name, host, wg_ip, port, ssh_user, ssh_port)
        else {
            let _ = wireguard::remove_peer(&serde_json::json!({
                "interface": interface,
                "public_key": public_key
            }));
            return send_response(session, 500, "text/plain", "create failed", &[]).await;
        };
        if let Some(updated) = nodes.set_wg_identity(&view.id, &interface, &public_key) {
            view = updated;
        }
        if !host.is_empty() {
            let addr = format!("{}:{}", wg_ip, port);
            let mut cfg = UpstreamConfig::plain(&addr);
            cfg.wireguard = addr.starts_with("10.8.");
            cfg.protocol = "h1".to_string();
            {
                let _lock = write_lock.lock().await;
                let mut next = (**routes.load()).clone();
                next.insert(host.to_string(), cfg);
                routes.store(Arc::new(next));
            }
            crate::core::store::persist_routes(db, routes_path, &routes.load());
        }
        let install = install_command(&oauth.admin_host, &token, &view);
        let resp = serde_json::json!({
            "node": view,
            "token": token,
            "install": install,
            "wireguard": {
                "interface": interface,
                "public_key": public_key,
                "metadata_file": metadata_file
            },
            "enrollment": {
                "url": enroll_url,
                "one_liner": enroll_one_liner,
                "expires_unix": enroll_expires_unix,
                "single_use": true,
                "ssh_user": ssh_user,
                "ssh_port": ssh_port
            }
        });
        return send_response(session, 200, "application/json", resp.to_string(), &[]).await;
    }

    if path == "/api/nodes/update" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let Some(id) = val["id"].as_str() else {
            return send_response(session, 400, "text/plain", "id is required", &[]).await;
        };
        let Some(old) = nodes.get(id) else {
            return send_response(session, 404, "text/plain", "node not found", &[]).await;
        };
        let name = val["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&old.name);
        let host = val["host"].as_str().unwrap_or(&old.host).trim();
        let wg_ip = val["wg_ip"].as_str().unwrap_or(&old.wg_ip).trim();
        let port = val["port"].as_u64().unwrap_or(old.port as u64) as u16;
        let ssh_user = val["ssh_user"]
            .as_str()
            .map(str::trim)
            .unwrap_or(&old.ssh_user);
        let ssh_port = val["ssh_port"]
            .as_u64()
            .unwrap_or(old.ssh_port as u64)
            .clamp(1, 65535) as u16;
        if wg_ip.is_empty() {
            return send_response(session, 400, "text/plain", "wg_ip is required", &[]).await;
        }
        if !ssh::valid_user(ssh_user) {
            return send_response(session, 400, "text/plain", "invalid SSH user", &[]).await;
        }
        if !ssh_user.is_empty() {
            if let Err(error) = ssh::ensure_keypair() {
                return send_response(session, 500, "text/plain", error, &[]).await;
            }
        }
        let Some(view) = nodes.update(id, name, host, wg_ip, port, ssh_user, ssh_port) else {
            return send_response(session, 404, "text/plain", "node not found", &[]).await;
        };
        if old.host != host || old.wg_ip != wg_ip || old.port != port {
            let _lock = write_lock.lock().await;
            let mut next = (**routes.load()).clone();
            if !old.host.is_empty() {
                next.remove(&old.host);
            }
            if !host.is_empty() {
                let mut cfg = UpstreamConfig::plain(&format!("{}:{}", wg_ip, port));
                cfg.wireguard = wg_ip.starts_with("10.8.");
                cfg.protocol = "h1".to_string();
                next.insert(host.to_string(), cfg);
            }
            routes.store(Arc::new(next));
            crate::core::store::persist_routes(db, routes_path, &routes.load());
        }
        let resp = serde_json::json!({ "node": view });
        return send_response(session, 200, "application/json", resp.to_string(), &[]).await;
    }

    if path == "/api/nodes/token" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let Some(id) = val["id"].as_str() else {
            return send_response(session, 400, "text/plain", "id is required", &[]).await;
        };
        let Some((view, token)) = nodes.rotate_token(id) else {
            return send_response(session, 404, "text/plain", "node not found", &[]).await;
        };
        let install = install_command(&oauth.admin_host, &token, &view);
        let resp = serde_json::json!({ "node": view, "token": token, "install": install });
        return send_response(session, 200, "application/json", resp.to_string(), &[]).await;
    }

    if path == "/api/nodes/routes" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let Some(id) = val["id"].as_str() else {
            return send_response(session, 400, "text/plain", "id is required", &[]).await;
        };
        let Ok(routes) =
            serde_json::from_value::<FxHashMap<String, UpstreamConfig>>(val["routes"].clone())
        else {
            return send_response(session, 400, "text/plain", "invalid routes", &[]).await;
        };
        if !nodes.set_routes(id, routes) {
            return send_response(session, 404, "text/plain", "node not found", &[]).await;
        }
        return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await;
    }

    if path == "/api/nodes/toggle" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let Some(id) = val["id"].as_str() else {
            return send_response(session, 400, "text/plain", "id is required", &[]).await;
        };
        let enabled = val["enabled"].as_bool().unwrap_or(true);
        if !nodes.set_enabled(id, enabled) {
            return send_response(session, 404, "text/plain", "node not found", &[]).await;
        }
        return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await;
    }

    if path == "/api/nodes" && method == "DELETE" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let Some(id) = val["id"].as_str() else {
            return send_response(session, 400, "text/plain", "id is required", &[]).await;
        };
        if let Some(node) = nodes.get(id) {
            let enrolled = if !node.wg_public_key.is_empty() {
                Some((node.wg_interface.clone(), node.wg_public_key.clone()))
            } else {
                wireguard::peer_links()
                    .into_iter()
                    .find(|link| link.wg_ip == node.wg_ip)
                    .map(|link| (link.interface, link.public_key))
            };
            if let Some((interface, public_key)) = enrolled {
                if let Err(error) = wireguard::remove_peer(&serde_json::json!({
                    "interface": interface,
                    "public_key": public_key
                })) {
                    log::warn!("could not remove WireGuard peer for node {id}: {error}");
                }
                wireguard::remove_peer_metadata(&interface, &public_key);
            }
        }
        let removed = nodes.delete(id);
        if let Some(node) = removed {
            if !node.host.is_empty() {
                let mut next = (**routes.load()).clone();
                next.remove(&node.host);
                routes.store(Arc::new(next));
                crate::core::store::persist_routes(db, routes_path, &routes.load());
            }
            return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await;
        }
        return send_response(session, 404, "text/plain", "node not found", &[]).await;
    }

    if path == "/api/routes" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        if let Ok(mut entry) = serde_json::from_slice::<RouteEntry>(&body_buf) {
            entry.upstream.addr = entry.upstream.addr.trim().to_string();
            entry.upstream.ensure_lb_state();
            {
                let _lock = write_lock.lock().await;
                let mut next = (**routes.load()).clone();
                next.insert(entry.host.trim().to_string(), entry.upstream);
                routes.store(Arc::new(next));
            }
            crate::core::store::persist_routes(db, routes_path, &routes.load());
            return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await;
        }
        return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
    }

    if path == "/api/routes" && method == "DELETE" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) {
            if let Some(host) = val["host"].as_str() {
                {
                    let _lock = write_lock.lock().await;
                    let mut next = (**routes.load()).clone();
                    next.remove(host);
                    routes.store(Arc::new(next));
                }
                crate::core::store::persist_routes(db, routes_path, &routes.load());
                return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[])
                    .await;
            }
        }
        return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
    }

    if path == "/api/status" && method == "GET" {
        let rss_mb = std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map(|pages| (pages * 4096) as f64 / (1024.0 * 1024.0))
            .unwrap_or(0.0);
        let heap_mb = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmData:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
            })
            .map(|kb| kb / 1024.0)
            .unwrap_or(0.0);
        let upstreams_snapshot = statuses.lock().map(|g| g.clone()).unwrap_or_default();
        let payload = serde_json::json!({
            "version": env!("PINGORA_VERSION"),
            "rss_mb": (rss_mb * 10.0).round() / 10.0,
            "heap_mb": (heap_mb * 10.0).round() / 10.0,
            "active_conns": active_conns.load(Ordering::Relaxed),
            "total_reqs": total_reqs.load(Ordering::Relaxed),
            "uptime_secs": uptime_secs,
            "upstreams": upstreams_snapshot
        });
        return send_response(session, 200, "application/json", payload.to_string(), &[]).await;
    }

    if path == "/api/system/releases" && method == "GET" {
        let repo = std::env::var("UPDATE_REPO")
            .unwrap_or_else(|_| "herlangga72/pingora-proxy".to_string());
        // The releases Atom feed needs no GitHub API token and is not subject
        // to the per-IP unauthenticated API rate limit.
        let url = format!("https://github.com/{repo}/releases.atom");
        let response = http_client
            .get(&url)
            .header("User-Agent", "pingora-proxy")
            .header("Accept", "application/atom+xml")
            .send()
            .await;
        match response {
            Ok(resp) if resp.status().is_success() => {
                let xml = resp.text().await.unwrap_or_default();
                let list = parse_atom_releases(&xml);
                let payload = serde_json::json!({
                    "repo": repo,
                    "current": env!("PINGORA_VERSION"),
                    "releases": list,
                });
                return send_response(session, 200, "application/json", payload.to_string(), &[])
                    .await;
            }
            Ok(resp) => {
                log::warn!("GitHub releases feed failed: {}", resp.status());
                return send_response(
                    session,
                    502,
                    "text/plain",
                    format!("GitHub releases feed returned {}", resp.status()),
                    &[],
                )
                .await;
            }
            Err(err) => {
                log::warn!("GitHub releases request error: {err}");
                return send_response(
                    session,
                    502,
                    "text/plain",
                    "Cannot reach GitHub releases",
                    &[],
                )
                .await;
            }
        }
    }

    if path == "/api/system/upgrade" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let tag = if body_buf.is_empty() {
            None
        } else {
            let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
                return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
            };
            match val.get("tag").and_then(|v| v.as_str()) {
                Some(tag) if !tag.is_empty() && crate::features::webhook::valid_tag(tag) => {
                    Some(tag.to_string())
                }
                Some(tag) if !tag.is_empty() => {
                    return send_response(session, 400, "text/plain", "Invalid tag", &[]).await;
                }
                _ => None,
            }
        };
        match crate::features::webhook::start_update(tag.as_deref()) {
            Ok(()) => {
                log::info!(
                    "admin {} triggered upgrade to {}",
                    user_email,
                    tag.as_deref().unwrap_or("latest")
                );
                let payload = serde_json::json!({
                    "ok": true,
                    "tag": tag.unwrap_or_else(|| "latest".to_string())
                });
                return send_response(session, 202, "application/json", payload.to_string(), &[])
                    .await;
            }
            Err(crate::features::webhook::StartError::Running) => {
                return send_response(
                    session,
                    409,
                    "text/plain",
                    "An update is already running",
                    &[],
                )
                .await;
            }
            Err(crate::features::webhook::StartError::Lock(err)) => {
                log::error!("cannot start update: {err}");
                return send_response(session, 500, "text/plain", "Cannot lock update", &[]).await;
            }
        }
    }

    if path == "/api/connections" && method == "GET" {
        let q = query
            .split('&')
            .find_map(|part| part.strip_prefix("q="))
            .and_then(|v| urlencoding::decode(v).ok())
            .unwrap_or_default()
            .to_string();
        let results = search_connections(&q, 200);
        return send_response(
            session,
            200,
            "application/json",
            serde_json::to_string(&results).unwrap_or_else(|_| "[]".to_string()),
            &[],
        )
        .await;
    }

    if path == "/api/routes/optimize" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) {
            if let Some(host) = val["host"].as_str() {
                let _lock = write_lock.lock().await;
                let mut next = (**routes.load()).clone();
                if let Some(entry) = next.get_mut(host) {
                    entry.protocol = "auto".to_string();
                    routes.store(Arc::new(next));
                    return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[])
                        .await;
                }
            }
        }
        return send_response(session, 400, "text/plain", "Invalid host", &[]).await;
    }

    if path == "/api/dns-configs" && method == "GET" {
        let data =
            serde_json::to_string(&certs::list_public()).unwrap_or_else(|_| "[]".to_string());
        return send_response(session, 200, "application/json", data, &[]).await;
    }

    if path == "/api/dns-configs" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let _lock = write_lock.lock().await;
        return match certs::upsert(&value) {
            Ok(config) => {
                send_response(session, 200, "application/json", config.to_string(), &[]).await
            }
            Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/dns-configs" && method == "DELETE" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
            return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
        };
        let id = value["id"].as_str().unwrap_or("").trim();
        let _lock = write_lock.lock().await;
        return match certs::remove(id) {
            Ok(()) => send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await,
            Err(error) => send_response(session, 404, "text/plain", error, &[]).await,
        };
    }

    if path == "/api/certs/issue" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) {
            let domain = val["domain"].as_str().unwrap_or("").trim();
            let email = val["email"].as_str().unwrap_or("").trim();
            let dns_provider = val["dns_provider"].as_str().unwrap_or("").trim();
            let dns_token = val["dns_token"].as_str().unwrap_or("").trim();
            let method = val["method"].as_str().unwrap_or("auto").trim();
            let dns_config_id = val["dns_config_id"].as_str().unwrap_or("").trim();
            let webroot = val["webroot"].as_str().unwrap_or("/var/www/certbot").trim();
            let webroot = if webroot.is_empty() {
                "/var/www/certbot"
            } else {
                webroot
            };
            if !certs::valid_domain(domain) || !email.contains('@') {
                return send_response(session, 400, "text/plain", "Invalid domain or email", &[])
                    .await;
            }
            if !webroot.starts_with('/') || webroot.contains('\n') {
                return send_response(session, 400, "text/plain", "Invalid webroot path", &[])
                    .await;
            }
            if !matches!(method, "" | "auto" | "webroot" | "standalone" | "dns") {
                return send_response(
                    session,
                    400,
                    "text/plain",
                    "Unsupported validation method",
                    &[],
                )
                .await;
            }
            let domain_owned = domain.to_string();
            let email_owned = email.to_string();
            let method_owned = method.to_string();
            let config_id_owned = dns_config_id.to_string();
            let webroot_owned = webroot.to_string();
            let legacy = serde_json::json!({
                "dns_provider": dns_provider,
                "dns_token": dns_token,
                "dns_email": val["dns_email"].as_str().unwrap_or(""),
                "dns_api_key": val["dns_api_key"].as_str().unwrap_or("")
            });

            let result = tokio::task::spawn_blocking(move || {
                let dns = if !config_id_owned.is_empty() {
                    Some(certs::find(&config_id_owned)?)
                } else if !legacy["dns_provider"].as_str().unwrap_or("").is_empty() {
                    Some(certs::from_legacy(&legacy)?)
                } else {
                    None
                };
                certs::issue_certificate(
                    &domain_owned,
                    &email_owned,
                    &method_owned,
                    dns.as_ref(),
                    &webroot_owned,
                )
            })
            .await
            .unwrap_or_else(|_| Err("certificate job failed".to_string()));
            match result {
                Err(error) => {
                    return send_response(session, 500, "text/plain", error, &[]).await;
                }
                Ok(()) => {
                    let (cert_path, key_path) = certs::cert_paths(domain);
                    let entry = CertEntry {
                        pattern: domain.to_string(),
                        cert_path,
                        key_path,
                    };
                    let mut certs: Vec<CertEntry> = load_certs(db);
                    certs.retain(|c| c.pattern != entry.pattern);
                    certs.push(entry);
                    crate::core::store::persist_certs(
                        db,
                        std::path::Path::new("/etc/pingora-proxy/certs.json"),
                        &certs,
                    );
                    return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[])
                        .await;
                }
            }
        }
        return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
    }

    if path == "/api/certs" && method == "GET" {
        let data = serde_json::to_string(&load_certs(db)).unwrap_or_else(|_| "[]".to_string());
        return send_response(session, 200, "application/json", data, &[]).await;
    }

    if path == "/api/certs" && method == "POST" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        if let Ok(entry) = serde_json::from_slice::<CertEntry>(&body_buf) {
            let mut certs: Vec<CertEntry> = load_certs(db);
            certs.retain(|c| c.pattern != entry.pattern);
            certs.push(entry);
            crate::core::store::persist_certs(
                db,
                std::path::Path::new("/etc/pingora-proxy/certs.json"),
                &certs,
            );
            return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await;
        }
        return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
    }

    if path == "/api/certs" && method == "DELETE" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body_buf) {
            if let Some(pattern) = val["pattern"].as_str() {
                let mut certs: Vec<CertEntry> = load_certs(db);
                certs.retain(|c| c.pattern != pattern);
                crate::core::store::persist_certs(
                    db,
                    std::path::Path::new("/etc/pingora-proxy/certs.json"),
                    &certs,
                );
                return send_response(session, 200, "application/json", r#"{"ok":true}"#, &[])
                    .await;
            }
        }
        return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
    }

    let _ = user_email;
    let asset_path = path.trim_start_matches('/');
    let lookup = if asset_path.is_empty() {
        "index.html"
    } else {
        asset_path
    };
    let (lookup, content) = match Assets::get(lookup) {
        Some(content) => (lookup, content),
        None => match Assets::get("index.html") {
            Some(content) => ("index.html", content),
            None => return send_response(session, 404, "text/plain", "Not Found", &[]).await,
        },
    };
    let hash = content.metadata.sha256_hash();
    let etag = format!("\"{}\"", hex::encode(&hash[..16]));
    // Borrowed embedded bytes point into .rodata, so serving them does not
    // allocate a per-request copy of the asset.
    let data = match content.data {
        std::borrow::Cow::Borrowed(bytes) => Bytes::from_static(bytes),
        std::borrow::Cow::Owned(bytes) => Bytes::from(bytes),
    };
    send_embedded_asset(session, lookup, data, &etag).await
}

const LOGIN_HTML: &str = r#"<!DOCTYPE html><html><head><title>Pingora Admin</title>
<style>body{font-family:system-ui;display:flex;justify-content:center;align-items:center;height:100vh;background:#0f172a;color:#f8fafc;margin:0}
.card{background:#1e293b;padding:2rem;border-radius:12px;text-align:center;box-shadow:0 10px 25px rgba(0,0,0,.3)}
a{display:inline-block;margin-top:1rem;padding:.75rem 1.5rem;background:#3b82f6;color:#fff;text-decoration:none;border-radius:8px;font-weight:600}</style></head>
<body><div class="card"><h2>Pingora Proxy Admin</h2><p>Sign in with an authorized Google account.</p>
<a href="/auth/login">Sign in with Google</a></div></body></html>"#;

fn decode_xml_entities(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn parse_atom_releases(xml: &str) -> Vec<serde_json::Value> {
    let mut releases = Vec::new();
    for entry in xml.split("<entry>").skip(1) {
        let block = entry.split("</entry>").next().unwrap_or("");
        let tag = block
            .split("releases/tag/")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .map(|value| value.trim().to_string())
            .or_else(|| {
                block
                    .split("<id>")
                    .nth(1)
                    .and_then(|rest| rest.split("</id>").next())
                    .and_then(|id| id.trim().rsplit('/').next())
                    .map(|value| value.to_string())
            });
        let Some(tag) = tag else { continue };
        if !crate::features::webhook::valid_tag(&tag) {
            continue;
        }
        let name = block
            .split("<title>")
            .nth(1)
            .and_then(|rest| rest.split("</title>").next())
            .unwrap_or(&tag)
            .trim();
        let published_at = block
            .split("<updated>")
            .nth(1)
            .and_then(|rest| rest.split("</updated>").next())
            .unwrap_or("")
            .trim();
        releases.push(serde_json::json!({
            "tag": tag,
            "name": decode_xml_entities(name),
            "published_at": published_at,
            "prerelease": false,
        }));
    }
    releases
}

#[cfg(test)]
mod tests {
    use super::parse_atom_releases;

    #[test]
    fn parses_atom_release_feed() {
        let xml = r#"<?xml version="1.0"?>
<feed>
<entry>
  <id>tag:github.com,2008:Repository/1/v0.1.8</id>
  <updated>2026-12-17T15:47:00Z</updated>
  <link rel="alternate" type="text/html" href="https://github.com/herlangga72/pingora-proxy/releases/tag/v0.1.8"/>
  <title>PingoraOS v0.1.8 (424f50b)</title>
</entry>
<entry>
  <id>tag:github.com,2008:Repository/1/not-a-tag</id>
  <updated>2026-12-17T15:32:00Z</updated>
  <title>noise</title>
</entry>
<entry>
  <id>tag:github.com,2008:Repository/1/v0.1.7</id>
  <updated>2026-12-17T15:40:00Z</updated>
  <link rel="alternate" type="text/html" href="https://github.com/herlangga72/pingora-proxy/releases/tag/v0.1.7"/>
  <title>PingoraOS &amp; v0.1.7</title>
</entry>
</feed>"#;
        let releases = parse_atom_releases(xml);
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0]["tag"], "v0.1.8");
        assert_eq!(releases[0]["name"], "PingoraOS v0.1.8 (424f50b)");
        assert_eq!(releases[0]["published_at"], "2026-12-17T15:47:00Z");
        assert_eq!(releases[1]["tag"], "v0.1.7");
        assert_eq!(releases[1]["name"], "PingoraOS & v0.1.7");
    }
}
