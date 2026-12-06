# Runtime and Requests

Part 2 of the [architecture guide](README.md).
Previous: [Overview and Startup](01-overview.md).
Next: [Routing and Responses](03-routing.md).

This part covers configuration, the persistent data model, and the complete
request lifecycle.

## 4. Configuration and persistent state

### 4.1 Environment variables

#### Core listener and TLS

| Variable | Default | Purpose |
|---|---|---|
| `LISTEN_HTTP` | `0.0.0.0:80` | Plain listener. Empty disables it. |
| `LISTEN_HTTPS` | `0.0.0.0:443` | TLS listener. Empty disables TLS. |
| `TLS_ENABLED` | `true` | Set `0`/`false`/`no` to disable TLS. |
| `TLS_CERT` | `/etc/letsencrypt/live/example.com/fullchain.pem` | Certificate chain loaded at startup. |
| `TLS_KEY` | `/etc/letsencrypt/live/example.com/privkey.pem` | Private key. |
| `GRACE_PERIOD_SECONDS` | `30` | Pingora graceful shutdown window. |
| `TRUST_FORWARDED_PROTO` | `false` | Trust `X-Forwarded-Proto: https` from the peer. |
| `ROUTES_FILE` | `/etc/pingora-proxy/routes.json` | Legacy/import route table when `DB_FILE` is unset; local node routes on an agent. |
| `DB_FILE` | empty | SQLite database path on the control plane. When set, routes/users/nodes/certs are stored there and the JSON files are imported once. Leave empty on edge nodes. |

#### Admin and OAuth

| Variable | Default | Purpose |
|---|---|---|
| `ADMIN_HOST` | `proxy-admin.example.com` | Hostname that reaches the admin UI instead of the proxy. |
| `GOOGLE_CLIENT_ID` | empty | Google OAuth client ID. |
| `GOOGLE_CLIENT_SECRET` | empty | Google OAuth client secret. |
| `ALLOWED_EMAILS` | empty | Initial allowlist, comma separated. |
| `SESSION_SECRET` | insecure placeholder | HMAC key for session and OAuth-state cookies. Must be changed. |
| `NODES_FILE` | `/etc/pingora-proxy/nodes.json` | Legacy node registry when `DB_FILE` is unset. |
| `NODE_CONFIG_TOKEN` | empty | Shared bearer token for the legacy `/node-config` endpoint. |
| `NODE_ROUTES_FILE` | `/etc/pingora-proxy/node-routes.json` | Static local route file used by `/node-config`. |
| `NODE_TCP_CHECK_INTERVAL_SECS` | `15` | Interval for TCP probes to every enabled node listener. |
| `NODE_TCP_CHECK_TIMEOUT_MS` | `1500` | Per-peer TCP connect timeout. |
| `DISABLE_NODE_TCP_CHECK` | `false` | Disable the background TCP probe. |
| `DISABLE_TERMINAL` | `false` | Disable PTY session creation. |
| `CONTROL_WG_IP` | `10.8.0.1` | Only this source address may call `/node-api/manage/*` on a node. |
| `WG_ENDPOINT` | `203.0.113.10:51821` | Public `host:port` written into generated WireGuard client configs. |
| `SSH_KEY_FILE` | `/etc/pingora-proxy/ssh/id_ed25519` | Private key for SSH-backed node Docker and terminal management. |

#### Logging and response handling

| Variable | Default | Purpose |
|---|---|---|
| `CONNECTION_LOG_DIR` | `/var/log/pingora-proxy` | Directory for JSONL request logs. |
| `CONNECTION_LOG_RETENTION_DAYS` | `7` | Delete logs older than this. |
| `CONNECTION_LOG_BODIES` | `false` | Store a body preview and SHA-256. |
| `NODE_NAME` / `NODE_WG_IP` | `control` | Node label in logs and metrics. |
| `STRIP_RESPONSE_HEADERS` | tag/server list | Comma-separated response headers removed before the client sees them. |
| `METRICS_TOKEN` | empty | Optional bearer token for `/metrics` from non-private addresses. |

#### Optional workers

| Variable | Default | Purpose |
|---|---|---|
| `DISABLE_CLICKHOUSE` | `false` | Disable the ClickHouse TCP relay. |
| `CLICKHOUSE_LISTEN` | `0.0.0.0:9000` | Relay listen address. |
| `CLICKHOUSE_BACKEND` | `10.8.0.2:30001` | Relay backend. |
| `DISABLE_CERT_RENEWAL` | `false` | Disable the renewal watcher. |

`PRIMARY_DOMAIN` is written by the installer for reference, but the runtime
binary does not read it. `ADMIN_HOST` and the TLS paths are the values that
matter at runtime.

### 4.2 Files on disk

| Path | Scope | Notes |
|---|---|---|
| `/etc/pingora-proxy/pingora-proxy.env` | control | `0600`, loaded by systemd. |
| `/etc/pingora-proxy/node.env` | node | `0600`, loaded by `pingora-node.service`. |
| `/etc/pingora-proxy/pingora.db` | control | SQLite store for routes, users, nodes, certs, and migration flags. WAL mode. |
| `/etc/pingora-proxy/routes.json` | control/node | Legacy import source on the control plane; live local routes on a node. |
| `/etc/pingora-proxy/users.json` | control | Legacy import source for the allowlist. |
| `/etc/pingora-proxy/nodes.json` | control | Legacy import source for the node registry. |
| `/etc/pingora-proxy/certs.json` | control | Legacy import source for certificate metadata. |
| `/var/log/pingora-proxy/connections-YYYY-MM-DD.log` | both | Private JSONL request log, `0600`. |
| `/srv/pingora-node/` | node | Default static directory. |
| `/var/www/certbot/.well-known/acme-challenge/` | control | HTTP-01 challenge files. |

The control plane writes routes, users, nodes, and certificates to SQLite in a
single transaction per table. The live process still serves from an in-memory
clone swapped through `ArcSwap`, so SQLite is only on the admin write path and
startup. Edge nodes have no database: they keep their pulled `routes.json` and
restart when it changes.

### 4.3 `UpstreamConfig`

`src/core/config.rs` defines the route schema. Every field is serialized into the
route store. Fields marked `skip` are runtime-only.

| Field | Type | Effect |
|---|---|---|
| `description` | string | Human note explaining what the service does. Shown in the routes table. |
| `addr` | string | Primary `host:port`. Also the placeholder for static routes. |
| `backends` | string[] | Optional backend pool. If non-empty, it replaces `addr` for selection. |
| `lb_mode` | enum | `round_robin`, `least_conn`, `ip_hash`, `random`. |
| `tls` | bool | Use TLS to the upstream. |
| `sni` | string | TLS server name for the upstream. |
| `connect_timeout_ms` | number | TCP/TLS connect timeout. |
| `read_timeout_ms` | number | Upstream read timeout. |
| `write_timeout_ms` | number | Upstream write timeout. |
| `idle_timeout_secs` | number | Idle pooled connection lifetime. |
| `tcp_keepalive` | bool | Enable TCP keepalive probes. |
| `wireguard` | bool | Use aggressive keepalive tuned for a WireGuard hop. |
| `protocol` | string | `auto`, `h2`, or `h1`. |
| `path_prefix` | string | Prefix used by `strip_prefix`. |
| `strip_prefix` | bool | Remove `path_prefix` before forwarding. |
| `request_headers` | object | Headers inserted into the upstream request. |
| `response_headers` | object | Headers inserted into the client response. |
| `max_body_size_mb` | number | Reject larger request bodies. |
| `redirect_url` | string | Return a redirect instead of proxying. |
| `redirect_code` | number | Redirect status, default 301. |
| `gzip` | bool | Legacy gzip-only switch. |
| `compression` | string[] | `gzip`, `deflate`, `br`, `zstd` allowed for this route. |
| `allowed_ips` | string[] | If non-empty, only these exact client IPs may use the route. |
| `blocked_ips` | string[] | Client IPs denied access. Blocked wins. |
| `rate_limit_rps` | number | Stored but not enforced by this build. |
| `static_root` | string | Serve files from this directory instead of connecting upstream. |
| `lb_state` | runtime | Atomic counters shared across config clones. Not serialized. |

`load_or_default_routes()` imports the legacy route file once, then serves from
SQLite. The built-in seed list is only used for a brand-new install; once the
store is initialized, an empty route table stays empty. The seed values are
examples and should be replaced for production.

### 4.4 `OAuthConfig`

`OAuthConfig::from_env()` reads the admin host, OAuth credentials, session
secret, and initial allowlist.

`sign_session(email)` produces:

```text
email|expiry_unix|hex_hmac_sha256(email|expiry_unix)
```

The cookie is `HttpOnly; Secure; SameSite=Lax`, valid for 24 hours.
`verify_session()` checks the signature, the expiry, and the current users
allowlist. Removing a user therefore invalidates that user's existing cookie on
the next request.

### 4.5 Node records

`src/features/nodes/registry.rs` defines `NodeRecord`:

| Field | Meaning |
|---|---|
| `id` | Generated `node-xxxxxxxx`. |
| `name` | Display name. |
| `host` | Public hostname routed to the node, optional. |
| `wg_ip` | Node WireGuard address. |
| `port` | Node listener port. |
| `enabled` | Disabled nodes cannot pull config and show offline. |
| `token_hash` | SHA-256 of the one-time node token. |
| `created_unix` | Creation time. |
| `routes` | Node-local route map pushed to the node. |
| `wg_interface` | WireGuard interface used when the node was enrolled. |
| `wg_public_key` | Enrolled peer public key, used to remove the peer on delete. |

Runtime heartbeat data is kept in memory only:

- last seen time;
- hostname and version reported by the node;
- observed WireGuard IP and port.

Every 15 seconds, the control plane opens a TCP connection to `wg_ip:port` for
every enabled node. All checks run in parallel with a 1500 ms timeout. A node is
online when it is enabled, its last TCP check succeeded, and that check is no
more than three check intervals old (45 seconds by default). Config pulls still
update hostname, version, and last-seen metadata, but the pull is no longer the
primary liveness signal.
Restarting the control plane clears runtime check data until the first probe.

---

## 5. Request lifecycle

The core is `impl ProxyHttp for BastionProxy` in `src/features/proxy/service.rs`.

```mermaid
sequenceDiagram
    participant C as Client
    participant P as BastionProxy
    participant R as Route table
    participant A as Admin
    participant U as Upstream

    C->>P: HTTPS request
    P->>P: request_filter, counters, host parsing
    alt /metrics
        P-->>C: metrics or 404
    else admin host
        P->>A: handle_admin
        A-->>C: UI, OAuth, or API response
    else unknown host
        P-->>C: error
    else known route
        P->>R: ACL, body limit, redirect, static
        alt static
            P-->>C: file response
        else proxy
            P->>P: upstream_peer selects backend
            P->>U: upstream request
            U-->>P: response
            P->>P: compression, header stripping
            P-->>C: response
        end
    end
    P->>P: logging, status, JSONL row
```

### 5.1 `request_filter`

`request_filter` runs before any upstream connection.

1. Increment `active_conns` and `total_reqs`.
2. If the path is `/metrics`, check `metrics_allowed()`:
   - private/loopback/link-local client is allowed;
   - otherwise a valid `Authorization: Bearer $METRICS_TOKEN` is required;
   - non-GET gets `405`.
3. Parse `Host` (or URI host) and strip the port.
4. Determine whether the request arrived over TLS:
   - listener port equals the configured HTTPS port; or
   - `TRUST_FORWARDED_PROTO=1` and `X-Forwarded-Proto: https`.
5. Create `TraceInfo` with an opaque connection id, timestamp, method, host,
   URI, redacted request headers, and start time.
6. If the host is neither the admin host nor a known route, return an error.
7. Serve `/.well-known/acme-challenge/<token>` from
   `/var/www/certbot/.well-known/acme-challenge/` before the HTTPS redirect.
8. If the request is not TLS, return `301` to `https://host/path`.
9. For a normal route:
   - set the request body limit;
   - enforce `blocked_ips` and `allowed_ips`;
   - reject an oversized `Content-Length` with `413`;
   - return the configured redirect;
   - serve static files when `static_root` is set.
10. If the host is the admin host, call `handle_admin()` inside
    `AssertUnwindSafe(...).catch_unwind()`. A panic returns `500` instead of
    killing the process.
11. Otherwise return `false`, which tells Pingora to continue to
    `upstream_peer`.

The request body limit is also enforced while streaming in
`request_body_filter()`. This catches chunked bodies without `Content-Length`.

### 5.2 `upstream_peer`

This chooses the backend and configures the connection.

- Backends are selected by `select_backend()`:
  - no `backends`: use `addr`;
  - one backend: use it directly;
  - round robin: atomic counter modulo backend count;
  - least connections: pick the smallest active counter and increment it;
  - IP hash: FNV-1a hash of the client IP;
  - random: xorshift state stored in `LbState`.
- Least-connections increments are released in `logging()` through
  `release_lb()`.
- `HttpPeer` receives TLS, SNI, HTTP version, timeouts, and keepalive settings.
- A WireGuard route uses 15-second idle and 5-second interval keepalive.
  A normal route uses 30/10 seconds.
- `protocol=auto` schedules a background probe:
  - if TLS is enabled and a TCP connect to the primary address succeeds, choose
    `h2`, otherwise `h1`;
  - write the chosen value back to the route store (SQLite on the control
    plane, local `routes.json` on an agent-only node);
  - swap the route table.
  The probe currently checks `cfg.addr`, not every entry in `backends`.

### 5.3 `upstream_request_filter`

Adds and applies:

- `X-Real-IP`;
- `X-Forwarded-For`;
- `X-Forwarded-Proto: https`;
- `strip_prefix`, preserving the query string;
- route `request_headers`.

### 5.4 `response_filter`

This runs once the response headers are available.

1. Inject route `response_headers`.
2. Decide whether compression is allowed. All conditions must hold:
   - status is 2xx;
   - method is not `HEAD`;
   - no existing `Content-Encoding`;
   - no `Content-Range`;
   - `Cache-Control` does not contain `no-transform`;
   - `Content-Length` is absent or at least 512 bytes;
   - `Content-Type` is text-like (`is_compressible`).
3. Negotiate an encoding with `compress::negotiate()`.
4. Remove `Content-Length`, add `Content-Encoding`, and add or merge `Vary:
   Accept-Encoding`.
5. Store the encoder in `ProxyCtx`.
6. Walk all response headers:
   - remove configured `STRIP_RESPONSE_HEADERS`;
   - remove any header named `tag` or ending in `-tag`;
   - record stripped values in the private trace;
   - record remaining headers, redacting sensitive names.
7. Save the status in the trace.

### 5.5 `response_body_filter`

If an encoder is present, each body chunk is fed to the streaming encoder. The
encoder may return output immediately or only at the end of the stream. The
compressed bytes replace the original body. `end_of_stream` flushes and finishes
the encoder.

If encoding fails, the error is logged and the request fails rather than
returning a partially encoded response.

### 5.6 `logging`

`logging()` always runs at the end of the request, including error paths.

- decrement `active_conns`;
- release a least-connections slot;
- determine the final status;
- for non-admin hosts, store passive `UpstreamStatus`;
- write one JSONL row through `ConnectionLogger`.

`UpstreamStatus.ok` is true when there was no error, status is non-zero, and
status is below 500. This drives the "Last Result" column in the UI and the
Prometheus route gauges.

---
