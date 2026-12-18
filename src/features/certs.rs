use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const PROVIDERS: &[&str] = &[
    "cloudflare",
    "digitalocean",
    "hetzner",
    "duckdns",
    "linode",
    "gandi",
    "namecheap",
    "google",
    "route53",
];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DnsConfig {
    pub id: String,
    pub name: String,
    pub provider: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub access_key: String,
    #[serde(default)]
    pub secret_key: String,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub project: String,
}

impl DnsConfig {
    fn new() -> Self {
        Self {
            id: new_id(),
            ..Default::default()
        }
    }

    /// Hide credentials from list responses. The issue endpoint resolves them
    /// on the server from the stored id.
    pub fn public_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "provider": self.provider,
            "email": self.email,
            "username": self.username,
            "region": self.region,
            "project": self.project,
            "has_token": !self.token.is_empty(),
            "has_api_key": !self.api_key.is_empty(),
            "has_secret": !self.secret_key.is_empty()
        })
    }
}

fn config_path() -> PathBuf {
    std::env::var("PINGORA_DNS_CONFIG_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/pingora-proxy/dns-configs.json"))
}

pub fn load() -> Vec<DnsConfig> {
    let Ok(text) = std::fs::read_to_string(config_path()) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save(configs: &[DnsConfig]) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
    }
    let tmp = path.with_extension(format!("json.tmp-{}", new_id()));
    let body =
        serde_json::to_vec_pretty(configs).map_err(|e| format!("encode dns configs: {e}"))?;
    std::fs::write(&tmp, &body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("save {}: {e}", path.display()))?;
    Ok(())
}

pub fn list_public() -> Vec<Value> {
    load().iter().map(DnsConfig::public_json).collect()
}

pub fn find(id: &str) -> Result<DnsConfig, String> {
    load()
        .into_iter()
        .find(|config| config.id == id)
        .ok_or_else(|| "DNS configuration not found".to_string())
}

pub fn remove(id: &str) -> Result<(), String> {
    let mut configs = load();
    let before = configs.len();
    configs.retain(|config| config.id != id);
    if configs.len() == before {
        return Err("DNS configuration not found".to_string());
    }
    save(&configs)
}

/// Create or update a saved DNS configuration. On update, omitted secret
/// fields keep their previously stored value so the UI never needs to echo
/// tokens back.
pub fn upsert(value: &Value) -> Result<Value, String> {
    let mut configs = load();
    let id = value["id"].as_str().unwrap_or("").trim();
    let existing = if id.is_empty() {
        None
    } else {
        configs.iter().position(|config| config.id == id)
    };
    let mut config = match existing {
        Some(index) => configs[index].clone(),
        None => DnsConfig::new(),
    };
    apply_fields(&mut config, value, true);
    normalize_and_validate(&mut config)?;
    match existing {
        Some(index) => configs[index] = config.clone(),
        None => configs.push(config.clone()),
    }
    save(&configs)?;
    Ok(config.public_json())
}

/// Build an unsaved configuration from the legacy inline fields sent by older
/// clients (`dns_provider`, `dns_token`, and optional credential fields).
pub fn from_legacy(value: &Value) -> Result<DnsConfig, String> {
    let mut config = DnsConfig::new();
    config.provider = value["dns_provider"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();
    config.token = value["dns_token"].as_str().unwrap_or("").trim().to_string();
    if let Some(email) = value["dns_email"].as_str() {
        config.email = email.trim().to_string();
    }
    if let Some(api_key) = value["dns_api_key"].as_str() {
        config.api_key = api_key.trim().to_string();
    }
    normalize_and_validate(&mut config)?;
    Ok(config)
}

fn apply_fields(config: &mut DnsConfig, value: &Value, keep_missing: bool) {
    if let Some(name) = value["name"].as_str() {
        let name = name.trim();
        if !name.is_empty() {
            config.name = name.to_string();
        }
    }
    if let Some(provider) = value["provider"].as_str() {
        let provider = provider.trim().to_ascii_lowercase();
        if !provider.is_empty() {
            config.provider = provider;
        }
    }
    let fields = [
        ("token", &mut config.token),
        ("email", &mut config.email),
        ("api_key", &mut config.api_key),
        ("username", &mut config.username),
        ("access_key", &mut config.access_key),
        ("secret_key", &mut config.secret_key),
        ("region", &mut config.region),
        ("project", &mut config.project),
    ];
    for (key, slot) in fields {
        if let Some(raw) = value[key].as_str() {
            let raw = raw.trim();
            if raw.is_empty() && keep_missing {
                continue;
            }
            *slot = raw.to_string();
        }
    }
}

fn normalize_and_validate(config: &mut DnsConfig) -> Result<(), String> {
    config.provider = config.provider.trim().to_ascii_lowercase();
    if !PROVIDERS.contains(&config.provider.as_str()) {
        return Err(format!("unsupported DNS provider: {}", config.provider));
    }
    for value in [
        &config.token,
        &config.email,
        &config.api_key,
        &config.username,
        &config.access_key,
        &config.secret_key,
        &config.region,
        &config.project,
    ] {
        if value.contains('\n') || value.contains('\r') {
            return Err("DNS credential fields cannot contain newlines".to_string());
        }
    }
    if config.name.is_empty() {
        config.name = format!("{} {}", provider_label(&config.provider), config.id);
    }
    match config.provider.as_str() {
        "cloudflare" => {
            let token_ok = !config.token.is_empty();
            let key_ok = !config.email.is_empty() && !config.api_key.is_empty();
            if !token_ok && !key_ok {
                return Err(
                    "Cloudflare needs an API token or email plus global API key".to_string()
                );
            }
        }
        "namecheap" => {
            if config.username.is_empty() || config.token.is_empty() {
                return Err("Namecheap needs a username and API key".to_string());
            }
        }
        "google" => {
            if config.token.is_empty() {
                return Err(
                    "Google Cloud DNS needs a service account JSON key in the token field"
                        .to_string(),
                );
            }
        }
        "route53" => {
            if config.access_key.is_empty() || config.secret_key.is_empty() {
                return Err("Route 53 needs an access key id and secret access key".to_string());
            }
        }
        _ => {
            if config.token.is_empty() {
                return Err(format!(
                    "{} needs an API token",
                    provider_label(&config.provider)
                ));
            }
        }
    }
    Ok(())
}

fn provider_label(provider: &str) -> &'static str {
    match provider {
        "cloudflare" => "Cloudflare",
        "digitalocean" => "DigitalOcean",
        "hetzner" => "Hetzner",
        "duckdns" => "DuckDNS",
        "linode" => "Linode",
        "gandi" => "Gandi",
        "namecheap" => "Namecheap",
        "google" => "Google Cloud DNS",
        "route53" => "Route 53",
        _ => "DNS",
    }
}

fn new_id() -> String {
    let mut bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub struct DnsPlan {
    pub args: Vec<String>,
    pub envs: Vec<(String, String)>,
    pub files: Vec<PathBuf>,
}

impl DnsPlan {
    pub fn cleanup(&self) {
        for file in &self.files {
            let _ = std::fs::remove_file(file);
        }
    }
}

fn write_secret_file(extension: &str, body: &str) -> Result<PathBuf, String> {
    let path = std::env::temp_dir().join(format!("pingora-dns-{}.{extension}", new_id()));
    std::fs::write(&path, body).map_err(|e| format!("write DNS credentials: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Build certbot arguments and any credentials files for DNS-01 validation.
/// Credential files are written with 0600 permissions and listed in `files`
/// so the caller can remove them after certbot exits.
pub fn plan_dns(config: &DnsConfig, domain: &str, email: &str) -> Result<DnsPlan, String> {
    let mut validated = config.clone();
    normalize_and_validate(&mut validated)?;
    let mut args = vec!["certonly".to_string()];
    let mut envs = Vec::new();
    let mut files = Vec::new();
    let provider = validated.provider.as_str();

    match provider {
        "cloudflare" => {
            let body = if !validated.token.is_empty() {
                format!("dns_cloudflare_api_token = {}\n", validated.token)
            } else {
                format!(
                    "dns_cloudflare_email = {}\ndns_cloudflare_api_key = {}\n",
                    validated.email, validated.api_key
                )
            };
            let path = write_secret_file("ini", &body)?;
            args.push("--dns-cloudflare".to_string());
            args.push("--dns-cloudflare-credentials".to_string());
            args.push(path.to_string_lossy().to_string());
            files.push(path);
        }
        "digitalocean" => {
            push_ini_provider(
                &mut args,
                &mut files,
                "digitalocean",
                format!("dns_digitalocean_token = {}\n", validated.token),
            )?;
        }
        "hetzner" => {
            push_ini_provider(
                &mut args,
                &mut files,
                "hetzner",
                format!("dns_hetzner_api_token = {}\n", validated.token),
            )?;
        }
        "duckdns" => {
            push_ini_provider(
                &mut args,
                &mut files,
                "duckdns",
                format!("dns_duckdns_token = {}\n", validated.token),
            )?;
        }
        "linode" => {
            push_ini_provider(
                &mut args,
                &mut files,
                "linode",
                format!("dns_linode_key = {}\n", validated.token),
            )?;
        }
        "gandi" => {
            push_ini_provider(
                &mut args,
                &mut files,
                "gandi",
                format!("dns_gandi_token = {}\n", validated.token),
            )?;
        }
        "namecheap" => {
            push_ini_provider(
                &mut args,
                &mut files,
                "namecheap",
                format!(
                    "dns_namecheap_username = {}\ndns_namecheap_api_key = {}\n",
                    validated.username, validated.token
                ),
            )?;
        }
        "google" => {
            if serde_json::from_str::<Value>(&validated.token).is_err() {
                return Err("Google credentials must be valid service account JSON".to_string());
            }
            let path = write_secret_file("json", &validated.token)?;
            args.push("--dns-google".to_string());
            args.push("--dns-google-credentials".to_string());
            args.push(path.to_string_lossy().to_string());
            if !validated.project.is_empty() {
                args.push("--dns-google-project".to_string());
                args.push(validated.project.clone());
            }
            files.push(path);
        }
        "route53" => {
            args.push("--dns-route53".to_string());
            envs.push((
                "AWS_ACCESS_KEY_ID".to_string(),
                validated.access_key.clone(),
            ));
            envs.push((
                "AWS_SECRET_ACCESS_KEY".to_string(),
                validated.secret_key.clone(),
            ));
            let region = if validated.region.is_empty() {
                "us-east-1"
            } else {
                validated.region.as_str()
            };
            envs.push(("AWS_DEFAULT_REGION".to_string(), region.to_string()));
        }
        _ => return Err("unsupported DNS provider".to_string()),
    }

    args.push("-d".to_string());
    args.push(domain.to_string());
    args.push("-m".to_string());
    args.push(email.to_string());
    args.push("--agree-tos".to_string());
    args.push("--non-interactive".to_string());
    Ok(DnsPlan { args, envs, files })
}

fn push_ini_provider(
    args: &mut Vec<String>,
    files: &mut Vec<PathBuf>,
    provider: &str,
    body: String,
) -> Result<(), String> {
    let path = write_secret_file("ini", &body)?;
    args.push(format!("--dns-{provider}"));
    args.push(format!("--dns-{provider}-credentials"));
    args.push(path.to_string_lossy().to_string());
    files.push(path);
    Ok(())
}

pub fn issue_certificate(
    domain: &str,
    email: &str,
    method: &str,
    dns: Option<&DnsConfig>,
    webroot: &str,
) -> Result<(), String> {
    let method = match method.trim() {
        "" | "auto" => {
            if domain.contains('*') {
                "dns"
            } else {
                "webroot"
            }
        }
        other => other,
    };
    let plan = match method {
        "webroot" => DnsPlan {
            args: vec![
                "certonly".to_string(),
                "--webroot".to_string(),
                "-w".to_string(),
                webroot.to_string(),
                "-d".to_string(),
                domain.to_string(),
                "-m".to_string(),
                email.to_string(),
                "--agree-tos".to_string(),
                "--non-interactive".to_string(),
            ],
            envs: Vec::new(),
            files: Vec::new(),
        },
        "standalone" => DnsPlan {
            args: vec![
                "certonly".to_string(),
                "--standalone".to_string(),
                "-d".to_string(),
                domain.to_string(),
                "-m".to_string(),
                email.to_string(),
                "--agree-tos".to_string(),
                "--non-interactive".to_string(),
            ],
            envs: Vec::new(),
            files: Vec::new(),
        },
        "dns" => {
            let config = dns.ok_or_else(|| {
                if domain.contains('*') {
                    "wildcard certificates require a DNS configuration".to_string()
                } else {
                    "DNS method requires a DNS configuration".to_string()
                }
            })?;
            plan_dns(config, domain, email)?
        }
        other => return Err(format!("unsupported validation method: {other}")),
    };

    if method == "webroot" && domain.contains('*') {
        plan.cleanup();
        return Err("wildcard certificates require the dns method".to_string());
    }
    if method == "webroot" {
        let _ = std::fs::create_dir_all(format!("{webroot}/.well-known/acme-challenge"));
    }

    let mut command = Command::new("certbot");
    command.args(&plan.args);
    for (key, value) in &plan.envs {
        command.env(key, value);
    }
    let output = command.output();
    plan.cleanup();
    match output {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if text.is_empty() {
                text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            }
            if text.len() > 2000 {
                text.truncate(2000);
            }
            if text.is_empty() {
                Err("certbot failed".to_string())
            } else {
                Err(text)
            }
        }
        Err(error) => Err(format!("cannot run certbot: {error}")),
    }
}

/// Normalize a certbot domain into the `/etc/letsencrypt/live/<name>` folder.
pub fn live_name(domain: &str) -> String {
    domain.trim().trim_start_matches("*.").to_string()
}

pub fn valid_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 255
        && domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '*'))
}

pub fn cert_paths(domain: &str) -> (String, String) {
    let clean = live_name(domain);
    (
        Path::new("/etc/letsencrypt/live")
            .join(&clean)
            .join("fullchain.pem")
            .to_string_lossy()
            .to_string(),
        Path::new("/etc/letsencrypt/live")
            .join(&clean)
            .join("privkey.pem")
            .to_string_lossy()
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(provider: &str) -> DnsConfig {
        DnsConfig {
            id: "test".to_string(),
            name: "test".to_string(),
            provider: provider.to_string(),
            token: "tok".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn cloudflare_plan_uses_token_file_and_removes_it() {
        let plan = plan_dns(&config("cloudflare"), "*.example.com", "a@example.com").unwrap();
        assert!(plan.args.contains(&"--dns-cloudflare".to_string()));
        assert_eq!(plan.files.len(), 1);
        let body = std::fs::read_to_string(&plan.files[0]).unwrap();
        assert!(body.contains("dns_cloudflare_api_token = tok"));
        plan.cleanup();
        assert!(!plan.files[0].exists());
    }

    #[test]
    fn cloudflare_accepts_global_key_pair() {
        let mut cfg = DnsConfig {
            provider: "cloudflare".to_string(),
            email: "a@example.com".to_string(),
            api_key: "key".to_string(),
            ..Default::default()
        };
        assert!(normalize_and_validate(&mut cfg).is_ok());
        let plan = plan_dns(&cfg, "*.example.com", "a@example.com").unwrap();
        let body = std::fs::read_to_string(&plan.files[0]).unwrap();
        assert!(body.contains("dns_cloudflare_email = a@example.com"));
        plan.cleanup();
    }

    #[test]
    fn route53_uses_environment_credentials() {
        let plan = plan_dns(
            &DnsConfig {
                provider: "route53".to_string(),
                access_key: "AKIA".to_string(),
                secret_key: "secret".to_string(),
                region: "ap-southeast-1".to_string(),
                ..Default::default()
            },
            "*.example.com",
            "a@example.com",
        )
        .unwrap();
        assert!(plan.args.contains(&"--dns-route53".to_string()));
        assert!(plan
            .envs
            .contains(&("AWS_ACCESS_KEY_ID".to_string(), "AKIA".to_string())));
        assert!(plan.envs.contains(&(
            "AWS_DEFAULT_REGION".to_string(),
            "ap-southeast-1".to_string()
        )));
        assert!(plan.files.is_empty());
    }

    #[test]
    fn rejects_unknown_provider_and_missing_token() {
        assert!(normalize_and_validate(&mut config("unknown")).is_err());
        let mut missing = config("digitalocean");
        missing.token.clear();
        assert!(normalize_and_validate(&mut missing).is_err());
    }

    #[test]
    fn namecheap_and_google_validation() {
        let mut nc = DnsConfig {
            provider: "namecheap".to_string(),
            username: "user".to_string(),
            token: "key".to_string(),
            ..Default::default()
        };
        assert!(normalize_and_validate(&mut nc).is_ok());
        let mut google = DnsConfig {
            provider: "google".to_string(),
            token: "not json".to_string(),
            ..Default::default()
        };
        assert!(normalize_and_validate(&mut google).is_ok());
        assert!(plan_dns(&google, "*.example.com", "a@example.com").is_err());
    }
}
