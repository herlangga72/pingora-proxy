#!/usr/bin/env bash
# Pull the node's local route table from the control plane and apply it.
# Runs as root from pingora-node-sync.timer.
set -euo pipefail

ENV_FILE="${ENV_FILE:-/etc/pingora-proxy/node.env}"
[ -r "$ENV_FILE" ] || exit 0
set -a
# shellcheck disable=SC1090
. "$ENV_FILE"
set +a

[ -n "${NODE_CONFIG_URL:-}" ] || exit 0
[ -n "${NODE_CONFIG_TOKEN:-}" ] || exit 0

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT

curl -fsS --max-time 10 \
    -H "Authorization: Bearer $NODE_CONFIG_TOKEN" \
    -H "X-Node-Hostname: $(hostname)" \
    -H "X-Node-Version: ${NODE_VERSION:-unknown}" \
    -H "X-Node-Wg-Ip: ${NODE_WG_IP:-}" \
    -H "X-Node-Port: ${NODE_PORT:-}" \
    "$NODE_CONFIG_URL" -o "$tmp"

python3 -m json.tool "$tmp" >/dev/null

routes_file="${ROUTES_FILE:-/etc/pingora-proxy/routes.json}"
if ! cmp -s "$tmp" "$routes_file"; then
    install -m 0644 "$tmp" "$routes_file"
    systemctl try-restart "${NODE_SYNC_SERVICE:-pingora-node.service}"
fi
