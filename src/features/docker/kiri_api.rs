//! Minimal Docker Engine API client over Kiri's Unix socket.
//!
//! Kiri's `kiri` wrapper delegates to a Docker CLI that may not be installed
//! (for example with the `kiri-lite` package). When Docker CLI is missing but
//! Kiri's Engine API socket is present, talk to the socket directly so the
//! Docker tab keeps working.

use serde_json::{json, Value};
use std::io::{Read, Write};

fn socket() -> Result<String, String> {
    if let Ok(host) = std::env::var("DOCKER_HOST") {
        let host = host.trim();
        if let Some(path) = host.strip_prefix("unix://") {
            if !path.is_empty() && path.to_ascii_lowercase().contains("kiri") {
                return Ok(path.to_string());
            }
        }
    }
    if let Ok(path) = std::env::var("KIRI_SOCKET") {
        let path = path.trim();
        if !path.is_empty() {
            return Ok(path.to_string());
        }
    }
    if let Some(path) = super::kiri_socket() {
        return Ok(path);
    }
    Err("Kiri socket not found".to_string())
}

pub fn available() -> bool {
    socket().is_ok()
}

fn http(
    socket: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), String> {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let mut stream = UnixStream::connect(socket)
            .map_err(|e| format!("connect Kiri socket {socket}: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

        let mut request = Vec::new();
        request.extend_from_slice(
            format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nAccept: application/json\r\n").as_bytes(),
        );
        if let Some(body) = body {
            request.extend_from_slice(b"Content-Type: application/json\r\n");
            request.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        }
        request.extend_from_slice(b"\r\n");
        if let Some(body) = body {
            request.extend_from_slice(body);
        }
        stream
            .write_all(&request)
            .map_err(|e| format!("write Kiri request: {e}"))?;
        let mut response = Vec::new();
        let mut buffer = [0u8; 8192];
        let mut header_end: Option<usize> = None;
        let mut content_length: Option<usize> = None;
        let mut chunked = false;
        loop {
            let read = stream
                .read(&mut buffer)
                .map_err(|e| format!("read Kiri response: {e}"))?;
            if read == 0 {
                break;
            }
            response.extend_from_slice(&buffer[..read]);
            if header_end.is_none() {
                if let Some(found) = response.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(found);
                    let head = String::from_utf8_lossy(&response[..found]).to_ascii_lowercase();
                    chunked = head.lines().any(|line| {
                        line.starts_with("transfer-encoding:") && line.contains("chunked")
                    });
                    content_length = head.lines().find_map(|line| {
                        line.strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    });
                }
            }
            if let Some(found) = header_end {
                let body = &response[found + 4..];
                if let Some(length) = content_length {
                    if body.len() >= length {
                        response.truncate(found + 4 + length);
                        break;
                    }
                } else if chunked && decode_chunked_partial(body).1 {
                    break;
                }
            }
        }

        let header_end = header_end.ok_or_else(|| "invalid Kiri HTTP response".to_string())?;
        let head = String::from_utf8_lossy(&response[..header_end]).to_string();
        let mut lines = head.lines();
        let status_line = lines.next().unwrap_or("");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<u16>().ok())
            .ok_or_else(|| "invalid Kiri status line".to_string())?;
        let raw_body = &response[header_end + 4..];
        let body_bytes = if chunked {
            decode_chunked(raw_body)
        } else {
            raw_body.to_vec()
        };
        Ok((status, body_bytes))
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, method, path, body);
        Err("Kiri socket API requires Unix".to_string())
    }
}

fn decode_chunked(data: &[u8]) -> Vec<u8> {
    decode_chunked_partial(data).0
}

fn decode_chunked_partial(data: &[u8]) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < data.len() {
        let Some(rel) = data[index..].windows(2).position(|w| w == b"\r\n") else {
            return (out, false);
        };
        let line = String::from_utf8_lossy(&data[index..index + rel]);
        let size_text = line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            return (out, true);
        };
        index += rel + 2;
        if size == 0 {
            return (out, true);
        }
        if index + size > data.len() {
            return (out, false);
        }
        out.extend_from_slice(&data[index..index + size]);
        index += size;
        if index + 2 <= data.len() && &data[index..index + 2] == b"\r\n" {
            index += 2;
        } else if index + 2 > data.len() {
            return (out, false);
        }
    }
    (out, false)
}

fn request_json(
    client: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<Value, String> {
    let (status, bytes) = http(client, method, path, body)?;
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    if status >= 400 {
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| value["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| {
                if text.is_empty() {
                    format!("Kiri API returned HTTP {status}")
                } else {
                    text.clone()
                }
            });
        return Err(message);
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| format!("invalid Kiri JSON: {e}"))
}

fn request_ok(client: &str, method: &str, path: &str, body: Option<&[u8]>) -> Result<(), String> {
    let (status, bytes) = http(client, method, path, body)?;
    if status >= 400 {
        let text = String::from_utf8_lossy(&bytes).trim().to_string();
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| value["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| {
                if text.is_empty() {
                    format!("Kiri API returned HTTP {status}")
                } else {
                    text
                }
            });
        return Err(message);
    }
    Ok(())
}

pub fn list() -> Value {
    let client = match socket() {
        Ok(client) => client,
        Err(error) => {
            return json!({
                "available": false,
                "runtime": "kiri",
                "containers": [],
                "error": error
            })
        }
    };
    let items = match request_json(&client, "GET", "/containers/json?all=1", None) {
        Ok(Value::Array(items)) => items,
        Ok(other) => {
            return json!({
                "available": true,
                "runtime": "kiri",
                "containers": [],
                "error": format!("unexpected Kiri response: {other}")
            })
        }
        Err(error) => {
            return json!({
                "available": false,
                "runtime": "kiri",
                "containers": [],
                "error": error
            })
        }
    };
    let mut containers = Vec::new();
    for item in items {
        let id = item["Id"].as_str().unwrap_or("").to_string();
        let name = item["Names"]
            .as_array()
            .and_then(|names| names.first())
            .and_then(|name| name.as_str())
            .unwrap_or("")
            .trim_start_matches('/')
            .to_string();
        let ports = format_ports(&item["Ports"]);
        let mut entry = json!({
            "id": id,
            "name": name,
            "image": item["Image"].as_str().unwrap_or(""),
            "state": item["State"].as_str().unwrap_or(""),
            "status": item["Status"].as_str().unwrap_or(""),
            "ports": ports,
            "created": item["Created"].to_string(),
            "running_for": "",
            "command": item["Command"].as_str().unwrap_or(""),
            "networks": item["NetworkSettings"]["Networks"],
            "mounts": item["Mounts"],
            "labels": item["Labels"],
            "memory_limit": 0,
            "cpus": Value::Null,
            "pids_limit": Value::Null,
            "restart_policy": "",
            "restart_max_retries": 0
        });
        if !id.is_empty() {
            let path = format!("/containers/{}/json", urlencoding::encode(&id));
            if let Ok(detail) = request_json(&client, "GET", &path, None) {
                apply_limits(&mut entry, &detail);
            }
        }
        containers.push(entry);
    }
    json!({
        "available": true,
        "runtime": "kiri",
        "containers": containers,
        "error": ""
    })
}

fn format_ports(ports: &Value) -> String {
    let Some(ports) = ports.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for port in ports {
        let private = port["PrivatePort"].as_u64().unwrap_or(0);
        let kind = port["Type"].as_str().unwrap_or("tcp");
        match port["PublicPort"].as_u64() {
            Some(public) => {
                let ip = port["IP"].as_str().unwrap_or("0.0.0.0");
                parts.push(format!("{ip}:{public}->{private}/{kind}"));
            }
            None => parts.push(format!("{private}/{kind}")),
        }
    }
    parts.join(", ")
}

fn apply_limits(entry: &mut Value, detail: &Value) {
    let host = &detail["HostConfig"];
    let memory = host["Memory"].as_u64().unwrap_or(0);
    let nano_cpus = host["NanoCpus"].as_u64().unwrap_or(0);
    let quota = host["CpuQuota"].as_i64().unwrap_or(0);
    let period = host["CpuPeriod"].as_i64().unwrap_or(0);
    let cpus = if nano_cpus > 0 {
        Some(nano_cpus as f64 / 1_000_000_000.0)
    } else if quota > 0 && period > 0 {
        Some(quota as f64 / period as f64)
    } else {
        None
    };
    entry["memory_limit"] = json!(memory);
    entry["cpus"] = match cpus {
        Some(value) => json!(value),
        None => Value::Null,
    };
    entry["pids_limit"] = host["PidsLimit"].clone();
    entry["restart_policy"] = json!(host["RestartPolicy"]["Name"].as_str().unwrap_or(""));
    entry["restart_max_retries"] = json!(host["RestartPolicy"]["MaximumRetryCount"]
        .as_u64()
        .unwrap_or(0));
}

pub fn action(value: &Value) -> Result<Value, String> {
    let client = socket()?;
    let id = value["id"].as_str().unwrap_or("").trim();
    let action = value["action"].as_str().unwrap_or("").trim();
    if !super::valid_target(id) {
        return Err("invalid container id or name".to_string());
    }
    let encoded = urlencoding::encode(id);
    match action {
        "start" | "stop" | "restart" | "pause" | "unpause" => {
            request_ok(
                &client,
                "POST",
                &format!("/containers/{encoded}/{action}"),
                None,
            )?;
            Ok(json!({ "ok": true, "output": "" }))
        }
        "update" => {
            let body = build_update_body(value)?;
            let bytes = serde_json::to_vec(&body).map_err(|e| format!("encode update: {e}"))?;
            request_ok(
                &client,
                "POST",
                &format!("/containers/{encoded}/update"),
                Some(&bytes),
            )?;
            Ok(json!({ "ok": true, "output": "" }))
        }
        _ => Err("unsupported docker action".to_string()),
    }
}

fn build_update_body(value: &Value) -> Result<Value, String> {
    let mut body = serde_json::Map::new();
    let mut changed = false;
    if let Some(memory) = field(value, "memory") {
        if !super::valid_memory(&memory) {
            return Err("invalid memory limit (use e.g. 512m or 1g)".to_string());
        }
        body.insert("Memory".to_string(), json!(memory_bytes(&memory)?));
        changed = true;
    }
    if let Some(cpus) = field(value, "cpus") {
        let parsed: f64 = cpus.parse().map_err(|_| "invalid cpus value".to_string())?;
        if !parsed.is_finite() || parsed <= 0.0 || parsed > 1024.0 {
            return Err("cpus must be between 0 and 1024".to_string());
        }
        body.insert("NanoCpus".to_string(), json!((parsed * 1e9).round() as i64));
        changed = true;
    }
    if let Some(pids) = field(value, "pids_limit") {
        let parsed: i64 = pids.parse().map_err(|_| "invalid pids limit".to_string())?;
        if parsed == 0 || parsed < -1 {
            return Err("pids limit must be -1 (unlimited) or a positive number".to_string());
        }
        body.insert("PidsLimit".to_string(), json!(parsed));
        changed = true;
    }
    if let Some(restart) = field(value, "restart") {
        if !super::valid_restart_policy(&restart) {
            return Err(
                "restart policy must be no, on-failure[:N], always, or unless-stopped".to_string(),
            );
        }
        let (name, retries) = match restart.strip_prefix("on-failure:") {
            Some(retries) => (
                "on-failure".to_string(),
                retries.parse::<u64>().unwrap_or(0),
            ),
            None => (restart, 0),
        };
        body.insert(
            "RestartPolicy".to_string(),
            json!({ "Name": name, "MaximumRetryCount": retries }),
        );
        changed = true;
    }
    if !changed {
        return Err("no container update fields provided".to_string());
    }
    Ok(Value::Object(body))
}

fn field(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn memory_bytes(value: &str) -> Result<u64, String> {
    let lower = value.trim().to_ascii_lowercase();
    let multipliers = [
        ("gib", 1024u64 * 1024 * 1024),
        ("mib", 1024 * 1024),
        ("kib", 1024),
        ("gb", 1024 * 1024 * 1024),
        ("mb", 1024 * 1024),
        ("kb", 1024),
        ("g", 1024 * 1024 * 1024),
        ("m", 1024 * 1024),
        ("k", 1024),
        ("b", 1),
    ];
    for (suffix, multiplier) in multipliers {
        if let Some(number) = lower.strip_suffix(suffix) {
            let parsed: f64 = number
                .parse()
                .map_err(|_| "invalid memory limit".to_string())?;
            if !parsed.is_finite() || parsed <= 0.0 {
                return Err("invalid memory limit".to_string());
            }
            return Ok((parsed * multiplier as f64).round() as u64);
        }
    }
    let parsed: f64 = lower
        .parse()
        .map_err(|_| "invalid memory limit".to_string())?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return Err("invalid memory limit".to_string());
    }
    Ok(parsed.round() as u64)
}

pub fn logs(value: &Value) -> Result<Value, String> {
    let client = socket()?;
    let id = value["id"].as_str().unwrap_or("").trim();
    if !super::valid_target(id) {
        return Err("invalid container id or name".to_string());
    }
    let tail = value["tail"].as_u64().unwrap_or(200).clamp(1, 2000);
    let encoded = urlencoding::encode(id);
    let mut tty = false;
    if let Ok(detail) = request_json(&client, "GET", &format!("/containers/{encoded}/json"), None) {
        tty = detail["Config"]["Tty"].as_bool().unwrap_or(false);
    }
    let path =
        format!("/containers/{encoded}/logs?stdout=1&stderr=1&timestamps=1&follow=0&tail={tail}");
    let (status, bytes) = http(&client, "GET", &path, None)?;
    if status >= 400 {
        let text = String::from_utf8_lossy(&bytes).trim().to_string();
        return Err(if text.is_empty() {
            format!("Kiri API returned HTTP {status}")
        } else {
            text
        });
    }
    let raw = if tty { bytes } else { demux_logs(&bytes) };
    let truncated = raw.len() > 512 * 1024;
    let mut text = String::from_utf8_lossy(&raw[..raw.len().min(512 * 1024)]).to_string();
    if text.len() > 512 * 1024 {
        text.truncate(512 * 1024);
    }
    Ok(json!({ "ok": true, "logs": text, "truncated": truncated }))
}

/// Docker multiplexes stdout/stderr with an 8-byte header per frame. Some
/// engines return raw bytes instead, so fall back when frames do not parse.
fn demux_logs(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut index = 0usize;
    let mut frames = 0usize;
    while index + 8 <= data.len() {
        let stream_type = data[index];
        let size = u32::from_be_bytes([
            data[index + 4],
            data[index + 5],
            data[index + 6],
            data[index + 7],
        ]) as usize;
        if stream_type > 2 || index + 8 + size > data.len() {
            if frames == 0 {
                return data.to_vec();
            }
            break;
        }
        out.extend_from_slice(&data[index + 8..index + 8 + size]);
        index += 8 + size;
        frames += 1;
    }
    if frames == 0 {
        data.to_vec()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chunked_responses() {
        let data = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(data), b"Wikipedia");
    }

    #[test]
    fn parses_memory_units() {
        assert_eq!(memory_bytes("512m").unwrap(), 512 * 1024 * 1024);
        assert_eq!(memory_bytes("1g").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(memory_bytes("1024").unwrap(), 1024);
        assert!(memory_bytes("-1").is_err());
    }

    #[test]
    fn builds_update_body() {
        let body = build_update_body(&json!({
            "memory": "256m",
            "cpus": "1.5",
            "pids_limit": "128",
            "restart": "on-failure:3"
        }))
        .unwrap();
        assert_eq!(body["Memory"], json!(256 * 1024 * 1024));
        assert_eq!(body["NanoCpus"], json!(1_500_000_000i64));
        assert_eq!(body["PidsLimit"], json!(128));
        assert_eq!(body["RestartPolicy"]["Name"], json!("on-failure"));
        assert_eq!(body["RestartPolicy"]["MaximumRetryCount"], json!(3));
    }

    #[test]
    fn demuxes_docker_log_frames() {
        let mut frame = vec![1u8, 0, 0, 0, 0, 0, 0, 5];
        frame.extend_from_slice(b"hello");
        assert_eq!(demux_logs(&frame), b"hello");
        assert_eq!(demux_logs(b"raw-text"), b"raw-text");
    }
}
