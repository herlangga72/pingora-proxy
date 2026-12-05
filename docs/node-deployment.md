# Multi-Node Deployment and the WireGuard Backbone

This document describes the control-plane / edge-node model used by PingoraOS:

- one public **control plane** (DigitalOcean) terminates TLS, issues certificates,
  owns DNS-facing routes, and manages nodes;
- many **headless edge nodes** (home servers, VPS, lab boxes) join over WireGuard;
- the control plane load-balances public hostnames across node backends;
- adding a node enrolls a WireGuard peer and returns a one-time command;
- the Pingora agent is optional: plain services are reached over the tunnel,
  while the agent adds static serving and local route publishing.

The goal is a reusable backbone: enroll a machine with one command, point a
route at one of its WireGuard-reachable service ports, and it becomes a routable
backend in minutes.

## Topology

```mermaid
flowchart LR
    U[Internet client] -->|TLS 1.3 + X25519MLKEM768| E[Control plane / edge<br/>203.0.113.10]
    E -->|HTTP over WireGuard<br/>10.8.0.1 -> 10.8.0.2:18080| A[Node A<br/>home-node]
    E -->|HTTP over WireGuard<br/>10.8.0.1 -> 10.8.0.2:18081| B[Node B<br/>second listener/node]
    E -->|localhost| L[Control-plane services]
    A --> S1[Local Docker services<br/>127.0.0.1:5000, :4000, ...]
    B --> S2[Local services]
    A -. pull /node-api/config every 30s .-> E
```

Public DNS is a wildcard (`*.example.com`) to the control plane. The
wildcard certificate lives only on the control plane. Nodes only need to serve
plain HTTP on the WireGuard address; TLS is terminated once at the edge.

The reference deployment currently runs the outer WireGuard transport through
the `wstunnel` TLS fallback (port 8444), so DPI sees TLS rather than the
WireGuard handshake. The inner HTTP hop and node listener are unchanged.

## Reference deployment

| Role | Value |
|---|---|
| Control plane | `control-plane`, `203.0.113.10` |
| WireGuard server | `wg0`, `10.8.0.1/20`, UDP `51821` |
| Home node | `home-node`, `10.8.0.2/32` |
| Node listeners | `10.8.0.2:18080` (A), `10.8.0.2:18081` (B) |
| Public node route | `node.example.com` |
| Public LB route | `lb.example.com` -> A + B |
| Edge TLS | TLS 1.3, `X25519MLKEM768` hybrid PQ + ECDSA cert |
| WireGuard PSK | enabled on the control-plane <-> home-node peer |
| Node transport | HTTP inside WireGuard; outer transport currently `wstunnel` over WSS/TLS |

## Recommended: WireGuard-only node enrollment

The control plane can enroll a node without installing the Pingora agent.
Adding a node creates the WireGuard peer, allocates the address, stores the
peer, and returns a one-time command:

```bash
curl -fsSL https://proxy-admin.example.com/node-enroll/<token>.sh | sudo bash
```

What the one-time script does:

1. Refuses to run unless it is root.
2. Installs `wireguard-tools` with `apt-get` or `dnf` if `wg` is missing.
3. Writes `/etc/wireguard/wg0.conf` with the generated private key, PSK,
   control-plane endpoint, and `10.8.0.0/20` allowed IPs.
4. Enables and starts `wg-quick@wg0`.
5. Installs the control-plane SSH public key for the configured SSH user and
   enables the SSH service.
6. Adds a non-root SSH user to the `docker` group when that group exists.
7. Prints `wg show wg0` and a completion message.

The URL is valid for one hour and exactly one download. Reusing it returns
`410 Gone`. The private key and PSK live only in that script; they are not
returned by the admin API.

The control plane keeps its SSH private key at
`/etc/pingora-proxy/ssh/id_ed25519` (override with `SSH_KEY_FILE`). Docker and
terminal actions on a registered node use SSH when the node record has an SSH
user; otherwise they fall back to the Pingora node agent.

After enrollment, the node is a normal WireGuard peer. Add routes in the
control plane that point to its reachable services, for example:

```json
{
  "app.example.com": {
    "addr": "10.8.0.3:3000",
    "wireguard": true,
    "description": "Application service on node B"
  }
}
```

The agent is only needed if that node should serve static files, publish its
own local route table, or accept agent-based Docker/terminal management.

## Optional: one-artifact node agent deployment

Use this when you want the node to run its own Pingora listener on the
WireGuard address (for static roots or node-local routes):

Build the bundle on the machine that has the source and Rust toolchain:

```bash
bash deploy/build-bundle.sh
# produces pingora-node.tar.gz
```

Copy it to the new node and run the installer as root:

```bash
scp pingora-node.tar.gz root@NODE:/tmp/
ssh root@NODE
mkdir -p /tmp/pingora-node && tar -xzf /tmp/pingora-node.tar.gz -C /tmp/pingora-node
cd /tmp/pingora-node

NODE_LISTEN=10.8.0.3:18080 \
NODE_HOST=node3.example.com \
STATIC_ROOT=/srv/pingora-node3 \
NODE_CONFIG_URL=https://proxy-admin.example.com/node-api/config \
NODE_CONFIG_TOKEN='<per-node-token>' \
bash install-node.sh
```

`install-node.sh` installs:

- `/usr/local/bin/pingora-proxy`
- `/etc/pingora-proxy/node.env` (0600)
- `/etc/pingora-proxy/routes.json`
- `/srv/pingora-nodeN/index.html`
- `/etc/systemd/system/pingora-node.service`
- `/usr/local/bin/pingora-node-sync` plus a 30-second timer

The node process runs as `pingora` (override with `NODE_USER`) and binds only
the WireGuard address.

## WireGuard link

### Control plane side

`/etc/wireguard/wg0.conf` (or systemd-networkd equivalent):

```ini
[Interface]
Address = 10.8.0.1/20
ListenPort = 51821
PrivateKey = <server-private-key>
MTU = 1432

[Peer]
PublicKey = <node-public-key>
PresharedKey = <optional-32-byte-psk>
AllowedIPs = 10.8.0.2/32
```

Open only the WireGuard port publicly:

```bash
nft add rule inet filter input udp dport 51821 accept
```

Do **not** expose node ports 18080/18081 publicly.

### Node side (systemd-networkd)

`/etc/systemd/network/90-homelab-server.netdev`:

```ini
[NetDev]
Name=homelab-server
Kind=wireguard
MTUBytes=1432

[WireGuard]
PrivateKey=<node-private-key>
ListenPort=51820

[WireGuardPeer]
PublicKey=<server-public-key>
PresharedKey=<optional-32-byte-psk>
Endpoint=203.0.113.10:51821
AllowedIPs=10.8.0.1/32
PersistentKeepalive=15
```

`/etc/systemd/network/90-homelab-server.network`:

```ini
[Match]
Name=homelab-server

[Network]
Address=10.8.0.2/32

[Route]
Destination=10.8.0.0/20
Scope=link
```

Then:

```bash
systemctl enable --now systemd-networkd
networkctl reconfigure homelab-server
wg show
```

A healthy peer shows `latest handshake` within 15 seconds and non-zero transfer.

### Verify the data path

From the control plane:

```bash
curl -H 'Host: node.example.com' \
     -H 'X-Forwarded-Proto: https' \
     http://10.8.0.2:18080/
```

Expected: `200`, the node landing page.

## Control plane -> node configuration

The edge exposes a token-authenticated endpoint on the admin host:

```text
GET https://proxy-admin.example.com/node-api/config
Authorization: Bearer <NODE_CONFIG_TOKEN>
X-Node-Hostname: <hostname>
X-Node-Version: <version>
X-Node-Wg-Ip: <wireguard-ip>
X-Node-Port: <listener-port>
```

Nodes are stored in SQLite (`DB_FILE`) on the control plane, with
`/etc/pingora-proxy/nodes.json` used only as a one-time legacy import fallback.
Each node has its own ID, token hash, WireGuard address/port and peer identity,
public host, and local route table. The admin UI creates and manages them. The
token selects the node. The pull records hostname, version, and last-seen
metadata.
Independently, the control plane runs a TCP check against every enabled node's
`wg_ip:port` every 15 seconds. The Nodes tab shows `TCP open` or `TCP closed`
plus the check age, and only a recent successful TCP check marks the node
online. On the node, `pingora-node-sync.timer` runs every 30 seconds:

1. reads `NODE_CONFIG_URL` and `NODE_CONFIG_TOKEN` from `node.env`;
2. downloads the JSON;
3. validates it with `python3 -m json.tool`;
4. if it changed, atomically installs `/etc/pingora-proxy/routes.json` and
   restarts `pingora-node.service`.

A node route file maps public hostnames to local services (or static roots):

```json
{
  "node.example.com": {
    "addr": "127.0.0.1:1",
    "static_root": "/srv/pingora-node"
  },
  "app.example.com": {
    "addr": "127.0.0.1:3000",
    "tcp_keepalive": true,
    "idle_timeout_secs": 60
  }
}
```

Change a node's routes once in the control plane; the node applies them within
30 seconds.

### Routes UI

The **Routes** tab opens the editor when a row is clicked or **Add Upstream** is
pressed. The editor has two serving modes as tabs: **Proxy upstream** forwards to
a server, and **Static file server** serves a directory from the edge. A static
route does not need a real upstream address; the proxy stores
`127.0.0.1:1` as a placeholder.

Both modes use section tabs so the editor stays short: **Serving**,
**Compression**, **Limits**, **Access**, and **Headers**. Every
`UpstreamConfig` field is still available: primary address, backends, load
balancing mode, TLS/SNI, protocol, timeouts, keepalive, WireGuard, path prefix
and stripping, request/response headers, body limit, redirects, compression, IP
allow/block lists, rate limit, and static root.

Saves send the complete route object, so editing one field no longer resets
advanced settings. Renaming a host moves the route by creating the new host and
deleting the old one.

### Response compression

Routes can advertise Gzip, Deflate, Brotli, or Zstandard. The edge negotiates
the best encoding the client accepts, streams the compressed body (proxied or
static), removes `Content-Length`, and adds `Content-Encoding` plus
`Vary: Accept-Encoding`.

Compression is skipped when the upstream already encoded the body, the response
is ranged, smaller than 512 bytes, marked `no-transform`, or is not text-like
(HTML, CSS, JS, JSON, XML, SVG, WASM). The legacy `gzip: true` route field still
means Gzip-only, so existing routes keep working without a config change.

### Nodes UI

The admin UI has a **Nodes** tab:

- **Add Node**: name, public host, WireGuard IP, listener port.
- The control plane creates the WireGuard peer, writes named peer metadata,
  adds the node record and public host route, and shows a one-time enrollment
  URL/one-liner plus an optional agent install command.
- The table shows online/offline, TCP check state and age, hostname/version,
  WireGuard interface/name/handshake, route count, and last-seen time.
- **Terminal** and **Docker** jump directly to those tabs with the node target
  preselected.
- **Manage** opens identity, live health, quick terminal/Docker/site actions,
  and a structured editor for the node's local services. Advanced JSON remains
  available behind a disclosure.
- **Disable** stops config pulls and marks the node offline; **Delete** removes
  the record, its public host route, its WireGuard peer, and the peer metadata.

The node bundle is optional and still accepts `NODE_CONFIG_URL`,
`NODE_CONFIG_TOKEN`, `NODE_HOST`, `NODE_LISTEN`, `NODE_WG_IP`, and `NODE_PORT`.

The **System** tab includes a private connection lookup: enter an opaque
connection id, host, or URI and it searches the daily logs on the control plane.

The node environment is:

```ini
NODE_CONFIG_URL=https://proxy-admin.example.com/node-api/config
NODE_CONFIG_TOKEN=<per-node-token>
NODE_WG_IP=10.8.0.3
NODE_PORT=18080
NODE_SYNC_SERVICE=pingora-node.service
NODE_NAME=home-a
CONNECTION_LOG_DIR=/var/log/pingora-proxy
CONNECTION_LOG_RETENTION_DAYS=7
```

## Monitoring and private request logs

Every node exposes Prometheus metrics on its WireGuard listener at `/metrics`.
`install-node.sh` also installs `prometheus-node-exporter`, bound to
`<wg_ip>:9100`. Neither endpoint is reachable from the public internet.

On the control plane:

```bash
sudo bash deploy/install-prometheus-control.sh
```

This installs Prometheus on `127.0.0.1:9091` (Cockpit already owns `9090`) and
uses `/etc/prometheus/pingora-nodes.json`, rendered from SQLite (falling back to
the legacy `nodes.json`) by
`pingora-prometheus-nodes.timer`. Each enabled node contributes two targets:
the Pingora listener and `node_exporter`.

Verify:

```bash
curl -s http://10.8.0.2:18080/metrics | head
curl -s http://10.8.0.2:9100/metrics | head
curl -s http://127.0.0.1:9091/api/v1/targets | python3 -m json.tool | head
```

The metrics endpoint is allowed from loopback/private addresses. To scrape it
from a non-private address, set `METRICS_TOKEN` on the proxy and send
`Authorization: Bearer <token>`.

### Connection IDs and daily logs

The proxy assigns each request an opaque `id`: a SHA-256 hash of node, client,
time, and a random nonce. The hash is **never returned to clients**. It is only
a lookup key in private JSONL logs:

```text
/var/log/pingora-proxy/connections-YYYY-MM-DD.log   # 0600, daily
```

Each line contains the opaque `id`, timestamp, method, host, URI, status,
duration, upstream, redacted request/response headers, any stripped tag
headers, and optional body hash/preview. Look up a request by ID:

```bash
sudo jq -c 'select(.id=="<id>")' /var/log/pingora-proxy/connections-*.log
```

Logs rotate at UTC midnight and files older than
`CONNECTION_LOG_RETENTION_DAYS` (default 7) are deleted. Set
`CONNECTION_LOG_BODIES=1` only when you need body previews and accept that
request bodies may contain secrets.

Upstream identity headers such as `x-tag`, `server`, and `x-powered-by` are
stripped before responses reach clients. The stripped values are recorded in
the private log instead. Override the list with `STRIP_RESPONSE_HEADERS`.

## Public routes and multi-backend load balancing

Routes on the control plane live in SQLite (`DB_FILE`) and are served from an
in-memory `ArcSwap` map. Agent nodes keep their pulled local
`/etc/pingora-proxy/routes.json`.

A single backend:

```json
"node.example.com": {
  "addr": "10.8.0.2:18080",
  "wireguard": true,
  "protocol": "h1"
}
```

Multiple backends with least-connections:

```json
"lb.example.com": {
  "addr": "10.8.0.2:18080",
  "backends": [
    "10.8.0.2:18080",
    "10.8.0.2:18081"
  ],
  "lb_mode": "least_conn",
  "wireguard": true,
  "protocol": "h1",
  "connect_timeout_ms": 5000,
  "read_timeout_ms": 30000,
  "write_timeout_ms": 30000,
  "idle_timeout_secs": 60,
  "tcp_keepalive": true
}
```

Supported LB modes: `round_robin`, `least_conn`, `ip_hash`, `random`.

Add the route through the authenticated admin API/UI. The data plane reloads
immediately; no public-edge restart is needed.

The two listeners above can be two ports on one node (for testing) or two
different WireGuard IPs:

```json
"backends": ["10.8.0.2:18080", "10.8.0.3:18080"]
```

### Multi-node patterns

- **One public host per node:** create a host route whose primary `addr` is the
  node's WireGuard IP and service port.
- **Shared service across nodes:** put each node's address in `backends` and
  use `least_conn` or `round_robin`.
- **Control-plane service:** use a loopback address such as `127.0.0.1:3000`
  and leave `wireguard: false`.
- **Agent-based static node:** point the route at `wg_ip:18080` and configure
  the static root in the node's local route table.

All public hosts still terminate TLS at the control plane. Nodes do not need
public listeners or certificates.

That is the multi-node backbone: add the node in the UI, run its one-time
enrollment command, then add its WireGuard address to routes or backends.

## Connection optimization checklist

### WireGuard / path

| Setting | Value | Why |
|---|---|---|
| WireGuard MTU | `1432` | PPPoE outer MTU is 1492; 1432 avoids fragmentation and PMTU black holes |
| `PersistentKeepalive` | `15` | keeps NAT mapping warm; no reconnect stalls |
| `net.core.rmem_default` / `wmem_default` | `1048576` | 208/256 KB buffers cap a fast tunnel around ~70 Mbps |
| `net.ipv4.tcp_congestion_control` | `bbr` | better throughput/latency on lossy paths |
| `net.core.default_qdisc` | `fq` | pacing for BBR |
| `net.ipv4.tcp_mtu_probing` | `1` | recovers from MTU changes |
| `net.ipv4.tcp_slow_start_after_idle` | `0` | avoids post-idle throughput collapse |

Measured on the reference 100 Mbps PPPoE line:

- raw line: ~91.7 Mbps (~11.46 MB/s)
- WireGuard tunnel: ~87.8 Mbps (~10.98 MB/s)
- overhead: ~4.2% (WireGuard encapsulation)
- 12.5 MB/s is not reachable on a 100 Mbps line; it needs ~115-120 Mbps delivered

### Proxy / node

- **No TLS on the node.** The node is inside WireGuard and is reached only by the
  control plane. Double TLS costs CPU and adds latency without security benefit.
- **Bind the node to the WireGuard IP**, not `0.0.0.0`.
- **Set `TRUST_FORWARDED_PROTO=1`** on headless nodes; the edge already sets
  `X-Forwarded-Proto: https`, so the node does not redirect to an HTTPS listener
  it does not have.
- **`protocol: "h1"`** for HTTP/1.1 keepalive to nodes. Enable h2 only when the
  upstream benefits; h1 is simpler and cheaper for many small services.
- **`tcp_keepalive: true`** and an `idle_timeout_secs` high enough to reuse
  upstream connections (60s is a good default).
- **`least_conn`** when nodes/services have unequal capacity; `round_robin` for
  identical replicas.
- **`GRACE_PERIOD_SECONDS=10`** on the control plane so systemd restarts do not
  wait Pingora's 300-second default.
- **Disable unused node features**:
  `DISABLE_CLICKHOUSE=1`, `DISABLE_CERT_RENEWAL=1`, `TLS_ENABLED=0`.
- **Direct UDP is still the fastest path.** `wstunnel` adds TCP/TLS framing, but
  the measured fallback cost on the reference line was small: 83.2 Mbps versus
  87.8 Mbps direct (~5%). Use the TLS fallback when stealth matters more than
  the last few percent.

### Post-quantum and DPI

Two separate concerns:

1. **Post-quantum key exchange (implemented at the edge).**
   The edge negotiates TLS 1.3 with `X25519MLKEM768` by default on OpenSSL 3.5+.
   Verify:

   ```bash
   openssl s_client -connect node.example.com:443 \
     -servername node.example.com -brief </dev/null
   # Negotiated TLS1.3 group: X25519MLKEM768
   ```

   This protects the client-to-edge key exchange against future quantum
   decryption. The certificate is still classical (ECDSA), so authentication is
   not fully post-quantum; ML-DSA certificates are a later upgrade.

2. **WireGuard link.**
   Standard WireGuard uses X25519. Add a high-entropy 32-byte `PresharedKey` to
   both peers for a symmetric post-quantum hedge (the PSK is mixed into the
   handshake). This does **not** change the packet shape.

   ```bash
   wg genpsk > /etc/wireguard/node.psk
   chmod 600 /etc/wireguard/node.psk
   # add PresharedKey = ... to both peers, then reload
   ```

   The reference deployment has this PSK enabled. Important ordering: apply the
   new PSK to **both** ends in the same maintenance window. On the control plane,
   writing `/etc/wireguard/wg0.conf` can cause `wg-quick@wg0` to reload and apply
   the PSK immediately; if the node still has no PSK, the tunnel drops until the
   node side is updated. Stage both configs first, then apply the node (or use
   `wg set ... preshared-key` on both).

3. **ISP/DPI visibility.**
   Post-quantum crypto does not hide traffic. Direct WireGuard UDP is
   fingerprintable. To make the transport look like ordinary encrypted traffic,
   use an obfuscated WireGuard fork (AmneziaWG) or a TLS tunnel (wstunnel over
   TLS 1.3, ideally with ECH). That trade-off is latency/throughput versus
   stealth. The recommended order:

   - normal path: WireGuard + PSK (fastest);
   - stealth path: `wstunnel` over WSS/TLS (active in the reference deployment);
   - blocked path: AmneziaWG with junk/padding (WireGuard-like performance).

## Obfuscated TLS fallback (`wstunnel`)

The fallback is a real TLS 1.3 endpoint, not plain WebSocket:

- control plane: `wstunnel server wss://0.0.0.0:8444`, wildcard certificate,
  `--restrict-to 127.0.0.1:51821`, and a secret upgrade path prefix;
- node: `wstunnel client -L udp://127.0.0.1:51822:127.0.0.1:51821?timeout_sec=0`,
  `wss://tunnel.example.com:8444`, `--tls-verify-certificate`;
- firewall: `tcp dport 8444 accept` on the control plane;
- outer TLS: TLS 1.3, `X25519MLKEM768` (verified with `openssl s_client`);
- throughput: 83.2 Mbps fallback vs 87.8 Mbps direct on the reference line.

Server unit (`/etc/systemd/system/wstunnel-tls-server.service`):

```ini
[Service]
ExecStart=/usr/local/bin/wstunnel server wss://0.0.0.0:8444 \
  --tls-certificate /etc/letsencrypt/live/example.com-0001/fullchain.pem \
  --tls-private-key /etc/letsencrypt/live/example.com-0001/privkey.pem \
  --restrict-to 127.0.0.1:51821 \
  --restrict-http-upgrade-path-prefix <secret-path> \
  --log-lvl INFO
Restart=always
RestartSec=2
```

Client unit (`/etc/systemd/system/wstunnel-tls-client.service`):

```ini
[Service]
ExecStart=/usr/local/bin/wstunnel client \
  -L 'udp://127.0.0.1:51822:127.0.0.1:51821?timeout_sec=0' \
  -P <secret-path> --tls-verify-certificate --log-lvl INFO \
  wss://tunnel.example.com:8444
Restart=always
RestartSec=2
```

Switch transports on the node (root):

```bash
wg-transport tls      # direct WG -> 127.0.0.1:51822 -> wstunnel WSS
wg-transport direct   # restore 203.0.113.10:51821 direct UDP
wg-transport status
```

`wg-transport` updates both the live WireGuard peer and
`/etc/systemd/network/90-homelab-server.netdev`, so the choice survives reboot.
The wstunnel server reloads the certificate automatically when it changes.

SNI is still visible as `tunnel.example.com`; ECH is not configured because
there is no HTTPS ECH record for the name. `wstunnel` supports
`--tls-ech-enable` on the client once an ECHConfigList is published in DNS.
For a hardened deployment, add mTLS (`--tls-client-ca-certs`) and keep the
upgrade path prefix secret out of logs.

## Adding a new node

1. Open **Edge Nodes → Add Node** and enter the next free WireGuard address
   (`10.8.0.3`), a name, and an optional public host.
2. Copy the one-time command and run it on the new machine. It creates and
   starts the WireGuard interface.
3. Add routes that point at the node's services, or add the node address to an
   existing route's `backends` list:

   ```json
   "backends": ["10.8.0.2:18080", "10.8.0.3:18080"]
   ```

4. If you need static serving or agent-based management, install the optional
   node bundle with `NODE_HOST`, `NODE_LISTEN`, and `NODE_CONFIG_TOKEN`.
5. Verify:

   ```bash
   curl -H 'Host: node3.example.com' \
        -H 'X-Forwarded-Proto: https' \
        http://10.8.0.3:18080/
   curl -sk https://lb.example.com/
   wg show
   ```

## Troubleshooting

| Symptom | Check |
|---|---|
| `301` from a node | Node lacks `TRUST_FORWARDED_PROTO=1`, or the edge is not sending `X-Forwarded-Proto: https` |
| `502` from the edge | Node listener not running, wrong WG IP/port, or node firewall blocking the control-plane IP |
| `401` on `/node-api/config` | Node token is wrong, disabled, or the record was deleted |
| Node sync does not apply | `systemctl start pingora-node-sync.service`; read `journalctl -u pingora-node-sync`; check DNS/TLS to the admin host |
| Prometheus target is down | Check the node's `pingora-node`/`prometheus-node-exporter` services and that the WG address is reachable; run `/usr/local/bin/pingora-prometheus-nodes` after registry changes |
| `/metrics` returns 500 | The node is still running an older binary; redeploy the release |
| `/metrics` returns 404 from the internet | Expected: metrics are restricted to private/loopback clients |
| WireGuard handshake missing | Endpoint, public keys, PSK mismatch, or UDP `51821` blocked |
| Tunnel dropped right after editing `wg0.conf` | `wg-quick` reloaded and applied a PSK the peer does not have yet; update the peer PSK or restore `wg0.conf.pre-psk` |
| Throughput caps near ~70 Mbps | Raise `rmem_default`/`wmem_default`; check MTU and BBR |
| Restart hangs for minutes | Set `GRACE_PERIOD_SECONDS=10` (old builds default to 300s) |

## Security notes

- Keep `/etc/pingora-proxy/*.env`, the SQLite database, the legacy JSON
  fallback, and WireGuard private/PSK files at `0600`.
- Bind node listeners to the WireGuard address only.
- Firewall the node port so only `10.8.0.1` can reach it.
- SQLite stores only node token hashes; plaintext tokens are returned once in
  the optional agent install command. Treat that command as a secret.
- One-time enrollment URLs contain the WireGuard private key. They work once,
  expire after one hour, and must not be pasted into logs or tickets.
- Do not expose the admin host without OAuth/2FA; the node API has its own
  per-node bearer token and should still be restricted to the tunnel/edge.
- Prometheus listens on `127.0.0.1:9091`; `node_exporter` and the Pingora
  `/metrics` endpoint bind only to the WireGuard address. Do not publish them.
- Connection logs contain request metadata and are `0600`. They rotate daily and
  are pruned after `CONNECTION_LOG_RETENTION_DAYS`. The opaque connection `id`
  is a private lookup key, never a client-visible header.
