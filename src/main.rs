#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

mod core;
mod features;

use pingora::listeners::tls::TlsSettings;
use pingora::prelude::*;
use pingora::proxy::http_proxy_service;
use std::path::PathBuf;

fn main() {
    if let Some(arg) = std::env::args().nth(1) {
        if matches!(arg.as_str(), "install" | "setup" | "configure") {
            features::admin::cli::run_tui_setup();
            return;
        }
    }

    // Pingora logs through the `log` crate; without a logger initialized all
    // startup/shutdown diagnostics are silently dropped.
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    features::proxy::tasks::spawn_clickhouse_stream_proxy();
    features::proxy::tasks::spawn_cert_renewal_watcher();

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
        features::proxy::service::BastionProxy::new(routes_path, https_port),
    );
    let tfo_backlog = std::env::var("TFO_BACKLOG")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1024);
    if !listen_http.is_empty() {
        let mut sock_opts = pingora::listeners::TcpSocketOptions::default();
        if tfo_backlog > 0 {
            sock_opts.tcp_fastopen = Some(tfo_backlog);
        }
        svc.add_tcp_with_settings(&listen_http, sock_opts);
    }

    if tls_enabled {
        let cert_path = std::env::var("TLS_CERT")
            .unwrap_or_else(|_| "/etc/letsencrypt/live/example.com/fullchain.pem".to_string());
        let key_path = std::env::var("TLS_KEY")
            .unwrap_or_else(|_| "/etc/letsencrypt/live/example.com/privkey.pem".to_string());

        let mut tls_settings =
            TlsSettings::intermediate(&cert_path, &key_path).expect("load TLS cert/key");
        tls_settings.enable_h2();
        // TFO on the TLS listener delays Pingora's TLS handshake because the
        // ClientHello in the SYN is not consumed early. Keep TFO on the plain
        // HTTP listener and on the upstream WireGuard leg instead.
        svc.add_tls_with_settings(&listen_https, None, tls_settings);
    }

    my_server.add_service(svc);
    my_server.run_forever();
}
