use crate::features::nodes::ssh::Target;
use serde_json::{json, Value};
use std::process::Command;

fn run_for(remote: Option<&Target>, args: &[&str]) -> Result<String, String> {
    if let Some(target) = remote {
        let mut command = vec!["docker"];
        command.extend_from_slice(args);
        return target.run(&command);
    }
    let output = Command::new("docker")
        .args(args)
        .output()
        .map_err(|e| format!("cannot run docker: {e}"))?;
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
        Err("docker command failed".to_string())
    } else {
        Err(text.trim().to_string())
    }
}

pub fn list() -> Value {
    list_for(None)
}

pub fn list_ssh(target: &Target) -> Value {
    list_for(Some(target))
}

fn list_for(remote: Option<&Target>) -> Value {
    match run_for(
        remote,
        &["ps", "-a", "--no-trunc", "--format", "{{json .}}"],
    ) {
        Ok(output) => {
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
                    "labels": value["Labels"]
                }));
            }
            json!({ "available": true, "containers": containers, "error": "" })
        }
        Err(error) => json!({ "available": false, "containers": [], "error": error }),
    }
}

pub fn action(value: &Value) -> Result<Value, String> {
    action_for(None, value)
}

pub fn action_ssh(target: &Target, value: &Value) -> Result<Value, String> {
    action_for(Some(target), value)
}

fn action_for(remote: Option<&Target>, value: &Value) -> Result<Value, String> {
    let id = value["id"].as_str().unwrap_or("").trim();
    let action = value["action"].as_str().unwrap_or("").trim();
    if !valid_target(id) {
        return Err("invalid container id or name".to_string());
    }
    if !matches!(action, "start" | "stop" | "restart" | "pause" | "unpause") {
        return Err("unsupported docker action".to_string());
    }
    let output = run_for(remote, &[action, id])?;
    Ok(json!({ "ok": true, "output": output }))
}

pub fn logs(value: &Value) -> Result<Value, String> {
    logs_for(None, value)
}

pub fn logs_ssh(target: &Target, value: &Value) -> Result<Value, String> {
    logs_for(Some(target), value)
}

fn logs_for(remote: Option<&Target>, value: &Value) -> Result<Value, String> {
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
