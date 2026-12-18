use crate::features::nodes::ssh::Target;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

mod kiri_api;

const CLI_ENV: &str = "PINGORA_CONTAINER_CLI";

#[derive(Clone)]
struct Cli {
    bin: String,
    envs: Vec<(&'static str, String)>,
    label: &'static str,
}

fn binary_exists(name: &str) -> bool {
    if name.contains('/') || name.contains('\\') {
        return Path::new(name).is_file();
    }
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(name);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

fn configured_cli() -> Option<String> {
    std::env::var(CLI_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn kiri_socket() -> Option<String> {
    if let Ok(socket) = std::env::var("KIRI_SOCKET") {
        let socket = socket.trim();
        if !socket.is_empty() {
            return Some(socket.to_string());
        }
    }
    let mut sockets = vec!["/run/kiri/docker.sock".to_string()];
    if let Some(home) = std::env::var_os("HOME") {
        sockets.push(
            Path::new(&home)
                .join(".kiri/run/docker.sock")
                .to_string_lossy()
                .to_string(),
        );
    }
    sockets.into_iter().find(|path| Path::new(path).exists())
}

fn docker_context() -> Option<String> {
    let output = Command::new("docker")
        .args(["context", "show"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let context = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if context.is_empty() {
        None
    } else {
        Some(context)
    }
}

/// Kiri serves the Docker Engine API on its own socket. Point the ordinary
/// `docker` CLI at that socket instead of invoking the `kiri` wrapper, which
/// requires Kiri's bundled Docker CLI to be installed on PATH.
fn kiri_target() -> Option<Cli> {
    if let Ok(host) = std::env::var("DOCKER_HOST") {
        let host = host.trim();
        if !host.is_empty() {
            return host.to_ascii_lowercase().contains("kiri").then(|| Cli {
                bin: "docker".to_string(),
                envs: Vec::new(),
                label: "kiri",
            });
        }
    }
    if let Ok(context) = std::env::var("DOCKER_CONTEXT") {
        let context = context.trim();
        if !context.is_empty() {
            return context.eq_ignore_ascii_case("kiri").then(|| Cli {
                bin: "docker".to_string(),
                envs: Vec::new(),
                label: "kiri",
            });
        }
    }
    if let Ok(socket) = std::env::var("KIRI_SOCKET") {
        let socket = socket.trim();
        if !socket.is_empty() {
            return Some(Cli {
                bin: "docker".to_string(),
                envs: vec![("DOCKER_HOST", format!("unix://{socket}"))],
                label: "kiri",
            });
        }
    }
    if let Some(socket) = kiri_socket() {
        return Some(Cli {
            bin: "docker".to_string(),
            envs: vec![("DOCKER_HOST", format!("unix://{socket}"))],
            label: "kiri",
        });
    }
    let kiri_present = binary_exists("kiri")
        || Path::new("/run/kiri").exists()
        || std::env::var_os("HOME")
            .map(|home| Path::new(&home).join(".kiri").exists())
            .unwrap_or(false);
    if kiri_present {
        if let Some(context) = docker_context() {
            if context == "kiri" {
                return Some(Cli {
                    bin: "docker".to_string(),
                    envs: Vec::new(),
                    label: "kiri",
                });
            }
        }
    }
    None
}

fn primary_cli(remote: Option<&Target>) -> Cli {
    if let Some(configured) = configured_cli() {
        let label = if configured.to_ascii_lowercase().contains("kiri") {
            "kiri"
        } else {
            "docker"
        };
        return Cli {
            bin: configured,
            envs: Vec::new(),
            label,
        };
    }
    // Over SSH we cannot inspect the remote host cheaply; try Docker first and
    // fall back to Kiri's socket or CLI if that command cannot connect.
    if remote.is_some() {
        return Cli {
            bin: "docker".to_string(),
            envs: Vec::new(),
            label: "docker",
        };
    }
    let docker_ok = binary_exists("docker");
    let kiri_ok = binary_exists("kiri");
    let kiri_active = kiri_target();
    if kiri_ok && (!docker_ok || kiri_active.is_some()) {
        return Cli {
            bin: "kiri".to_string(),
            envs: Vec::new(),
            label: "kiri",
        };
    }
    if docker_ok {
        if let Some(target) = kiri_active {
            return target;
        }
        return Cli {
            bin: "docker".to_string(),
            envs: Vec::new(),
            label: "docker",
        };
    }
    if kiri_ok {
        return Cli {
            bin: "kiri".to_string(),
            envs: Vec::new(),
            label: "kiri",
        };
    }
    Cli {
        bin: "docker".to_string(),
        envs: Vec::new(),
        label: "docker",
    }
}

fn fallback_targets(remote: Option<&Target>, primary: &Cli) -> Vec<Cli> {
    if configured_cli().is_some() {
        return Vec::new();
    }
    let mut targets = Vec::new();
    if remote.is_some() {
        if primary.bin == "docker" && primary.envs.is_empty() {
            targets.push(Cli {
                bin: "docker".to_string(),
                envs: vec![("DOCKER_HOST", "unix:///run/kiri/docker.sock".to_string())],
                label: "kiri",
            });
            targets.push(Cli {
                bin: "kiri".to_string(),
                envs: Vec::new(),
                label: "kiri",
            });
        } else if primary.bin == "kiri" {
            targets.push(Cli {
                bin: "docker".to_string(),
                envs: Vec::new(),
                label: "docker",
            });
        }
        return targets;
    }
    if binary_exists("docker") {
        if let Some(socket) = kiri_socket() {
            let candidate = Cli {
                bin: "docker".to_string(),
                envs: vec![("DOCKER_HOST", format!("unix://{socket}"))],
                label: "kiri",
            };
            if candidate.bin != primary.bin || candidate.envs != primary.envs {
                targets.push(candidate);
            }
        }
        let plain = Cli {
            bin: "docker".to_string(),
            envs: Vec::new(),
            label: "docker",
        };
        if plain.bin != primary.bin || plain.envs != primary.envs {
            targets.push(plain);
        }
    }
    if binary_exists("kiri") && primary.bin != "kiri" {
        targets.push(Cli {
            bin: "kiri".to_string(),
            envs: Vec::new(),
            label: "kiri",
        });
    }
    targets
}

fn is_connection_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "cannot connect to the docker daemon",
        "is the docker daemon running",
        "cannot run docker",
        "cannot run kiri",
        "failed to connect",
        "dial unix",
        "docker: not found",
        "kiri: not found",
        "command not found",
        "no docker cli found",
        "open kiri once",
        "no such file or directory",
        "permission denied",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn run_bin(remote: Option<&Target>, cli: &Cli, args: &[&str]) -> Result<String, String> {
    if let Some(target) = remote {
        let mut command = Vec::new();
        if !cli.envs.is_empty() {
            command.push("env".to_string());
            for (key, value) in &cli.envs {
                command.push(format!("{key}={value}"));
            }
        }
        command.push(cli.bin.clone());
        command.extend(args.iter().map(|arg| arg.to_string()));
        let refs: Vec<&str> = command.iter().map(String::as_str).collect();
        return target.run(&refs);
    }
    let mut command = Command::new(&cli.bin);
    for (key, value) in &cli.envs {
        command.env(key, value);
    }
    let output = command
        .args(args)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", cli.bin))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(stderr.trim());
    }
    if output.status.success() {
        Ok(text)
    } else if text.trim().is_empty() {
        Err(format!("{} command failed", cli.bin))
    } else {
        Err(text.trim().to_string())
    }
}

fn run_for_cli(remote: Option<&Target>, args: &[&str]) -> Result<(String, String), String> {
    let primary = primary_cli(remote);
    match run_bin(remote, &primary, args) {
        Ok(output) => Ok((output, primary.label.to_string())),
        Err(error) => {
            if is_connection_error(&error) {
                for candidate in fallback_targets(remote, &primary) {
                    if let Ok(output) = run_bin(remote, &candidate, args) {
                        return Ok((output, candidate.label.to_string()));
                    }
                }
            }
            Err(error)
        }
    }
}

fn run_for(remote: Option<&Target>, args: &[&str]) -> Result<String, String> {
    run_for_cli(remote, args).map(|(output, _)| output)
}

/// When no container CLI is installed at all, talk to Kiri's Docker Engine API
/// over its Unix socket directly. When the `kiri` command is present we try it
/// first and fall back to this API if the wrapper cannot find a Docker CLI.
fn use_kiri_api(remote: Option<&Target>) -> bool {
    remote.is_none()
        && configured_cli().is_none()
        && !binary_exists("docker")
        && !binary_exists("kiri")
        && kiri_api::available()
}

pub fn list() -> Value {
    list_for(None)
}

pub fn list_ssh(target: &Target) -> Value {
    list_for(Some(target))
}

fn list_for(remote: Option<&Target>) -> Value {
    if use_kiri_api(remote) {
        return kiri_api::list();
    }
    match run_for_cli(
        remote,
        &["ps", "-a", "--no-trunc", "--format", "{{json .}}"],
    ) {
        Ok((output, runtime)) => {
            let mut containers = Vec::new();
            for line in output.lines() {
                let Ok(value) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                containers.push(json!({
                    "id": value["ID"],
                    "name": value["Names"],
                    "image": value["Image"],
                    "state": value["State"],
                    "status": value["Status"],
                    "ports": value["Ports"],
                    "created": value["CreatedAt"],
                    "running_for": value["RunningFor"],
                    "command": value["Command"],
                    "networks": value["Networks"],
                    "mounts": value["Mounts"],
                    "labels": value["Labels"],
                    "memory_limit": 0,
                    "cpus": null,
                    "pids_limit": null,
                    "restart_policy": "",
                    "restart_max_retries": 0
                }));
            }
            apply_limits(remote, &mut containers);
            json!({
                "available": true,
                "runtime": runtime,
                "containers": containers,
                "error": ""
            })
        }
        Err(error) => {
            if remote.is_none() && kiri_api::available() && is_connection_error(&error) {
                return kiri_api::list();
            }
            json!({
                "available": false,
                "runtime": primary_cli(remote).label,
                "containers": [],
                "error": error
            })
        }
    }
}

/// Merge current resource limits and restart policy from `inspect` so the
/// update dialog can show what is configured today.
fn apply_limits(remote: Option<&Target>, containers: &mut [Value]) {
    let ids: Vec<String> = containers
        .iter()
        .filter_map(|c| c["id"].as_str().map(str::to_string))
        .filter(|id| valid_target(id))
        .collect();
    if ids.is_empty() {
        return;
    }
    let mut args: Vec<&str> = vec!["inspect", "--format", "{{json .HostConfig}}"];
    args.extend(ids.iter().map(String::as_str));
    let Ok(output) = run_for(remote, &args) else {
        return;
    };
    for (container, line) in containers.iter_mut().zip(output.lines()) {
        let Ok(config) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let memory = config["Memory"].as_u64().unwrap_or(0);
        let nano_cpus = config["NanoCpus"].as_u64().unwrap_or(0);
        let quota = config["CpuQuota"].as_i64().unwrap_or(0);
        let period = config["CpuPeriod"].as_i64().unwrap_or(0);
        let cpus = if nano_cpus > 0 {
            Some(nano_cpus as f64 / 1_000_000_000.0)
        } else if quota > 0 && period > 0 {
            Some(quota as f64 / period as f64)
        } else {
            None
        };
        container["memory_limit"] = json!(memory);
        container["cpus"] = match cpus {
            Some(value) => json!(value),
            None => Value::Null,
        };
        container["pids_limit"] = config["PidsLimit"].clone();
        container["restart_policy"] = json!(config["RestartPolicy"]["Name"].as_str().unwrap_or(""));
        container["restart_max_retries"] = json!(config["RestartPolicy"]["MaximumRetryCount"]
            .as_u64()
            .unwrap_or(0));
    }
}

pub fn action(value: &Value) -> Result<Value, String> {
    action_for(None, value)
}

pub fn action_ssh(target: &Target, value: &Value) -> Result<Value, String> {
    action_for(Some(target), value)
}

fn action_for(remote: Option<&Target>, value: &Value) -> Result<Value, String> {
    if use_kiri_api(remote) {
        return kiri_api::action(value);
    }
    match action_cli(remote, value) {
        Ok(result) => Ok(result),
        Err(error) => {
            if remote.is_none() && kiri_api::available() && is_connection_error(&error) {
                return kiri_api::action(value);
            }
            Err(error)
        }
    }
}

fn action_cli(remote: Option<&Target>, value: &Value) -> Result<Value, String> {
    let id = value["id"].as_str().unwrap_or("").trim();
    let action = value["action"].as_str().unwrap_or("").trim();
    if !valid_target(id) {
        return Err("invalid container id or name".to_string());
    }
    if action == "update" {
        let args = build_update_args(value, id)?;
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let output = run_for(remote, &refs)?;
        return Ok(json!({ "ok": true, "output": output }));
    }
    if !matches!(action, "start" | "stop" | "restart" | "pause" | "unpause") {
        return Err("unsupported docker action".to_string());
    }
    let output = run_for(remote, &[action, id])?;
    Ok(json!({ "ok": true, "output": output }))
}

/// Build a validated `docker update` invocation. Kiri reuses this exact syntax
/// as `kiri update <flags> <container>` to pass through to Docker's update.
fn build_update_args(value: &Value, id: &str) -> Result<Vec<String>, String> {
    let mut args = vec!["update".to_string()];
    let mut changed = false;

    if let Some(memory) = string_field(value, "memory") {
        if !valid_memory(&memory) {
            return Err("invalid memory limit (use e.g. 512m or 1g)".to_string());
        }
        args.push("--memory".to_string());
        args.push(memory);
        changed = true;
    }
    if let Some(cpus) = string_field(value, "cpus") {
        let parsed = cpus
            .parse::<f64>()
            .map_err(|_| "invalid cpus value".to_string())?;
        if !parsed.is_finite() || parsed <= 0.0 || parsed > 1024.0 {
            return Err("cpus must be between 0 and 1024".to_string());
        }
        args.push("--cpus".to_string());
        args.push(format!("{parsed}"));
        changed = true;
    }
    if let Some(pids) = string_field(value, "pids_limit") {
        let parsed = pids
            .parse::<i64>()
            .map_err(|_| "invalid pids limit".to_string())?;
        if parsed == 0 || parsed < -1 {
            return Err("pids limit must be -1 (unlimited) or a positive number".to_string());
        }
        args.push("--pids-limit".to_string());
        args.push(parsed.to_string());
        changed = true;
    }
    if let Some(restart) = string_field(value, "restart") {
        if !valid_restart_policy(&restart) {
            return Err(
                "restart policy must be no, on-failure[:N], always, or unless-stopped".to_string(),
            );
        }
        args.push("--restart".to_string());
        args.push(restart);
        changed = true;
    }

    if !changed {
        return Err("no container update fields provided".to_string());
    }
    args.push(id.to_string());
    Ok(args)
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    let field = value.get(key)?;
    match field {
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

fn valid_memory(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    let mut number = lower.as_str();
    for suffix in ["gib", "mib", "kib", "gb", "mb", "kb", "g", "m", "k", "b"] {
        if let Some(stripped) = lower.strip_suffix(suffix) {
            number = stripped;
            break;
        }
    }
    match number.parse::<f64>() {
        Ok(parsed) => parsed.is_finite() && parsed > 0.0,
        Err(_) => false,
    }
}

fn valid_restart_policy(value: &str) -> bool {
    match value {
        "no" | "always" | "unless-stopped" | "on-failure" => true,
        other => match other.strip_prefix("on-failure:") {
            Some(retries) => !retries.is_empty() && retries.chars().all(|c| c.is_ascii_digit()),
            None => false,
        },
    }
}

pub fn logs(value: &Value) -> Result<Value, String> {
    logs_for(None, value)
}

pub fn logs_ssh(target: &Target, value: &Value) -> Result<Value, String> {
    logs_for(Some(target), value)
}

fn logs_for(remote: Option<&Target>, value: &Value) -> Result<Value, String> {
    if use_kiri_api(remote) {
        return kiri_api::logs(value);
    }
    match logs_cli(remote, value) {
        Ok(result) => Ok(result),
        Err(error) => {
            if remote.is_none() && kiri_api::available() && is_connection_error(&error) {
                return kiri_api::logs(value);
            }
            Err(error)
        }
    }
}

fn logs_cli(remote: Option<&Target>, value: &Value) -> Result<Value, String> {
    let id = value["id"].as_str().unwrap_or("").trim();
    if !valid_target(id) {
        return Err("invalid container id or name".to_string());
    }
    let tail = value["tail"].as_u64().unwrap_or(200).clamp(1, 2000);
    let output = run_for(
        remote,
        &["logs", "--timestamps", "--tail", &tail.to_string(), id],
    )?;
    let truncated = output.len() > 512 * 1024;
    let mut text = output;
    if truncated {
        text.truncate(512 * 1024);
    }
    Ok(json!({ "ok": true, "logs": text, "truncated": truncated }))
}

fn valid_target(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_rejects_bad_values() {
        assert!(build_update_args(&json!({}), "app").is_err());
        assert!(build_update_args(&json!({ "memory": "512m" }), "app").is_ok());
        assert!(build_update_args(&json!({ "memory": "-5m" }), "app").is_err());
        assert!(build_update_args(&json!({ "memory": "lots" }), "app").is_err());
        assert!(build_update_args(&json!({ "cpus": "1.5" }), "app").is_ok());
        assert!(build_update_args(&json!({ "cpus": "0" }), "app").is_err());
        assert!(build_update_args(&json!({ "pids_limit": "-1" }), "app").is_ok());
        assert!(build_update_args(&json!({ "pids_limit": "0" }), "app").is_err());
        assert!(build_update_args(&json!({ "restart": "always" }), "app").is_ok());
        assert!(build_update_args(&json!({ "restart": "often" }), "app").is_err());
    }

    #[test]
    fn update_arguments_keep_flag_order() {
        let args = build_update_args(
            &json!({ "memory": "1g", "cpus": "2", "pids_limit": "512", "restart": "on-failure:3" }),
            "web",
        )
        .unwrap();
        assert_eq!(
            args,
            vec![
                "update",
                "--memory",
                "1g",
                "--cpus",
                "2",
                "--pids-limit",
                "512",
                "--restart",
                "on-failure:3",
                "web"
            ]
        );
    }
}
