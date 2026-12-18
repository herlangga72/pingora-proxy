# PingoraOS — Edge Reverse Proxy & Multi-Node Gateway

A single-binary Rust reverse proxy built on Cloudflare's **Pingora** with an
embedded **Svelte 5** control panel, **Google OAuth 2.0**, **WireGuard**
multi-node routing, and unattended **Let's Encrypt** certificates.

The control plane terminates public TLS, owns routes and certificates, and can
manage Docker, WireGuard, and PTY terminals on itself and its enrolled nodes.
Nodes join over WireGuard, so edge services do not need public ports or public
certificates.

---

## Multi-node at a glance

```mermaid
flowchart LR
    U[Internet client] -->|HTTPS| C[Control plane<br/>TLS + routing + admin]
    C -->|HTTP over WireGuard| A[Node A<br/>10.8.0.2:18080]
    C -->|HTTP over WireGuard| B[Node B<br/>10.8.0.3:18080]
    C -->|loopback| L[Control-plane services]
    A --> S1[Node A services]
    B --> S2[Node B services]
    A -. optional 30s route pull .-> C
```

- **Control plane:** public listener, certificates, OAuth, SQLite state, node
  registry, WireGuard/Docker/terminal management.
- **Node:** any machine with a WireGuard peer. The Pingora agent is optional:
  plain services are reachable through the tunnel, while the agent adds static
  serving, local route publishing, and agent-based management.
- **Enrollment:** adding a node creates its WireGuard peer and returns a
  single-use `curl ... | sudo bash` URL. The script writes and starts
  `wg-quick` on the node.
- **Routes:** public hosts can point at a control-plane service or any
  WireGuard-reachable node backend. Node-local routes are stored on the node
  record and pulled by the optional agent.

---

## Features

### Data plane
- Lock-free `ArcSwap` + `FxHashMap` routing and allowlists.
- HTTP/1.1 and HTTP/2 with TLS 1.3 and post-quantum hybrid key exchange when
  supported by the linked OpenSSL.
- Round-robin, least-connections, IP-hash, and random load balancing.
- Automatic per-upstream protocol probing (`auto` → `h2`/`h1`).
- Per-route WireGuard keepalive tuning.
- Static file serving, redirects, path prefixes, header injection, IP allow and
  block lists, request body limits, and rate-limit storage.
- gzip, deflate, Brotli, and Zstandard compression for proxied and static
  responses.
- In-memory shared response cache for `GET`/`HEAD` responses with an explicit
  `Cache-Control: max-age` or `s-maxage`. Keys include host, path, query, and
  negotiated content encoding. `Set-Cookie`, `private`, `no-store`,
  `no-cache`, `Vary` other than `Accept-Encoding`, and authenticated requests
  without `public`/`s-maxage` are never cached. URLs that prove uncacheable are
  remembered briefly so the hot path does not pay for a lookup on every hit.
- `ETag`/`304` revalidation and long-lived cache headers for static files and
  content-hashed control-panel assets.
- Private, day-rotated JSONL request logs with hashed connection ids, written
  by a bounded background writer so the request path never touches disk.

### Control plane
- SQLite store in WAL mode for routes, users, nodes, certificates, and
  migration flags. Legacy JSON files are imported once.
- Google OAuth 2.0 with signed `HttpOnly; Secure; SameSite=Lax` sessions,
  allowlist, OAuth state cookie, and origin checks on mutations.
- Automated Let's Encrypt issuance with webroot, standalone, or DNS-01
  validation. Multiple DNS provider configurations can be saved (including
  several Cloudflare tokens or accounts) across Cloudflare, DigitalOcean,
  Hetzner, DuckDNS, Linode, Gandi, Namecheap, Google Cloud DNS, and Route 53.
- Route descriptions so services remain identifiable months later.
- Live metrics at `/metrics` and connection-log search.

### Multi-node
- Add Node creates the WireGuard peer, persists the interface, writes a named
  peer metadata file, and returns a one-time enrollment script.
- Enrollment links expire after one hour and work exactly once; the private
  key is only inside the downloaded script.
- Node list shows WireGuard interface, peer name, handshake/connection state,
  TCP liveness, hostname, version, and route count.
- Nodes can be targeted over the node agent or as plain WireGuard peers.
- Deleting a node removes its public route and its auto-enrolled WireGuard
  peer.

### Server management
- **WireGuard:** list interfaces and peers, add peers with generated keys/PSK,
  remove peers, persist with `wg-quick save`, and use config-file names instead
  of raw keys.
- **Docker / Kiri:** list containers, start/stop/restart/pause/unpause, update
  memory/CPU/PID limits and restart policy, and tail logs. Prefers the `kiri`
  command when Kiri is active, otherwise the `docker` CLI pointed at Kiri's
  socket, and falls back to Kiri's Docker Engine API directly when the CLI
  cannot find Docker; set `PINGORA_CONTAINER_CLI` to force one explicitly.
- **Terminal:** xterm.js PTY sessions on the control plane, a node agent, or a
  WireGuard peer.

---

## Quick start

### Build

```bash
cd frontend && npm install && npm run build && cd ..
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo build --release
```

The `Linux builds` GitHub Actions workflow publishes a single `x86_64-v3`
binary on a `v*` tag. It builds the frontend once and embeds it in the Rust
binary. The target requires an x86-64 CPU with the v3 feature set (AVX2).

Every push to `master` (and `production`) creates the next patch release tag
(`v0.1.0` to `v0.1.1`), builds the binary, publishes it to
the GitHub release, and triggers the server update webhook automatically.

### Automatic server updates

The release workflow sends a signed webhook to the control plane at
`/webhook/github` after the binaries are attached. `pingora-proxy` serves that
path on the admin host before the OAuth gate, verifies the HMAC, ignores
anything except a published `v*` release, and runs `update-from-release.sh`
with that tag in the background.

Install the updater and secret on the server as root:

```bash
sudo deploy/install-release-webhook.sh
```

The installer copies `update-from-release.sh` to `/usr/local/sbin/pingora-update`
and writes `/etc/pingora-proxy/webhook.env` (mode `0600`) with a generated
`GITHUB_WEBHOOK_SECRET`. Set two repository secrets:

| Secret | Value |
|---|---|
| `UPDATE_WEBHOOK_URL` | `https://<ADMIN_HOST>/webhook/github` |
| `UPDATE_WEBHOOK_SECRET` | `GITHUB_WEBHOOK_SECRET` from `/etc/pingora-proxy/webhook.env` |

To deploy on demand, run **Actions → Update server → Run workflow** and leave
the tag empty for the latest release or enter a specific `v*` tag. From the
server itself, `sudo /usr/local/sbin/pingora-update` does the same. In the
admin UI, the **System** tab has an **Upgrade to latest** button backed by
`POST /api/system/upgrade`. It also lists the remote GitHub releases
(`GET /api/system/releases`, repository override via `UPDATE_REPO`) and can
install a specific tag.

### Install the control plane

```bash
sudo ./target/release/pingora-proxy install
```

Set at minimum:

```ini
ADMIN_HOST=proxy-admin.example.com
ALLOWED_EMAILS=you@example.com
SESSION_SECRET=<32-byte-random-hex>
DB_FILE=/etc/pingora-proxy/pingora.db
WG_ENDPOINT=203.0.113.10:51821
```

In Google Cloud Console, add:

- Authorized JavaScript origin: `https://proxy-admin.example.com`
- Authorized redirect URI: `https://proxy-admin.example.com/auth/callback`

Start the service:

```bash
sudo systemctl enable --now pingora-proxy
```

Optional cache and request-log tuning:

```ini
CACHE_ENABLED=1
# CACHE_ENABLED=1
CACHE_MAX_BYTES=33554432
CACHE_MAX_OBJECT_BYTES=2097152
CACHE_MAX_TTL_SECS=86400
CACHE_NEGATIVE_TTL_SECS=60
CONNECTION_LOG_QUEUE=1024
# CONNECTION_LOG_DISABLED=1
# CONNECTION_LOG_SAMPLE=10
# Per-stream compression windows; raise for better ratio on large files.
BROTLI_LGWIN=19
ZSTD_WINDOW_LOG=19
```

### S3 L2 cache

Selected static responses can be copied to S3 and served from S3 when the
in-memory cache misses. The home origin is then only hit on a cold cache.

The cache has its own configuration section. Open **S3 Cache** in the admin UI,
or write the `s3_cache` section to the control-plane database. The same section
is mirrored to `/etc/pingora-proxy/s3-cache.json` (mode `0600`) for bootstrap
and backup. Environment variables are not used.

```json
{
  "enabled": true,
  "bucket": "my-proxy-cache",
  "region": "ap-southeast-1",
  "prefix": "pingora-cache",
  "endpoint": "",
  "cdn_base_url": "https://cdn.example.com",
  "path_style": false,
  "access_key": "<cache-writer-key>",
  "secret_key": "<cache-writer-secret>",
  "session_token": "",
  "ttl_secs": 86400,
  "max_object_bytes": 4194304,
  "hosts": ["pdf.example.com", "n8n.example.com"],
  "paths": ["/assets", "/public/static"],
  "extensions": [".js", ".css", ".woff2", ".png"]
}
```

Saving the section validates it and swaps the live cache without a restart.
Keep the bucket private: the proxy signs every upload, and cached objects are
only responses the origin already marked as shared-cacheable. S3-selected hosts
skip the memory cache and are served from the L2 object (or origin on a miss),
which keeps large assets out of RAM. Only responses that already pass the cache
policy are uploaded. Each content encoding is stored as a separate object.
Uploads run asynchronously and never delay the client response. A short
negative cache prevents a cold asset from causing an S3 request storm.

Each route row has a **Purge cache** button. It drops the host's memory entries
and deletes its S3 objects under `prefix/<host>/`; the cache credentials
therefore need `s3:DeleteObject` and `s3:ListBucket`. When `cdn_base_url` is
set, CloudFront can keep serving a purged object until its edge TTL expires.

Set `cdn_base_url` to a CloudFront distribution whose origin is this bucket.
The proxy then reads L2 objects from CloudFront instead of S3, so S3 egress
drops to zero and CloudFront's free tier applies. Keep the distribution public
for the cache prefix, use an Origin Access Control for the private bucket, and
disable automatic compression because the proxy stores one object per
encoding. Set the error-caching minimum TTL to 0 so a freshly uploaded object
is visible immediately. Leave `cdn_base_url` empty to read directly from S3.

The proxy identifies itself as `pingora-proxy/<version>`. CloudFront rejects
requests without a `User-Agent`, and a WAF in front of the distribution may do
the same, so allow that agent. A 403 answered by CloudFront itself (rather than
by S3) is counted as an L2 error instead of being treated as a cache miss.
Stored objects get `Cache-Control: public, max-age=<ttl_secs>`, so the edge
expires on the same schedule as the object metadata; when reading through
CloudFront, freshness is taken from the edge's `Age`/`Cache-Control`.

This removes S3 egress, not hub egress. Clients still connect to the proxy.
The proxy only asks CloudFront for objects that missed the in-memory cache, so
hot assets never leave the hub.

```text
CloudFront origin: my-proxy-cache.s3.ap-southeast-1.amazonaws.com
Origin access:     Origin access control (OAC)
Cache policy:      forwards Accept-Encoding, CachesOptimized
Compression:       off
Alternate domain:  cdn.example.com
```

The bucket policy only needs to trust the distribution:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Principal": {"Service": "cloudfront.amazonaws.com"},
      "Action": "s3:GetObject",
      "Resource": "arn:aws:s3:::my-proxy-cache/pingora-cache/*",
      "Condition": {
        "StringEquals": {
          "AWS:SourceArn": "arn:aws:cloudfront::<account-id>:distribution/<distribution-id>"
        }
      }
    }
  ]
}
```

Minimum IAM policy for the cache prefix:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
      "Resource": "arn:aws:s3:::my-proxy-cache/pingora-cache/*"
    },
    {
      "Effect": "Allow",
      "Action": ["s3:ListBucket"],
      "Resource": "arn:aws:s3:::my-proxy-cache",
      "Condition": {
        "StringLike": {"s3:prefix": ["pingora-cache/*"]}
      }
    }
  ]
}
```

`s3:ListBucket` makes a missing object return `404` instead of `403`. The proxy
treats both as a miss. S3 storage and egress are billed by AWS, so keep the
bucket in the same region as the proxy. S3 metrics are exposed as
`pingora_s3_cache_hits_total`, `pingora_s3_cache_misses_total`,
`pingora_s3_cache_puts_total`, and `pingora_s3_cache_errors_total`.

### Add a node

1. Open **Edge Nodes → Add Node**.
2. Enter a name, WireGuard IP, SSH user/port, and optional public host.
3. The control plane creates the WireGuard peer and shows a one-time command:

```bash
curl -fsSL https://proxy-admin.example.com/node-enroll/<token>.sh | sudo bash
```

4. Run it on the new machine. It installs `wireguard-tools` if needed, writes
   `/etc/wireguard/wg0.conf`, enables `wg-quick@wg0`, installs the control-plane
   SSH key for the configured user, and prints `wg show`.
5. Add routes pointing at the node's WireGuard address and service ports.

The Pingora node agent is only needed for static serving and agent-based
management. See [node-deployment.md](docs/node-deployment.md) for the optional
agent path, multi-node load balancing, and WireGuard troubleshooting.

---

## Management targets

The WireGuard, Docker, and Terminal tabs share a target picker:

| Target | API path | Needs |
|---|---|---|
| Control plane | `/api/docker`, `/api/terminal/*` | Docker socket / PTY permissions on the control plane |
| Registered node with SSH | `/api/manage/*?node=<id>` | SSH user/port from the node record; Docker and terminal use SSH |
| Registered node without SSH | `/api/manage/*?node=<id>` | Pingora node agent on `wg_ip:port` |
| WireGuard peer | `/api/manage/*?peer=<wg_ip>` | Pingora node agent on the peer, normally `:18080` |

The control plane restricts `/node-api/manage/*` on a node to `CONTROL_WG_IP`
and only allows management targets that exist in the WireGuard table.

---

## Repository map

```text
src/
├── main.rs          process entry, Pingora listeners, module wiring
├── proxy.rs         ProxyHttp implementation and request lifecycle
├── admin.rs         OAuth, admin APIs, embedded UI, public node endpoints
├── config.rs        UpstreamConfig, OAuth config, route/user loading
├── store.rs         SQLite store and legacy JSON import
├── nodes.rs         node registry, tokens, TCP liveness, node routes
├── wireguard.rs     WireGuard status, peer add/remove, enrollment config
├── enroll.rs        one-time enrollment scripts and token store
├── node_manage.rs   node/peer management proxy and local node endpoints
├── docker.rs        Docker CLI wrapper
├── terminal.rs      PTY session manager
├── compress.rs      gzip/deflate/Brotli/Zstd negotiation
├── obs.rs           private connection logs and search
├── tasks.rs         ClickHouse relay and certificate renewal watcher
├── cli.rs           interactive installer/configure TUI
└── nginx_import.rs  best-effort Nginx route importer

frontend/src/
├── routes/+page.svelte        UI shell and tab switching
├── lib/features/routes/routes.ts              route drafts, validation, serialization
└── lib/features/            Sidebar, tabs, editors, terminal, Docker, WG

deploy/
├── build-bundle.sh            optional node agent bundle
├── install-node.sh            install the optional node agent
├── pingora-node-sync.sh       pull node routes from the control plane
├── wg-transport.sh            direct/wstunnel WireGuard transport switch
└── *.service, *.timer         systemd units
```

---

## Documentation

- [Architecture guide](docs/architecture/README.md) — short, ordered parts.
- [Multi-node deployment and WireGuard](docs/node-deployment.md) — topology,
  enrollment, agent install, load balancing, troubleshooting.
- [Operations](docs/architecture/06-operations.md) — deployment, tests,
  extension recipes, limitations.

---

## Security notes

- The admin UI and APIs are protected by Google OAuth and an email allowlist.
- Admin mutations check the browser `Origin` when present.
- WireGuard private and preshared keys are returned only inside a one-time
  enrollment script; they are not stored in the admin API response.
- Node management endpoints on an edge node accept only `CONTROL_WG_IP`.
- SQLite files and generated peer metadata are created with `0600`.
- Keep `/etc/pingora-proxy/*.env`, the SQLite database, and WireGuard config
  files private.
