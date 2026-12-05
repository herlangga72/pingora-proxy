#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

mod admin;
mod cli;
mod compress;
mod config;
mod docker;
mod enroll;
mod nginx_import;
mod node_manage;
mod nodes;
mod obs;
mod proxy;
mod ssh;
mod store;
mod tasks;
mod terminal;
mod wireguard;

use pingora::listeners::tls::TlsSettings;
use pingora::prelude::*;
use pingora::proxy::http_proxy_service;
use std::path::PathBuf;

fn main() {
    if let Some(arg) = std::env::args().nth(1) {
        if matches!(arg.as_str(), "install" | "setup" | "configure") {
            cli::run_tui_setup();
            return;
        }
    }

    // Pingora logs through the `log` crate; without a logger initialized all
    // startup/shutdown diagnostics are silently dropped.
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    tasks::spawn_clickhouse_stream_proxy();
    tasks::spawn_cert_renewal_watcher();

    let routes_path = std::env::var("ROUTES_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/pingora-proxy/routes.json"));

    let mut my_server = Server::new(None).unwrap();
    // Pingora's default grace period is 300s, which makes systemd restarts
    // look hung even when there are no active connections. 30s still lets a
    // normal in-flight transfer drain while keeping restarts responsive.
    let grace_period_seconds = std::env::var("GRACE_PERIOD_SECONDS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(30);
    if let Some(conf) = std::sync::Arc::get_mut(&mut my_server.configuration) {
        conf.grace_period_seconds = Some(grace_period_seconds);
        conf.graceful_shutdown_timeout_seconds = Some(5);
    } else {
        log::warn!("could not adjust graceful shutdown timeout; using Pingora defaults");
    }

    my_server.bootstrap();

    let listen_http = std::env::var("LISTEN_HTTP").unwrap_or_else(|_| "0.0.0.0:80".to_string());
    let listen_https = std::env::var("LISTEN_HTTPS").unwrap_or_else(|_| "0.0.0.0:443".to_string());
    let tls_enabled = !listen_https.is_empty()
        && std::env::var("TLS_ENABLED")
            .map(|v| !matches!(v.as_str(), "0" | "false" | "no"))
            .unwrap_or(true);
    let https_port = if tls_enabled {
        listen_https
            .rsplit(':')
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(443)
    } else {
        0
    };

    let mut svc = http_proxy_service(
        &my_server.configuration,
        proxy::BastionProxy::new(routes_path, https_port),
    );
    if !listen_http.is_empty() {
        svc.add_tcp(&listen_http);
    }

    if tls_enabled {
        let cert_path = std::env::var("TLS_CERT")
            .unwrap_or_else(|_| "/etc/letsencrypt/live/example.com/fullchain.pem".to_string());
        let key_path = std::env::var("TLS_KEY")
            .unwrap_or_else(|_| "/etc/letsencrypt/live/example.com/privkey.pem".to_string());

        let mut tls_settings =
            TlsSettings::intermediate(&cert_path, &key_path).expect("load TLS cert/key");
        tls_settings.enable_h2();
        svc.add_tls_with_settings(&listen_https, None, tls_settings);
    }

    my_server.add_service(svc);
    my_server.run_forever();
}
