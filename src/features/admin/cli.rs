use dialoguer::{theme::ColorfulTheme, Confirm, Input, Password, Select};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const ENV_DIR: &str = "/etc/pingora-proxy";
const ENV_FILE: &str = "/etc/pingora-proxy/pingora-proxy.env";
const BIN_PATH: &str = "/usr/local/bin/pingora-proxy";
const SERVICE_PATH: &str = "/etc/systemd/system/pingora-proxy.service";
const SYSCTL_PATH: &str = "/etc/sysctl.d/99-pingora.conf";

const SYSCTL_CONF: &str = include_str!("../../../deploy/99-pingora.conf");

fn load_existing_env() -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Ok(content) = fs::read_to_string(ENV_FILE) {
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('=') {
                map.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
    }
    map
}

pub fn run_tui_setup() {
    let theme = ColorfulTheme::default();
    let existing = load_existing_env();

    println!("\n=== Pingora Proxy Interactive Setup ===\n");

    let primary_domain: String = Input::with_theme(&theme)
        .with_prompt("Primary Domain (for TLS cert, e.g. example.com)")
        .default(
            existing
                .get("PRIMARY_DOMAIN")
                .cloned()
                .unwrap_or_else(|| "example.com".to_string()),
        )
        .interact_text()
        .unwrap();

    let admin_host: String = Input::with_theme(&theme)
        .with_prompt("Admin Web UI Hostname")
        .default(
            existing
                .get("ADMIN_HOST")
                .cloned()
                .unwrap_or_else(|| format!("proxy-admin.{}", primary_domain)),
        )
        .interact_text()
        .unwrap();

    let routes_file: String = Input::with_theme(&theme)
        .with_prompt("Routes JSON File Path")
        .default(
            existing
                .get("ROUTES_FILE")
                .cloned()
                .unwrap_or_else(|| "/etc/pingora-proxy/routes.json".to_string()),
        )
        .interact_text()
        .unwrap();

    let client_id: String = Input::with_theme(&theme)
        .with_prompt("Google OAuth Client ID")
        .default(
            existing
                .get("GOOGLE_CLIENT_ID")
                .cloned()
                .unwrap_or_default(),
        )
        .allow_empty(true)
        .interact_text()
        .unwrap();

    let existing_secret = existing
        .get("GOOGLE_CLIENT_SECRET")
        .cloned()
        .unwrap_or_default();
    let client_secret: String = if existing_secret.is_empty() {
        Password::with_theme(&theme)
            .with_prompt("Google OAuth Client Secret")
            .allow_empty_password(true)
            .interact()
            .unwrap()
    } else {
        let keep = Confirm::with_theme(&theme)
            .with_prompt("Keep existing Google OAuth Client Secret?")
            .default(true)
            .interact()
            .unwrap();
        if keep {
            existing_secret
        } else {
            Password::with_theme(&theme)
                .with_prompt("New Google OAuth Client Secret")
                .allow_empty_password(true)
                .interact()
                .unwrap()
        }
    };

    let allowed_emails: String = Input::with_theme(&theme)
        .with_prompt("Allowed Google Emails (comma-separated)")
        .default(existing.get("ALLOWED_EMAILS").cloned().unwrap_or_default())
        .allow_empty(true)
        .interact_text()
        .unwrap();

    let mut session_secret: String = Input::with_theme(&theme)
        .with_prompt("Session Secret (leave blank to auto-generate)")
        .default(existing.get("SESSION_SECRET").cloned().unwrap_or_default())
        .allow_empty(true)
        .interact_text()
        .unwrap();

    if session_secret.trim().is_empty() {
        let out = Command::new("openssl")
            .args(["rand", "-hex", "32"])
            .output();
        session_secret = match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
            _ => "change-me-to-a-random-32-byte-secret!".to_string(),
        };
    }

    // Validate env & OAuth before applying
    println!("\nValidating configuration...");
    let mut warnings = Vec::new();
    if admin_host.trim().is_empty() || !admin_host.contains('.') {
        warnings
            .push("ADMIN_HOST looks invalid (expected a domain like proxy-admin.example.com)");
    }
    if client_id.trim().is_empty() || !client_id.ends_with(".apps.googleusercontent.com") {
        warnings.push("GOOGLE_CLIENT_ID is empty or does not end with .apps.googleusercontent.com");
    }
    if client_secret.trim().is_empty() {
        warnings.push("GOOGLE_CLIENT_SECRET is empty");
    }
    if allowed_emails.trim().is_empty()
        || allowed_emails.split(',').any(|e| !e.trim().contains('@'))
    {
        warnings.push("ALLOWED_EMAILS is empty or contains an invalid email");
    }
    if session_secret.len() < 32 {
        warnings.push("SESSION_SECRET is shorter than 32 characters");
    }
    let cert_mode = Select::with_theme(&theme)
        .with_prompt("TLS Certificate Mode")
        .items(&[
            "Wildcard / Single Cert (one cert for *.domain + domain)",
            "Separate Certs per Domain (multi-cert via /etc/pingora-proxy/certs.json)",
        ])
        .default(0)
        .interact()
        .unwrap();

    let default_cert = format!("/etc/letsencrypt/live/{}/fullchain.pem", primary_domain);
    let default_key = format!("/etc/letsencrypt/live/{}/privkey.pem", primary_domain);
    let cert_path = existing.get("TLS_CERT").cloned().unwrap_or(default_cert);
    let key_path = existing.get("TLS_KEY").cloned().unwrap_or(default_key);

    if cert_mode == 1 {
        let mut certs: Vec<crate::core::config::CertEntry> = Vec::new();
        loop {
            let pattern: String = Input::with_theme(&theme)
                .with_prompt(
                    "Cert domain pattern (e.g. app.example.com or *.example.com, blank to finish)",
                )
                .allow_empty(true)
                .interact_text()
                .unwrap();
            if pattern.trim().is_empty() {
                break;
            }
            let clean = pattern.trim().trim_start_matches("*.").to_string();
            let c_path: String = Input::with_theme(&theme)
                .with_prompt("  Cert path")
                .default(format!("/etc/letsencrypt/live/{}/fullchain.pem", clean))
                .interact_text()
                .unwrap();
            let k_path: String = Input::with_theme(&theme)
                .with_prompt("  Key path")
                .default(format!("/etc/letsencrypt/live/{}/privkey.pem", clean))
                .interact_text()
                .unwrap();
            certs.push(crate::core::config::CertEntry {
                pattern: pattern.trim().to_string(),
                cert_path: c_path,
                key_path: k_path,
            });
        }
        if !certs.is_empty() {
            fs::create_dir_all(ENV_DIR).ok();
            let json = serde_json::to_string_pretty(&certs).unwrap();
            fs::write("/etc/pingora-proxy/certs.json", json).expect("write certs.json");
            println!(
                "  [OK] Saved {} cert entries -> /etc/pingora-proxy/certs.json",
                certs.len()
            );
        }
    }

    if !Path::new(&cert_path).exists() {
        if Confirm::with_theme(&theme)
            .with_prompt(format!(
                "TLS cert ({}) not found. Obtain via certbot?",
                cert_path
            ))
            .default(true)
            .interact()
            .unwrap()
        {
            let email = allowed_emails
                .split(',')
                .next()
                .map(|s| s.trim())
                .filter(|s| s.contains('@'))
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("admin@{}", primary_domain));
            let _ = Command::new("systemctl").args(["stop", "nginx"]).status();
            let ok = Command::new("certbot")
                .args([
                    "certonly",
                    "--standalone",
                    "-d",
                    &primary_domain,
                    "-d",
                    &admin_host,
                    "--non-interactive",
                    "--agree-tos",
                    "-m",
                    &email,
                ])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                println!("  [OK] Obtained Let's Encrypt certificate");
            } else {
                warnings.push("certbot failed to obtain TLS certificate");
            }
        } else {
            warnings.push("TLS certificate not found");
        }
    }

    let oauth_reachable = Command::new("curl")
        .args([
            "-sf",
            "--max-time",
            "5",
            "https://accounts.google.com/.well-known/openid-configuration",
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if oauth_reachable {
        println!("  [OK] Google OAuth endpoint reachable");
    } else {
        warnings
            .push("Could not reach https://accounts.google.com/.well-known/openid-configuration");
    }

    if warnings.is_empty() {
        println!("  [OK] All environment & TLS checks passed");
    } else {
        println!("  [WARN] Configuration issues detected:");
        for w in &warnings {
            println!("    - {}", w);
        }
        if !Confirm::with_theme(&theme)
            .with_prompt("Continue anyway?")
            .default(false)
            .interact()
            .unwrap()
        {
            println!("Aborted. Re-run `pingora-proxy configure` to fix.");
            std::process::exit(1);
        }
    }

    // 1. Copy self to /usr/local/bin/pingora-proxy
    if let Ok(exe) = std::env::current_exe() {
        if exe != Path::new(BIN_PATH) {
            if let Err(e) = fs::copy(&exe, BIN_PATH) {
                eprintln!(
                    "Failed to copy binary to {}: {} (run with sudo)",
                    BIN_PATH, e
                );
                std::process::exit(1);
            }
            let _ = fs::set_permissions(BIN_PATH, fs::Permissions::from_mode(0o755));
            println!("Installed binary -> {}", BIN_PATH);
        }
    }

    // 2. Write /etc/pingora-proxy/pingora-proxy.env
    fs::create_dir_all(ENV_DIR).expect("create /etc/pingora-proxy");
    let env_content = format!(
        "PRIMARY_DOMAIN={}\nADMIN_HOST={}\nROUTES_FILE={}\nTLS_CERT={}\nTLS_KEY={}\nGOOGLE_CLIENT_ID={}\nGOOGLE_CLIENT_SECRET={}\nALLOWED_EMAILS={}\nSESSION_SECRET={}\n",
        primary_domain, admin_host, routes_file, cert_path, key_path, client_id, client_secret, allowed_emails, session_secret
    );
    fs::write(ENV_FILE, env_content).expect("write env file");
    let _ = fs::set_permissions(ENV_FILE, fs::Permissions::from_mode(0o600));
    println!("Saved config -> {}", ENV_FILE);

    // 2b. Optionally import routes from existing Nginx configuration
    let nginx_dump = crate::features::proxy::nginx_import::try_nginx_dump();
    let nginx_files = if nginx_dump.is_none() {
        crate::features::proxy::nginx_import::discover_nginx_files()
    } else {
        Vec::new()
    };

    if nginx_dump.is_some() || !nginx_files.is_empty() {
        if nginx_dump.is_some() {
            println!("\nDetected compiled Nginx configuration via `nginx -T`.");
        } else {
            println!("\nDetected {} Nginx config file(s).", nginx_files.len());
        }
        if Confirm::with_theme(&theme)
            .with_prompt("Import routes from existing Nginx configuration?")
            .default(true)
            .interact()
            .unwrap()
        {
            let imported = if let Some(ref dump) = nginx_dump {
                crate::features::proxy::nginx_import::parse_nginx_dump(dump)
            } else {
                crate::features::proxy::nginx_import::parse_nginx_files(&nginx_files)
            };
            if imported.is_empty() {
                println!("  No proxy_pass routes found in Nginx configs.");
            } else {
                let routes_path = Path::new(&routes_file);
                let mut existing_routes: rustc_hash::FxHashMap<
                    String,
                    crate::core::config::UpstreamConfig,
                > = fs::read_to_string(routes_path)
                    .ok()
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default();

                let mut added = 0usize;
                for (host, cfg) in imported {
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        existing_routes.entry(host)
                    {
                        println!("  + {} -> {} (tls={})", e.key(), cfg.addr, cfg.tls);
                        e.insert(cfg);
                        added += 1;
                    }
                }

                if added > 0 {
                    if let Some(parent) = routes_path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let json =
                        serde_json::to_string_pretty(&existing_routes).expect("serialize routes");
                    fs::write(routes_path, json).expect("write routes file");
                    println!("Imported {} route(s) -> {}", added, routes_file);
                } else {
                    println!(
                        "  All discovered Nginx routes already exist in {}",
                        routes_file
                    );
                }
            }
        }
    }

    // 3. Write sysctl & apply
    fs::write(SYSCTL_PATH, SYSCTL_CONF).expect("write sysctl");
    let _ = Command::new("sysctl").arg("--system").status();
    println!("Applied sysctl -> {}", SYSCTL_PATH);

    // 4. Write systemd service
    let service_content = format!(
        "[Unit]\nDescription=Pingora Reverse Proxy\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nType=simple\nEnvironmentFile={}\nEnvironment=\"MALLOC_CONF=dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:1,background_thread:false\"\nExecStart={}\nRestart=always\nRestartSec=2\nLimitNOFILE=65536\nNice=-10\nMemoryHigh=256M\nMemoryMax=340M\n\n[Install]\nWantedBy=multi-user.target\n",
        ENV_FILE, BIN_PATH
    );
    fs::write(SERVICE_PATH, service_content).expect("write systemd service");
    let _ = Command::new("systemctl").arg("daemon-reload").status();
    println!("Updated systemd -> {}", SERVICE_PATH);

    if Confirm::with_theme(&theme)
        .with_prompt("Enable and (re)start pingora-proxy service now?")
        .default(true)
        .interact()
        .unwrap()
    {
        let _ = Command::new("systemctl")
            .args(["disable", "--now", "nginx"])
            .status();
        let _ = Command::new("systemctl")
            .args(["enable", "--now", "pingora-proxy"])
            .status();
        let _ = Command::new("systemctl")
            .args(["restart", "pingora-proxy"])
            .status();
        println!("pingora-proxy is now active!");
    }
}
