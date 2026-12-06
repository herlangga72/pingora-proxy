use crate::core::config::{LoadBalanceMode, UpstreamConfig};
use rustc_hash::FxHashMap;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Default)]
struct UpstreamGroup {
    servers: Vec<String>,
    lb_mode: LoadBalanceMode,
}

/// Run `nginx -T` to let Nginx compile and dump its full resolved configuration.
pub fn try_nginx_dump() -> Option<String> {
    let output = Command::new("nginx").arg("-T").output().ok()?;
    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        if !stdout.trim().is_empty() {
            return Some(stdout);
        }
    }
    None
}

/// Parse a full `nginx -T` dump and return a map of hostname -> UpstreamConfig.
pub fn parse_nginx_dump(dump: &str) -> FxHashMap<String, UpstreamConfig> {
    let mut upstreams: HashMap<String, UpstreamGroup> = HashMap::new();
    collect_upstreams(dump, &mut upstreams);
    let mut routes: FxHashMap<String, UpstreamConfig> = FxHashMap::default();
    parse_servers(dump, &upstreams, &mut routes);
    routes
}

/// Discover standard Nginx configuration files on the system.
pub fn discover_nginx_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();

    let dirs = ["/etc/nginx/sites-enabled", "/etc/nginx/conf.d"];
    for dir in &dirs {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                    if seen.insert(canon) {
                        files.push(path);
                    }
                }
            }
        }
    }

    let main_conf = Path::new("/etc/nginx/nginx.conf");
    if main_conf.is_file() {
        let canon = fs::canonicalize(main_conf).unwrap_or_else(|_| main_conf.to_path_buf());
        if seen.insert(canon) {
            files.push(main_conf.to_path_buf());
        }
    }

    files.sort();
    files
}

/// Parse Nginx configuration files and return a map of hostname -> UpstreamConfig.
pub fn parse_nginx_files(paths: &[PathBuf]) -> FxHashMap<String, UpstreamConfig> {
    let mut upstreams: HashMap<String, UpstreamGroup> = HashMap::new();
    let mut contents = Vec::new();

    for path in paths {
        if let Ok(text) = fs::read_to_string(path) {
            contents.push(text);
        }
    }

    // First pass: collect all `upstream` blocks across all files.
    for text in &contents {
        collect_upstreams(text, &mut upstreams);
    }

    // Second pass: extract `server` blocks and their `server_name` + `proxy_pass`.
    let mut routes: FxHashMap<String, UpstreamConfig> = FxHashMap::default();
    for text in &contents {
        parse_servers(text, &upstreams, &mut routes);
    }

    routes
}

fn strip_comments(line: &str) -> &str {
    // Simple comment stripping (respecting that # outside quotes starts a comment).
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn collect_upstreams(text: &str, upstreams: &mut HashMap<String, UpstreamGroup>) {
    let mut in_upstream: Option<String> = None;
    let mut depth: i32 = 0;

    for raw_line in text.lines() {
        let line = strip_comments(raw_line).trim();
        if line.is_empty() {
            continue;
        }

        if in_upstream.is_none() {
            if let Some(rest) = line.strip_prefix("upstream ") {
                let name = rest
                    .split(|c: char| c.is_whitespace() || c == '{')
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_string();
                if !name.is_empty() {
                    in_upstream = Some(name.clone());
                    upstreams.entry(name).or_default();
                    depth = line.matches('{').count() as i32 - line.matches('}').count() as i32;
                    if depth <= 0 {
                        in_upstream = None;
                    }
                    continue;
                }
            }
        } else {
            depth += line.matches('{').count() as i32;
            depth -= line.matches('}').count() as i32;

            if let Some(ref name) = in_upstream {
                let group = upstreams.entry(name.clone()).or_default();
                let directive = line.trim_end_matches(';').trim();
                if directive == "least_conn" {
                    group.lb_mode = LoadBalanceMode::LeastConn;
                } else if directive == "ip_hash" {
                    group.lb_mode = LoadBalanceMode::IpHash;
                } else if directive == "random" || directive.starts_with("random ") {
                    group.lb_mode = LoadBalanceMode::Random;
                } else if let Some(rest) = line.strip_prefix("server ") {
                    let addr = rest
                        .trim_end_matches(';')
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    if !addr.is_empty() {
                        group.servers.push(addr);
                    }
                }
            }

            if depth <= 0 {
                in_upstream = None;
                depth = 0;
            }
        }
    }
}

fn parse_servers(
    text: &str,
    upstreams: &HashMap<String, UpstreamGroup>,
    routes: &mut FxHashMap<String, UpstreamConfig>,
) {
    let mut in_server = false;
    let mut depth: i32 = 0;
    let mut server_names: Vec<String> = Vec::new();
    let mut proxy_target: Option<String> = None;

    for raw_line in text.lines() {
        let line = strip_comments(raw_line).trim();
        if line.is_empty() {
            continue;
        }

        if !in_server {
            let is_server_block =
                line == "server{" || line.starts_with("server ") && line.contains('{');
            if is_server_block {
                in_server = true;
                depth = line.matches('{').count() as i32 - line.matches('}').count() as i32;
                server_names.clear();
                proxy_target = None;
                if depth <= 0 {
                    in_server = false;
                }
            }
            continue;
        }

        depth += line.matches('{').count() as i32;
        depth -= line.matches('}').count() as i32;

        if let Some(rest) = line.strip_prefix("server_name ") {
            let names_part = rest.trim_end_matches(';').trim();
            for name in names_part.split_whitespace() {
                let clean = name.trim_matches(|c| c == '"' || c == '\'');
                if !clean.is_empty() && clean != "_" && clean != "localhost" {
                    server_names.push(clean.to_string());
                }
            }
        } else if let Some(rest) = line.strip_prefix("proxy_pass ") {
            if proxy_target.is_none() {
                let target = rest
                    .trim_end_matches(';')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string();
                if !target.is_empty() {
                    proxy_target = Some(target);
                }
            }
        }

        if depth <= 0 {
            if let Some(ref target) = proxy_target {
                if let Some(cfg) = build_upstream_config(target, upstreams) {
                    for host in &server_names {
                        routes.entry(host.clone()).or_insert_with(|| cfg.clone());
                    }
                }
            }
            in_server = false;
            depth = 0;
            server_names.clear();
            proxy_target = None;
        }
    }
}

fn normalize_addr(raw: &str, is_tls: bool) -> String {
    if raw.contains(':') {
        raw.to_string()
    } else if is_tls {
        format!("{}:443", raw)
    } else {
        format!("{}:80", raw)
    }
}

fn build_upstream_config(
    target: &str,
    upstreams: &HashMap<String, UpstreamGroup>,
) -> Option<UpstreamConfig> {
    let (is_tls, rest) = match target.split_once("://") {
        Some(("https", r)) => (true, r),
        Some(("http", r)) => (false, r),
        _ => return None,
    };

    let host_port = rest.split('/').next().unwrap_or("").trim();
    if host_port.is_empty() {
        return None;
    }

    if let Some(group) = upstreams.get(host_port) {
        let backends: Vec<String> = group
            .servers
            .iter()
            .map(|s| normalize_addr(s, is_tls))
            .collect();
        let primary = backends.first()?.clone();
        let mut cfg = UpstreamConfig::plain(&primary);
        cfg.backends = backends;
        cfg.lb_mode = group.lb_mode;
        if is_tls {
            cfg.tls = true;
            cfg.sni = primary.split(':').next().unwrap_or("").to_string();
        }
        return Some(cfg);
    }

    let addr = normalize_addr(host_port, is_tls);
    let mut cfg = UpstreamConfig::plain(&addr);
    if is_tls {
        cfg.tls = true;
        cfg.sni = host_port.split(':').next().unwrap_or("").to_string();
    }
    Some(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_basic_nginx_and_upstream() {
        let conf = r#"
upstream backend_app {
    server 10.8.0.5:8080;
    server 10.8.0.6:8080;
}

server {
    listen 80;
    server_name app.example.com www.app.example.com;

    location / {
        proxy_pass http://backend_app;
    }
}

server {
    listen 443 ssl;
    server_name api.example.com;

    location / {
        proxy_pass https://127.0.0.1:8443/;
    }
}
"#;
        let mut upstreams = HashMap::new();
        collect_upstreams(conf, &mut upstreams);
        let mut routes = FxHashMap::default();
        parse_servers(conf, &upstreams, &mut routes);

        assert_eq!(routes.len(), 3);
        let app = routes.get("app.example.com").unwrap();
        assert_eq!(app.addr, "10.8.0.5:8080");
        assert!(app.wireguard);
        assert!(!app.tls);

        assert_eq!(
            routes.get("www.app.example.com").unwrap().addr,
            "10.8.0.5:8080"
        );

        let api = routes.get("api.example.com").unwrap();
        assert_eq!(api.addr, "127.0.0.1:8443");
        assert!(api.tls);
        assert_eq!(api.sni, "127.0.0.1");
    }
}
