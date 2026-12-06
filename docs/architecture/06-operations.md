# Operations

Part 6 of the [architecture guide](README.md).
Previous: [Frontend and Workers](05-frontend-workers.md).

This part covers deployment, testing, extension recipes, limitations, and the
glossary.

## 14. Deployment units

### 14.1 Control plane

`deploy/pingora-proxy.service`:

- runs `/usr/local/bin/pingora-proxy`;
- loads `/etc/pingora-proxy/pingora-proxy.env`;
- restarts on failure;
- `LimitNOFILE=65536`.

The CLI installer also applies:

- `/etc/sysctl.d/99-pingora.conf`;
- a systemd unit with `MemoryHigh` and `MemoryMax`;
- it disables `nginx` if present.

### 14.2 Edge node

The recommended path is **Edge Nodes → Add Node** in the admin UI. The control
plane creates the WireGuard peer and returns:

```bash
curl -fsSL https://proxy-admin.example.com/node-enroll/<token>.sh | sudo bash
```

The link is single-use and expires after one hour. The script installs
`wireguard-tools` if needed, writes `/etc/wireguard/wg0.conf`, enables
`wg-quick@wg0`, and prints `wg show`.

The Pingora agent is optional. Plain services are reachable over WireGuard at
`wg_ip:service_port`; the agent is needed only for static serving, local route
publishing, and agent-based management.

To install the optional agent, `deploy/install-node.sh` installs:

- binary to `/usr/local/bin/pingora-proxy`;
- `/etc/pingora-proxy/node.env` mode `0600`;
- `/etc/pingora-proxy/routes.json`;
- `/srv/pingora-node/index.html`;
- `pingora-node.service` running as an unprivileged user;
- `pingora-node-sync` and a 30-second timer;
- optionally `prometheus-node-exporter`.

The node listener defaults to `10.8.0.2:18080`. Override with
`NODE_LISTEN`, `NODE_HOST`, `STATIC_ROOT`, `NODE_CONFIG_URL`, and
`NODE_CONFIG_TOKEN`.

### 14.3 Optional node agent bundle

`deploy/build-bundle.sh`:

1. builds the release binary;
2. stages the binary, installer, sync script, units, and env example;
3. writes `pingora-node.tar.gz`.

This artifact is only needed for the optional agent. It is not required for
plain WireGuard-enrolled service hosts.

### 14.4 WireGuard transport switch

`deploy/wg-transport.sh direct|tls|status` rewrites the systemd-networkd
`Endpoint=` line and applies the matching `wg set` endpoint. The `tls` mode
starts `wstunnel-tls-client.service` so the outer transport is TLS rather than
UDP WireGuard.

### 14.5 Optional Prometheus

`deploy/install-prometheus-control.sh` installs Prometheus on
`127.0.0.1:9091` and a timer that renders
`/etc/prometheus/pingora-nodes.json` from SQLite, falling back to the legacy
`nodes.json` if the database is not present.

This stack is optional. It can be disabled without affecting proxy traffic.

---

## 15. Testing and verification

Rust unit tests cover:

- round-robin, least-connections, IP-hash, and random selection;
- least-connections counter release;
- sensitive header redaction;
- Prometheus label escaping;
- tag header detection;
- static path traversal and symlink escape rejection;
- compression negotiation and all four encoders;
- UTC day formatting;
- Nginx route import parsing.

Run:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

Frontend:

```bash
cd frontend
npm install
npm run build
```

Manual smoke tests:

```bash
# proxied route
curl -sS -o /dev/null -w '%{http_code}\n' https://node.example.com/

# compression
curl -sS -H 'Accept-Encoding: gzip' -D - -o /dev/null https://node.example.com/

# static route headers
curl -sS -H 'Accept-Encoding: zstd' -D - -o /dev/null https://static.example.com/file.txt

# metrics from the private network
curl -sS http://10.8.0.2:18080/metrics | head

# connection log lookup
sudo jq -c 'select(.id=="<opaque-id>")' /var/log/pingora-proxy/connections-*.log
```

Deployment verification after a release:

```bash
systemctl is-active pingora-proxy
curl -sk https://proxy-admin.example.com/ -o /dev/null -w '%{http_code}\n'
curl -sS -o /dev/null -w '%{http_code}\n' https://node.example.com/
```

---

## 16. Extension recipes

### Add a route field

1. Add the field to `UpstreamConfig` in `src/core/config.rs` with a serde default.
2. Use it in `proxy.rs` at the correct lifecycle point.
3. Add it to `blankRouteDraft()` and `draftFromRoute()` in
   `frontend/src/lib/features/routes/routes.ts`.
4. Add it to `buildUpstream()`.
5. Add the input and help text in `RouteEditor.svelte`.
6. Test the serialized JSON and the request behavior.

### Add an admin endpoint

1. Add a branch in `handle_admin()` before the embedded asset fallback.
2. Read the body with `read_admin_body()` to keep the 1 MiB cap.
3. Use `write_lock` for mutations to routes or shared files.
4. Return through `send_response()`.
5. Add a matching method to the Svelte tab component.
6. Verify the `Origin` behavior for mutating requests.

### Add a new node capability

1. Extend `NodeRecord` or `NodeView` in `src/features/nodes/registry.rs`.
2. Persist with `save_locked()` and keep token hashes only.
3. Add a control-plane API branch in `admin.rs`.
4. Add the field to `install-node.sh` and `node.env.example` if it is node
   configuration.
5. Update the node sync path if the node needs the value at runtime.

### Change compression policy

- MIME eligibility: `compress::is_compressible()`.
- Size threshold: `response_filter()` for proxied responses and
  `serve_static()` for files.
- Negotiation: `compress::negotiate()`.
- Route configuration: `compression` in `UpstreamConfig`.

---

## 17. Current limitations

These are known gaps in the current code, not deployment mistakes.

1. **Single TLS certificate at startup.** Certificate mappings are managed by
   the API but the listener loads only `TLS_CERT` and `TLS_KEY`. Per-SNI
   selection from the certificate store is not implemented.
2. **Rate limiting is stored only.** `rate_limit_rps` is accepted and serialized
   but not enforced.
3. **Origin check is conditional.** The admin API checks `Origin` only when the
   header is present. A non-browser client can omit it.
4. **Passive status is in memory.** Route last-status values reset on restart.
5. **Protocol auto-probe writes outside the admin lock.** A concurrent route
   save could race with the auto-probe write.
6. **Auto-probe checks one address.** It tests `cfg.addr`, not every backend.
7. **No HTTP range support for static files.** Range requests return the full
   file.
8. **SQLite on the control plane, JSON on agent nodes.** Control-plane state is
   transactional in SQLite. An optional agent node still writes its pulled
   local `routes.json` directly.
9. **Node config is pull-based.** A route change reaches a node on the next
   30-second sync, not instantly.
10. **Frontend tabs are not URL-backed.** Reloading the page returns to the
    Routes tab.
11. **Request logs are flushed per request.** This is durable but can add
    latency under high request rates.
12. **Seed routes are examples.** The default route table in `config.rs` uses
    example hosts and `10.8.0.2:80` targets. Replace them for production.
13. **Admin UI assets are uncompressed.** They bypass the proxy compression
    path.

---

## 18. Glossary

| Term | Meaning |
|---|---|
| **Control plane** | Public TLS edge and admin server. |
| **Edge node** | Headless private listener behind the control plane. |
| **Route** | Mapping from a public `Host` to upstream, redirect, or static root. |
| **Upstream** | Backend selected for a proxied request. |
| **Server** | Static file response for a route with `static_root`. |
| **Connection id** | Opaque private lookup key for a request log row. |
| **Node sync** | 30-second route pull from control plane to node. |
| **ArcSwap** | Lock-free atomic pointer used to publish route map revisions. |
| **LB** | Load balancing across `backends`. |
| **ACME** | Let's Encrypt certificate issuance protocol. |
| **SPA fallback** | Unknown admin paths return `index.html`. |
