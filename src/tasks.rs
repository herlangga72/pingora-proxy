use std::time::Duration;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};

/// ClickHouse native TCP stream proxy (0.0.0.0:9000 -> 10.8.0.2:30001)
pub fn spawn_clickhouse_stream_proxy() {
    if std::env::var("DISABLE_CLICKHOUSE")
        .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
    {
        return;
    }
    let listen = std::env::var("CLICKHOUSE_LISTEN").unwrap_or_else(|_| "0.0.0.0:9000".into());
    if listen.is_empty() {
        return;
    }
    let backend =
        std::env::var("CLICKHOUSE_BACKEND").unwrap_or_else(|_| "10.8.0.2:30001".into());

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio stream runtime");
        rt.block_on(async {
            let listener = match TcpListener::bind(&listen).await {
                Ok(listener) => listener,
                Err(e) => {
                    log::error!("ClickHouse stream proxy disabled: cannot bind {listen}: {e}");
                    return;
                }
            };
            loop {
                if let Ok((mut inbound, _)) = listener.accept().await {
                    let backend = backend.clone();
                    tokio::spawn(async move {
                        if let Ok(mut outbound) = TcpStream::connect(&backend).await {
                            let _ = copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    });
                }
            }
        });
    });
}

/// Check Let's Encrypt cert every 12h; renew via certbot if < 30 days (2592000s) remain.
pub fn spawn_cert_renewal_watcher() {
    if std::env::var("DISABLE_CERT_RENEWAL")
        .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
        || std::env::var("TLS_ENABLED")
            .map(|v| matches!(v.as_str(), "0" | "false" | "no"))
            .unwrap_or(false)
    {
        return;
    }
    std::thread::spawn(|| {
        let cert_path = std::env::var("TLS_CERT")
            .unwrap_or_else(|_| "/etc/letsencrypt/live/example.com/fullchain.pem".to_string());
        loop {
            let needs_renew = std::process::Command::new("openssl")
                .args(["x509", "-checkend", "2592000", "-noout", "-in", &cert_path])
                .status()
                .map(|s| !s.success())
                .unwrap_or(false);

            if needs_renew {
                let renewed = std::process::Command::new("certbot")
                    .args(["renew", "--quiet", "--non-interactive"])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);

                if renewed {
                    std::process::exit(0);
                }
            }

            std::thread::sleep(Duration::from_secs(12 * 3600));
        }
    });
}
