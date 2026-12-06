# Admin and Nodes

Part 4 of the [architecture guide](README.md).
Previous: [Routing and Responses](03-routing.md).
Next: [Frontend and Workers](05-frontend-workers.md).

This part covers OAuth, the admin APIs, the node registry, and observability.

## 9. Admin plane

`src/features/admin/api.rs` handles every request whose `Host` equals `ADMIN_HOST`.

### 9.1 Authentication flow

```mermaid
sequenceDiagram
    participant B as Browser
    participant P as Pingora admin
    participant G as Google OAuth

    B->>P: GET /
    P-->>B: login HTML (401)
    B->>P: GET /auth/login
    P-->>B: 302 Google + state cookie
    B->>G: consent
    G-->>B: redirect /auth/callback?code&state
    B->>P: GET /auth/callback
    P->>G: exchange code
    G-->>P: access token
    P->>G: userinfo
    G-->>P: email
    P->>P: check SQLite users
    P-->>B: 302 / + signed pingora_session cookie
```

Details:

- `/auth/login` creates a signed `oauth_state` value and stores it in a
  short-lived `pingora_state` cookie.
- `/auth/callback` verifies the state cookie, exchanges the code for a token,
  reads the Google userinfo endpoint, and checks the email against the current
  allowlist.
- A successful login sets `pingora_session`, a 24-hour HMAC cookie.
- `/auth/logout` clears the cookie.
- Protected pages and APIs return `401` with a minimal login page when the
  cookie is missing or invalid.

Mutating API requests are checked against
`Origin: https://$ADMIN_HOST` when the browser sends an `Origin` header. Requests
with no `Origin` header are currently allowed, so this is not a complete CSRF
defense by itself.

### 9.2 Admin API

All routes below require a valid admin session unless stated otherwise.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/users` | List allowed emails. |
| `POST` | `/api/users` | Add an email. |
| `DELETE` | `/api/users` | Remove an email. Self-removal is blocked. |
| `GET` | `/api/routes` | Return the full route map. |
| `POST` | `/api/routes` | Insert or replace one route. Body is `{host, upstream}`. |
| `DELETE` | `/api/routes` | Delete by `{host}`. |
| `POST` | `/api/routes/optimize` | Set one route's protocol back to `auto`. |
| `GET` | `/api/nodes` | List nodes with runtime status. |
| `POST` | `/api/nodes` | Enroll a WireGuard peer and return a one-time enrollment URL plus an optional agent install command. |
| `POST` | `/api/nodes/update` | Update node identity and endpoint. |
| `POST` | `/api/nodes/token` | Rotate a node token. |
| `POST` | `/api/nodes/routes` | Replace a node's local route map. |
| `POST` | `/api/nodes/toggle` | Enable or disable a node. |
| `DELETE` | `/api/nodes` | Delete a node and its public host route. |
| `GET` | `/api/status` | RSS, heap, active connections, total requests, uptime, passive upstream status. |
| `GET` | `/api/connections?q=` | Search private connection logs. |
| `POST` | `/api/certs/issue` | Run certbot for a single domain or DNS wildcard. |
| `GET` | `/api/certs` | Read certificate mappings from SQLite. |
| `POST` | `/api/certs` | Add or replace a certificate mapping. |
| `DELETE` | `/api/certs` | Remove a certificate mapping. |
| `GET` | `/api/wireguard` | Interfaces, peers, handshakes, and names from the WireGuard config files. |
| `POST` | `/api/wireguard/peers` | Add a peer and save the interface config. |
| `DELETE` | `/api/wireguard/peers` | Remove a peer and save the interface config. |
| `GET` | `/api/docker` | Container list on the control plane. |
| `POST` | `/api/docker/action` | Start, stop, restart, pause, or unpause a container. |
| `GET` | `/api/docker/logs` | Tail container logs. |
| `POST` | `/api/terminal/sessions` | Open a PTY session. |
| `DELETE` | `/api/terminal/sessions` | Close a PTY session. |
| `POST` | `/api/terminal/input` | Send base64 input. |
| `POST` | `/api/terminal/resize` | Resize the PTY. |
| `GET` | `/api/terminal/output` | Read output from a cursor. |
| `*` | `/api/manage/<rest>?node=<id>` | SSH (when the node has an SSH user) or proxy to the node agent for Docker/terminal management. |
| `*` | `/api/manage/<rest>?peer=<ip>` | Proxy to any WireGuard peer on port 18080. The peer must be in `wg show`; this is not a generic forward proxy. |

Body size for admin API requests is capped at 1 MiB. Larger bodies return
`413`.

### 9.3 Node APIs

These endpoints are not authenticated by the admin cookie.

| Method | Path | Authentication | Purpose |
|---|---|---|---|
| `GET` | `/node-api/config` | `Authorization: Bearer <node-token>` | Pull the node's local route table and heartbeat. |
| `GET` | `/node-config` | shared `NODE_CONFIG_TOKEN` | Legacy static route-file endpoint. |
| `GET` | `/node-enroll/<token>.sh` | one-time token in URL | Download a WireGuard enrollment script exactly once. |

`/node-api/config` uses the per-node token hash and matches only enabled nodes.
Headers `X-Node-Hostname`, `X-Node-Version`, `X-Node-Wg-Ip`, and `X-Node-Port`
update the in-memory heartbeat and view.

### 9.4 Embedded UI

`#[derive(RustEmbed)] #[folder = "frontend/build/"]` embeds the compiled Svelte
bundle into the Rust binary.

After auth:

- known static asset paths are served from the embedded bundle;
- unknown paths fall back to `index.html`;
- the `Content-Type` is inferred with `mime_guess`.

Compression is not applied to admin UI assets because they bypass the proxy
response pipeline.

Because the UI is embedded at compile time, a frontend change requires:

```bash
cd frontend && npm run build && cd ..
cargo build --release
```

Installing only the new `frontend/build` directory does not change a running
binary.

---

## 10. Node registry and synchronization

`NodeRegistry` is shared through `Arc<Mutex<Inner>>` and persisted to SQLite
(`DB_FILE`) on the control plane. If `DB_FILE` is unset it falls back to
`nodes.json`. Only token hashes are stored.

`/api/nodes` joins each node's `wg_ip` with the peer table, so the list shows the
WireGuard interface, the friendly peer name from `wgc-<iface>` filenames, the
latest handshake, and whether the tunnel is connected.

### 10.1 Create

1. Create a WireGuard peer for the supplied `wg_ip` with a generated keypair
   and preshared key, persist it with `wg-quick save`, and write a named
   `wgc-<interface>` metadata file.
2. Create a one-time enrollment URL, valid for one hour and exactly one
   download. The URL serves a shell script containing the client private key
   and PSK, so no private key is returned in the admin API response body.
3. Generate a 32-byte random token, hex encoded, and store its SHA-256 hash.
4. Generate a unique `node-xxxxxxxx` id.
5. If a public host was supplied, seed the node's local routes with a static
   route pointing at `/srv/pingora-node`.
6. Save the registry.
7. Return the one-time token and an optional agent install command.

The Pingora node agent is not required for routing: the control plane reaches
the peer's services over WireGuard. The agent is only needed for serving static
files directly on the node and for agent-based remote management.

The add-node response includes the enrollment URL, a ready-to-run
`curl -fsSL ... | sudo bash` one-liner, and its expiry. The script checks for
root, installs `wireguard-tools` if needed, writes `wg0.conf`, and starts
`wg-quick@wg0`. Reusing the URL returns `410 Gone`.

The control plane also adds a public route from the node host to
`wg_ip:port` with `protocol=h1`.

### 10.2 Pull, heartbeat, and TCP liveness

Every 30 seconds, the node timer runs `pingora-node-sync`:

1. Read `node.env`.
2. `GET $NODE_CONFIG_URL` with the node bearer token and identity headers.
3. Validate the response as JSON.
4. Compare it with `ROUTES_FILE`.
5. If it changed, install the new file and restart `NODE_SYNC_SERVICE`
   (`pingora-node.service`).

The pull updates the node's hostname, version, and last-seen metadata.

Independently, the control plane runs a TCP monitor every 15 seconds. It opens a
connection to `wg_ip:port` for every enabled node, in parallel, with a 1500 ms
timeout. The Nodes tab shows `TCP open` or `TCP closed` plus the check age. A node
is online only when its latest TCP check succeeded and is no more than 90
seconds old. This catches a node whose sync timer still runs but whose Pingora
listener is down, and a node whose listener is up even if its config pull is
stale.

The probe is controlled by `NODE_TCP_CHECK_INTERVAL_SECS`,
`NODE_TCP_CHECK_TIMEOUT_MS`, and `DISABLE_NODE_TCP_CHECK`.

### 10.3 Update

Changing a node's host, WireGuard IP, or port updates the registry and rebuilds
the public route for the new host. The old public host route is removed. The
new public route is a plain upstream with `protocol=h1`; any custom public
route configuration for the old host is not preserved.

### 10.4 Delete and rotate

- Delete removes the node record, its public host route, and the WireGuard peer
  that matches the node's `wg_ip`.
- Token rotation replaces the hash. The old install command stops working on
  the next pull.

---

## 11. Observability

### 11.1 `/metrics`

`/metrics` is intercepted before host routing. It is available from private or
loopback clients, or from anyone presenting `METRICS_TOKEN`.

Metrics emitted:

```text
pingora_build_info{version="..."} 1
pingora_node_info{node="..."} 1
pingora_uptime_seconds <seconds>
pingora_active_connections <count>
pingora_requests_total <count>
pingora_route_last_status{host="..."} <status>
pingora_route_ok{host="..."} <0|1>
```

`pingora_route_last_status` and `pingora_route_ok` are gauges of the most recent
request per host, not histograms or counters.

### 11.2 Connection logs

`ConnectionLogger` writes one JSON object per request:

- opaque `id`, node, timestamp, client, method, scheme, host, URI;
- status, duration, upstream, compression encoding;
- redacted request and response headers;
- stripped identity headers;
- request body byte count and SHA-256, plus optional preview;
- error string.

The connection id is a truncated SHA-256 over node, client, time, and a random
nonce. It is never returned in a response header. It exists only as a private
lookup key.

Logs rotate at UTC midnight. On rotation and startup, files older than
`CONNECTION_LOG_RETENTION_DAYS` are deleted. Each write is flushed immediately,
which favors durability over throughput.

`/api/connections?q=` scans the newest files backward and matches only `id`,
`host`, and `uri`. It does not search headers, body previews, or arbitrary text.

---
