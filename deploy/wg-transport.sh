#!/usr/bin/env bash
# Switch the home node between direct WireGuard UDP and the wstunnel TLS
# fallback. Run as root on the node.
set -euo pipefail

MODE="${1:-}"
NETDEV="${NETDEV:-/etc/systemd/network/90-homelab-server.netdev}"
PEER="QQoHKdRTrpvIs12zOqZ41cRdUduhQDyTk2jyzNONYGA="
DIRECT="203.0.113.10:51821"
TLS="127.0.0.1:51822"

case "$MODE" in
    tls)
        ENDPOINT="$TLS"
        systemctl enable --now wstunnel-tls-client.service >/dev/null 2>&1 || true
        ;;
    direct)
        ENDPOINT="$DIRECT"
        ;;
    status)
        wg show homelab-server
        exit 0
        ;;
    *)
        echo "usage: $0 direct|tls|status" >&2
        exit 1
        ;;
esac

cp -a "$NETDEV" "$NETDEV.pre-transport"
python3 - "$NETDEV" "$ENDPOINT" <<'PY'
import sys
path, endpoint = sys.argv[1], sys.argv[2]
lines = open(path).read().splitlines()
found = False
out = []
for line in lines:
    if line.strip().startswith("Endpoint="):
        out.append(f"Endpoint={endpoint}")
        found = True
    else:
        out.append(line)
if not found:
    raise SystemExit("Endpoint= line not found in netdev")
open(path, "w").write("\n".join(out) + "\n")
PY

wg set homelab-server peer "$PEER" endpoint "$ENDPOINT"
echo "transport=$MODE endpoint=$ENDPOINT"
wg show homelab-server | sed -n '1,15p'
