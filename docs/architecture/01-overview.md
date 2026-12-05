# Overview and Startup

Part 1 of the [architecture guide](README.md).
Next: [Runtime and Requests](02-runtime.md).

This part explains the repository layout, the runtime topology, and the process
startup path. It is written for maintainers and for operators who need to debug
the live service.

The short version:

- one Rust binary is both the data plane and the admin web server;
- the Svelte UI is compiled to static files and embedded into that binary;
- public traffic is routed by `Host` header to an upstream, a redirect, or a
  static directory;
- headless edge nodes pull their local route table from the control plane over
  a private WireGuard link;
- route changes use `ArcSwap`, so request handling does not need a global lock;
- request metadata is written to private, day-rotated JSONL logs.

---

## 1. Repository map

```text
.
├── Cargo.toml                 Rust dependencies and release profile
├── README.md                  Quick overview and install steps
├── setup.sh                   Legacy shell installer
├── src/
│   ├── main.rs                Process entry point and Pingora listeners
│   ├── proxy.rs               ProxyHttp implementation, request lifecycle,
│   │                          load balancing, static serving, logging
│   ├── admin.rs               OAuth, admin APIs, embedded UI, node APIs
│   ├── config.rs              UpstreamConfig, OAuthConfig, route/user loaders
│   ├── compress.rs            gzip/deflate/Brotli/Zstd negotiation and encoders
│   ├── nodes.rs               Node registry, tokens, heartbeat, node routes
│   ├── obs.rs                 Connection logging and connection search
│   ├── tasks.rs               ClickHouse TCP relay and cert renewal watcher
│   ├── cli.rs                 Interactive installer/configure TUI
│   └── nginx_import.rs        Best-effort Nginx route importer
├── frontend/
│   ├── src/routes/+page.svelte        UI shell and tab switching
│   ├── src/lib/routes.js              Route draft, validation, serialization
│   ├── src/lib/components/            Sidebar, topbar, tabs, editors
│   ├── src/app.css                    Tailwind component classes
│   ├── src/app.html                   HTML shell
│   ├── svelte.config.js               adapter-static configuration
│   ├── tailwind.config.js             Example color and font tokens
│   └── build/                         Generated static bundle (embedded)
├── deploy/
│   ├── build-bundle.sh        Build a node tarball
│   ├── install-node.sh        Install and enable a headless node
│   ├── pingora-node-sync.sh   Pull route config from the control plane
│   ├── pingora-*.service      systemd units
│   ├── wg-transport.sh        Switch WireGuard direct/wstunnel transport
│   ├── prometheus*.yml/sh     Optional monitoring integration
│   └── 99-pingora.conf        Network sysctl tuning
└── docs/
    ├── node-deployment.md     Deployment, WireGuard, operations
    └── architecture.md        This document
```

---

## 2. Runtime topology

```mermaid
flowchart LR
    C[Internet client] -->|HTTPS 443<br/>TLS 1.3 + HTTP/2| E[Control plane<br/>PingoraOS]
    E -->|HTTP over WireGuard| A[Edge node A<br/>10.8.0.2:18080]
    E -->|HTTP over WireGuard| B[Edge node B<br/>10.8.0.2:18081]
    E -->|loopback| L[Control-plane services]
    A --> A1[Local services]
    B --> B1[Local services]

    E -->|/api, OAuth, UI| U[(Admin browser)]
    A -. route pull every 30s .-> E
```

There are two roles:

1. **Control plane**
   - owns the public TLS certificate and the public listener;
   - owns `routes.json`, `users.json`, `nodes.json`, and `certs.json`;
   - terminates HTTPS, applies compression, auth, and access rules;
   - forwards node traffic over WireGuard to node listeners.

2. **Headless edge node**
   - runs the same binary with `TLS_ENABLED=0`;
   - listens only on a WireGuard address, normally `10.8.0.x:18080`;
   - serves local services or static directories;
   - pulls its route table from the control plane and restarts when it changes.

Nodes do not need a public certificate. TLS is terminated once at the control
plane. The control plane trusts `X-Forwarded-Proto: https` only when
`TRUST_FORWARDED_PROTO=1`, which is appropriate on the private node listener.

---

## 3. Startup path

`src/main.rs` is intentionally small.

### 3.1 CLI dispatch

Before logging or Pingora starts, the first argument is checked:

- `install`, `setup`, or `configure` calls `cli::run_tui_setup()` and exits;
- anything else starts the proxy.

This means the same binary is the installer and the server.

### 3.2 Allocator

The process installs `tikv_jemallocator::Jemalloc` as the global allocator.
The systemd unit sets:

```text
MALLOC_CONF=dirty_decay_ms:1000,muzzy_decay_ms:1000,narenas:1,background_thread:false
```

This profile trades some allocation throughput for lower and more predictable
memory use on small VPS instances.

### 3.3 Background workers

Before the server is built, `tasks::spawn_clickhouse_stream_proxy()` and
`tasks::spawn_cert_renewal_watcher()` are started on their own threads. Both are
environment-controlled and can be disabled.

### 3.4 Pingora server

`Server::new(None)` creates the Pingora server. The graceful shutdown period is
read from `GRACE_PERIOD_SECONDS` and defaults to 30 seconds. This is deliberately
lower than Pingora's 300-second default so `systemctl restart` does not look
stuck.

The binary creates one `http_proxy_service` with `proxy::BastionProxy`:

- plain HTTP listener from `LISTEN_HTTP`, default `0.0.0.0:80`;
- TLS listener from `LISTEN_HTTPS`, default `0.0.0.0:443`;
- TLS certificate and key from `TLS_CERT` and `TLS_KEY`;
- `TLS_ENABLED=0` skips the TLS listener.

TLS is configured with `TlsSettings::intermediate` and HTTP/2 is enabled. The
current build loads one certificate pair at startup. The `certs.json` file is
managed by the admin API, but the listener does not yet perform per-SNI
certificate selection from it. See
[Current limitations](06-operations.md#17-current-limitations).

---
