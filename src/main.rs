#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

mod admin;
mod cli;
mod config;
mod proxy;
mod tasks;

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

    tasks::spawn_clickhouse_stream_proxy();
    tasks::spawn_cert_renewal_watcher();

    let routes_path = std::env::var("ROUTES_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/pingora-proxy/routes.json"));

    let mut my_server = Server::new(None).unwrap();
    my_server.bootstrap();

    let mut svc = http_proxy_service(&my_server.configuration, proxy::BastionProxy::new(routes_path));
    svc.add_tcp("0.0.0.0:80");

    let cert_path = std::env::var("TLS_CERT")
        .unwrap_or_else(|_| "/etc/letsencrypt/live/example.com/fullchain.pem".to_string());
    let key_path = std::env::var("TLS_KEY")
        .unwrap_or_else(|_| "/etc/letsencrypt/live/example.com/privkey.pem".to_string());

    let mut tls_settings =
        TlsSettings::intermediate(&cert_path, &key_path).expect("load TLS cert/key");
    tls_settings.enable_h2();
    svc.add_tls_with_settings("0.0.0.0:443", None, tls_settings);

    my_server.add_service(svc);
    my_server.run_forever();
}
