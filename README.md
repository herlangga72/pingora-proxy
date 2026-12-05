# PingoraOS — Edge Reverse Proxy & Gateway

A high-performance, single-binary Rust reverse proxy built on Cloudflare's **Pingora** (`0.9`) with an embedded **Svelte 5** router-style control panel, **Google OAuth 2.0** authentication, **WireGuard** low-latency tuning, and unattended **Let's Encrypt** certificate management.

---

## Features

* **High-Performance Data Plane:**
  * `jemalloc` global allocator (`narenas:1`, `1s` dirty/muzzy page decay for low-RAM VPS).
  * Lock-free `ArcSwap` + `FxHashMap` routing and user allowlists.
  * Zero-allocation hot-path borrowing (`&UpstreamConfig`) and `AtomicU64` connection/request counters.
  * OpenSSL 3.6.3 with **TLS 1.3** + **HTTP/2** + **Post-Quantum hybrid key exchange (`X25519MLKEM768`)**.
  * Automatic per-upstream protocol optimizer (`auto` → `h2` / `h1`) with **Re-probe** support.
* **WireGuard Low-Latency Tuning:**
  * Per-route `wireguard` flag with aggressive TCP keepalive (`15s` idle, `5s` interval).
  * Kernel `sysctl` profile (`BBR`, `tcp_slow_start_after_idle = 0`, `tcp_mtu_probing = 1`).
* **Embedded Router-Style Web UI (Svelte 5 + `rust-embed`):**
  * **Routes:** Search/filter, click-to-edit, `tls`/`wireguard`/`protocol`/`read_timeout_ms`, passive last-request status.
  * **TLS Certs:** Unattended Let's Encrypt issuance (`--webroot` for single domains, `--dns-cloudflare` / `--dns-digitalocean` for `*` wildcards) + multi-cert `certs.json`.
  * **Users:** Manage authorized Google emails (`users.json`) with self-removal protection.
  * **System:** Live Active Connections, Total Requests, Proxy Heap (excl. UI), RSS, and Uptime.
* **Security:**
  * Google OAuth 2.0 with `state` CSRF cookie, `Origin` header check on mutating APIs, and 24h HMAC-SHA256 signed `HttpOnly; Secure; SameSite=Lax` session cookies.
  * Panic isolation (returns `500` without crashing the proxy).
* **Self-Installing CLI:**
  * `pingora-proxy install` / `configure` runs an interactive TUI, installs itself to `/usr/local/bin/pingora-proxy`, writes `/etc/pingora-proxy/pingora-proxy.env`, applies `sysctl`, and configures `systemd`.

---

## Build

```bash
# 1. Build the embedded Svelte 5 UI
cd frontend && npm install && npm run build && cd ..

# 2. Build the release binary (x86-64-v3)
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo build --release
```

---

## Install & Configure (on Target Server)

```bash
sudo ./target/release/pingora-proxy install
```

In **Google Cloud Console → Credentials → OAuth 2.0 Client ID**:
* **Authorized JavaScript origins:** `https://<ADMIN_HOST>`
* **Authorized redirect URIs:** `https://<ADMIN_HOST>/auth/callback`

---

## Architecture

The full code and runtime guide is split into short readable parts under
[`docs/architecture/`](docs/architecture/README.md). Start with the
[overview](docs/architecture/01-overview.md), then follow the reading order.

* `src/main.rs` — `jemalloc` allocator, CLI dispatch, TLS/TCP listeners
* `src/proxy.rs` — `BastionProxy` (`ProxyHttp`), lock-free routing, protocol probing, passive status tracking
* `src/admin.rs` — Google OAuth 2.0, `/api/*` endpoints, `rust-embed` static asset server
* `src/config.rs` — `UpstreamConfig`, `OAuthConfig`, `CertEntry`, `routes.json` & `users.json` loaders
* `src/tasks.rs` — ClickHouse TCP stream proxy (`9000`) & `< 30 days` Let's Encrypt renewal watcher
* `src/cli.rs` — Embedded interactive TUI installer & `systemd`/`sysctl` configurator
* `frontend/` — Svelte 5 + `@sveltejs/adapter-static` control panel
