use crate::features::admin::api::{read_admin_body, send_response};
use crate::features::nodes::registry::NodeRegistry;
use crate::features::nodes::ssh::Target;
use crate::features::{docker, terminal, wireguard};
use pingora::prelude::*;
use pingora::proxy::Session;
use std::time::Duration;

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

fn forwarded_query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|part| !part.is_empty() && !part.starts_with("node=") && !part.starts_with("peer="))
        .filter_map(|part| {
            let (key, value) = part.split_once('=')?;
            Some((
                urlencoding::decode(key).ok()?.into_owned(),
                urlencoding::decode(value).ok()?.into_owned(),
            ))
        })
        .collect()
}

/// Handle `/node-api/manage/*` on a headless edge node. The listener is bound to
/// WireGuard, and `request_filter` limits this path to the control-plane WG IP.
pub async fn handle_local(session: &mut Session) -> Result<bool> {
    let path = session.req_header().uri.path().to_string();
    let Some(rest) = path.strip_prefix("/node-api/manage/") else {
        return send_response(session, 404, "text/plain", "Not Found", &[]).await;
    };
    let method = session.req_header().method.as_str().to_string();
    let query = session.req_header().uri.query().unwrap_or("").to_string();
    log::info!("node manage {method} {rest}");

    match (method.as_str(), rest) {
        ("GET", "wireguard") => {
            log::info!("node manage wireguard start");
            let result = wireguard::status();
            log::info!("node manage wireguard done");
            match result {
                Ok(value) => {
                    send_response(session, 200, "application/json", value.to_string(), &[]).await
                }
                Err(error) => send_response(session, 500, "text/plain", error, &[]).await,
            }
        }
        ("POST", "wireguard/peers") | ("DELETE", "wireguard/peers") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
                return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
            };
            let result = if method == "POST" {
                wireguard::add_peer(&value)
            } else {
                wireguard::remove_peer(&value)
            };
            match result {
                Ok(response) => {
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("GET", "docker") => {
            log::info!("node manage docker start");
            let result = docker::list();
            log::info!("node manage docker done");
            send_response(session, 200, "application/json", result.to_string(), &[]).await
        }
        ("POST", "docker/action") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
                return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
            };
            match docker::action(&value) {
                Ok(response) => {
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("GET", "docker/logs") => {
            let value = serde_json::json!({
                "id": query_param(&query, "id").unwrap_or_default(),
                "tail": query_param(&query, "tail").and_then(|v| v.parse::<u64>().ok()).unwrap_or(200)
            });
            match docker::logs(&value) {
                Ok(response) => {
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("POST", "terminal/sessions") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let value: serde_json::Value =
                serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
            let cols = value["cols"].as_u64().unwrap_or(120) as u16;
            let rows = value["rows"].as_u64().unwrap_or(32) as u16;
            match terminal::TerminalManager::global().create(cols, rows) {
                Ok(id) => {
                    let response = serde_json::json!({ "id": id });
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("DELETE", "terminal/sessions") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let value: serde_json::Value =
                serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
            let id = value["id"].as_str().unwrap_or("");
            match terminal::TerminalManager::global().close(id) {
                Ok(()) => {
                    send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("POST", "terminal/input") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let value: serde_json::Value =
                serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
            let id = value["id"].as_str().unwrap_or("");
            let data = value["data"].as_str().unwrap_or("");
            match terminal::decode_input(data)
                .and_then(|bytes| terminal::TerminalManager::global().input(id, &bytes))
            {
                Ok(()) => {
                    send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("POST", "terminal/resize") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let value: serde_json::Value =
                serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
            let id = value["id"].as_str().unwrap_or("");
            let cols = value["cols"].as_u64().unwrap_or(120) as u16;
            let rows = value["rows"].as_u64().unwrap_or(32) as u16;
            match terminal::TerminalManager::global().resize(id, cols, rows) {
                Ok(()) => {
                    send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("GET", "terminal/output") => {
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
            match result {
                Ok((cursor, data, alive)) => {
                    let response = serde_json::json!({
                        "cursor": cursor,
                        "data": terminal::encode_output(&data),
                        "alive": alive
                    });
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 404, "text/plain", error, &[]).await,
            }
        }
        _ => send_response(session, 404, "text/plain", "Not Found", &[]).await,
    }
}

/// Proxy a control-plane `/api/manage/*` request to one registered node over
/// WireGuard. The node accepts it only from the control-plane WG address.
pub async fn proxy(
    session: &mut Session,
    http_client: &reqwest::Client,
    nodes: &NodeRegistry,
) -> Result<bool> {
    let path = session.req_header().uri.path().to_string();
    let Some(rest) = path.strip_prefix("/api/manage/") else {
        return send_response(session, 404, "text/plain", "Not Found", &[]).await;
    };
    let query = session.req_header().uri.query().unwrap_or("").to_string();
    let node_id = query_param(&query, "node").unwrap_or_default();
    let peer_id = query_param(&query, "peer").unwrap_or_default();
    let (wg_ip, port, ssh_target) = if !node_id.is_empty() {
        let Some(node) = nodes.get(&node_id) else {
            return send_response(session, 404, "text/plain", "Node not found", &[]).await;
        };
        if !node.enabled {
            return send_response(session, 409, "text/plain", "Node is disabled", &[]).await;
        }
        let ssh_target = if node.ssh_user.is_empty() {
            None
        } else {
            match Target::new(&node.ssh_user, &node.wg_ip, node.ssh_port) {
                Ok(target) => Some(target),
                Err(error) => {
                    return send_response(session, 400, "text/plain", error, &[]).await;
                }
            }
        };
        (node.wg_ip, node.port, ssh_target)
    } else if !peer_id.is_empty() {
        // A peer may not be a registered node yet. Accept only peers that are
        // actually present in the WireGuard table, so this cannot be used as a
        // generic SSRF proxy.
        let links = wireguard::peer_links();
        let Some(link) = links.iter().find(|link| {
            link.wg_ip == peer_id || link.name == peer_id || link.public_key == peer_id
        }) else {
            return send_response(session, 404, "text/plain", "WireGuard peer not found", &[])
                .await;
        };
        let registered = nodes
            .list()
            .into_iter()
            .find(|node| node.wg_ip == link.wg_ip);
        let port = registered.map(|node| node.port).unwrap_or(18080);
        (link.wg_ip.clone(), port, None)
    } else {
        return send_response(
            session,
            400,
            "text/plain",
            "node or peer target is required",
            &[],
        )
        .await;
    };
    if let Some(ssh_target) = ssh_target {
        return handle_ssh_manage(session, rest, &query, &ssh_target).await;
    }
    let target = format!("http://{wg_ip}:{port}/node-api/manage/{rest}");
    let method = session.req_header().method.as_str().to_string();
    let mut request = http_client
        .request(
            reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET),
            &target,
        )
        .timeout(Duration::from_secs(30));
    let forwarded_query = forwarded_query_pairs(&query);
    if !forwarded_query.is_empty() {
        request = request.query(&forwarded_query);
    }
    if method == "POST" || method == "DELETE" {
        let Some(body_buf) = read_admin_body(session).await? else {
            return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
        };
        request = request
            .header("Content-Type", "application/json")
            .body(body_buf);
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or(if status < 400 {
                    "application/json"
                } else {
                    "text/plain; charset=utf-8"
                })
                .to_string();
            let body = response
                .text()
                .await
                .unwrap_or_else(|_| "node response read failed".to_string());
            send_response(session, status, &content_type, body, &[]).await
        }
        Err(error) => {
            send_response(
                session,
                502,
                "text/plain",
                format!("node management request failed: {error}"),
                &[],
            )
            .await
        }
    }
}

async fn handle_ssh_manage(
    session: &mut Session,
    rest: &str,
    query: &str,
    target: &Target,
) -> Result<bool> {
    let method = session.req_header().method.as_str().to_string();
    match (method.as_str(), rest) {
        ("GET", "docker") => {
            let value = docker::list_ssh(target);
            send_response(session, 200, "application/json", value.to_string(), &[]).await
        }
        ("POST", "docker/action") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body_buf) else {
                return send_response(session, 400, "text/plain", "Invalid JSON", &[]).await;
            };
            match docker::action_ssh(target, &value) {
                Ok(response) => {
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("GET", "docker/logs") => {
            let value = serde_json::json!({
                "id": query_param(query, "id").unwrap_or_default(),
                "tail": query_param(query, "tail").and_then(|v| v.parse::<u64>().ok()).unwrap_or(200)
            });
            match docker::logs_ssh(target, &value) {
                Ok(response) => {
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("POST", "terminal/sessions") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let value: serde_json::Value =
                serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
            let cols = value["cols"].as_u64().unwrap_or(120) as u16;
            let rows = value["rows"].as_u64().unwrap_or(32) as u16;
            match terminal::TerminalManager::global().create_ssh(target, cols, rows) {
                Ok(id) => {
                    let response = serde_json::json!({ "id": id });
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("DELETE", "terminal/sessions") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let value: serde_json::Value =
                serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
            let id = value["id"].as_str().unwrap_or("");
            match terminal::TerminalManager::global().close(id) {
                Ok(()) => {
                    send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("POST", "terminal/input") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let value: serde_json::Value =
                serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
            let id = value["id"].as_str().unwrap_or("");
            let data = value["data"].as_str().unwrap_or("");
            match terminal::decode_input(data)
                .and_then(|bytes| terminal::TerminalManager::global().input(id, &bytes))
            {
                Ok(()) => {
                    send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("POST", "terminal/resize") => {
            let Some(body_buf) = read_admin_body(session).await? else {
                return send_response(session, 413, "text/plain", "Payload Too Large", &[]).await;
            };
            let value: serde_json::Value =
                serde_json::from_slice(&body_buf).unwrap_or_else(|_| serde_json::json!({}));
            let id = value["id"].as_str().unwrap_or("");
            let cols = value["cols"].as_u64().unwrap_or(120) as u16;
            let rows = value["rows"].as_u64().unwrap_or(32) as u16;
            match terminal::TerminalManager::global().resize(id, cols, rows) {
                Ok(()) => {
                    send_response(session, 200, "application/json", r#"{"ok":true}"#, &[]).await
                }
                Err(error) => send_response(session, 400, "text/plain", error, &[]).await,
            }
        }
        ("GET", "terminal/output") => {
            let id = query_param(query, "id").unwrap_or_default();
            let cursor = query_param(query, "cursor")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let wait_ms = query_param(query, "wait")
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
            match result {
                Ok((cursor, data, alive)) => {
                    let response = serde_json::json!({
                        "cursor": cursor,
                        "data": terminal::encode_output(&data),
                        "alive": alive
                    });
                    send_response(session, 200, "application/json", response.to_string(), &[]).await
                }
                Err(error) => send_response(session, 404, "text/plain", error, &[]).await,
            }
        }
        _ => {
            send_response(
                session,
                501,
                "text/plain",
                "SSH management supports Docker and terminal endpoints only",
                &[],
            )
            .await
        }
    }
}
