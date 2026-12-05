#!/usr/bin/env bash
# Install a Pingora edge node next to an existing web server.
# Run as root on the node; the release binary is expected at $BIN_SRC.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_SRC="${BIN_SRC:-$SCRIPT_DIR/pingora-proxy}"
NODE_LISTEN="${NODE_LISTEN:-10.8.0.2:18080}"
NODE_HOST="${NODE_HOST:-}"
STATIC_ROOT="${STATIC_ROOT:-/srv/pingora-node}"
NODE_USER="${NODE_USER:-pingora}"
NODE_CONFIG_URL="${NODE_CONFIG_URL:-https://proxy-admin.example.com/node-api/config}"
NODE_CONFIG_TOKEN="${NODE_CONFIG_TOKEN:-}"
NODE_SYNC_SERVICE="${NODE_SYNC_SERVICE:-pingora-node.service}"
NODE_WG_IP="${NODE_LISTEN%:*}"
NODE_PORT="${NODE_LISTEN##*:}"
NODE_VERSION="${NODE_VERSION:-edge}"
NODE_NAME="${NODE_NAME:-${NODE_HOST:-$(hostname)}}"

[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
[ -x "$BIN_SRC" ] || { echo "missing release binary: $BIN_SRC" >&2; exit 1; }

install -m 0755 "$BIN_SRC" /usr/local/bin/pingora-proxy
install -d -m 0755 /etc/pingora-proxy
install -d -o "$NODE_USER" -g "$NODE_USER" -m 0755 "$STATIC_ROOT"
install -d -o "$NODE_USER" -g "$NODE_USER" -m 0750 /var/log/pingora-proxy

if [ ! -f /etc/pingora-proxy/node.env ]; then
    secret="$(openssl rand -hex 32)"
    cat > /etc/pingora-proxy/node.env <<EOF
LISTEN_HTTP=$NODE_LISTEN
LISTEN_HTTPS=
TLS_ENABLED=0
ROUTES_FILE=/etc/pingora-proxy/routes.json
ADMIN_HOST=node-admin.invalid
SESSION_SECRET=$secret
DISABLE_CLICKHOUSE=1
DISABLE_CERT_RENEWAL=1
TRUST_FORWARDED_PROTO=1
NODE_WG_IP=$NODE_WG_IP
NODE_PORT=$NODE_PORT
NODE_VERSION=$NODE_VERSION
NODE_NAME=$NODE_NAME
NODE_CONFIG_URL=$NODE_CONFIG_URL
NODE_CONFIG_TOKEN=$NODE_CONFIG_TOKEN
NODE_SYNC_SERVICE=$NODE_SYNC_SERVICE
CONTROL_WG_IP=10.8.0.1
CONNECTION_LOG_DIR=/var/log/pingora-proxy
CONNECTION_LOG_RETENTION_DAYS=7
CONNECTION_LOG_BODIES=0
RUST_LOG=info
EOF
    chmod 0600 /etc/pingora-proxy/node.env
fi

# Existing node installs keep their token; add new observability defaults.
ensure_env() {
    grep -q "^$1=" /etc/pingora-proxy/node.env || echo "$1=$2" >> /etc/pingora-proxy/node.env
}
ensure_env NODE_NAME "$NODE_NAME"
ensure_env CONTROL_WG_IP 10.8.0.1
ensure_env CONNECTION_LOG_DIR /var/log/pingora-proxy
ensure_env CONNECTION_LOG_RETENTION_DAYS 7
ensure_env CONNECTION_LOG_BODIES 0
ensure_env STRIP_RESPONSE_HEADERS "x-tag,x-node-tag,x-node-id,x-connection-id,x-request-id,server,x-powered-by"

if [ "${ENABLE_NODE_EXPORTER:-1}" = "1" ]; then
    if ! command -v prometheus-node-exporter >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1; then
        DEBIAN_FRONTEND=noninteractive apt-get update -qq || true
        DEBIAN_FRONTEND=noninteractive apt-get install -y -qq prometheus-node-exporter || true
    fi
    if command -v prometheus-node-exporter >/dev/null 2>&1; then
        cat > /etc/default/prometheus-node-exporter <<EOF
ARGS="--web.listen-address=${NODE_WG_IP}:9100"
EOF
        systemctl enable prometheus-node-exporter >/dev/null 2>&1 || true
        systemctl restart prometheus-node-exporter >/dev/null 2>&1 || true
    fi
fi

if [ -n "$NODE_HOST" ]; then
    cat > /etc/pingora-proxy/routes.json <<EOF
{
  "$NODE_HOST": {
    "addr": "127.0.0.1:1",
    "static_root": "$STATIC_ROOT"
  }
}
EOF
else
    echo '{}' > /etc/pingora-proxy/routes.json
fi
chmod 0644 /etc/pingora-proxy/routes.json

if [ ! -f "$STATIC_ROOT/index.html" ]; then
    cat > "$STATIC_ROOT/index.html" <<EOF
<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Pingora node</title></head>
<body style="font-family:sans-serif;max-width:40rem;margin:4rem auto">
<h1>Pingora node online</h1>
<p>Node: <strong>$(hostname)</strong></p>
<p>Host: <strong>$NODE_HOST</strong></p>
<p>Listener: <strong>$NODE_LISTEN</strong></p>
</body>
</html>
EOF
    chown "$NODE_USER:$NODE_USER" "$STATIC_ROOT/index.html"
fi

cat > /etc/systemd/system/pingora-node.service <<EOF
[Unit]
Description=Pingora Edge Node
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=$NODE_USER
Group=$NODE_USER
EnvironmentFile=/etc/pingora-proxy/node.env
ExecStart=/usr/local/bin/pingora-proxy
Restart=always
RestartSec=2
LimitNOFILE=65536
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable --now pingora-node.service
systemctl restart pingora-node.service

SYNC_SRC="$SCRIPT_DIR"
[ -f "$SYNC_SRC/pingora-node-sync.sh" ] || SYNC_SRC=/tmp
if [ -f "$SYNC_SRC/pingora-node-sync.sh" ]; then
    install -m 0755 "$SYNC_SRC/pingora-node-sync.sh" /usr/local/bin/pingora-node-sync
    install -m 0644 "$SYNC_SRC/pingora-node-sync.service" /etc/systemd/system/pingora-node-sync.service
    install -m 0644 "$SYNC_SRC/pingora-node-sync.timer" /etc/systemd/system/pingora-node-sync.timer
    systemctl daemon-reload
    systemctl enable --now pingora-node-sync.timer
fi

if [ -f "$SCRIPT_DIR/wg-transport.sh" ]; then
    install -m 0755 "$SCRIPT_DIR/wg-transport.sh" /usr/local/bin/wg-transport
fi

systemctl --no-pager status pingora-node.service | head -12
