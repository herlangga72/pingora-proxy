#!/usr/bin/env bash
# Install Prometheus on the control plane and wire it to the node registry.
# Run as root on the control plane.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }

if ! command -v prometheus >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1; then
    DEBIAN_FRONTEND=noninteractive apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y prometheus
fi

install -m 0644 "$SCRIPT_DIR/prometheus.yml" /etc/prometheus/prometheus.yml
install -m 0755 "$SCRIPT_DIR/prometheus-node-sync.sh" /usr/local/bin/pingora-prometheus-nodes
install -m 0644 "$SCRIPT_DIR/prometheus-node-sync.service" /etc/systemd/system/prometheus-node-sync.service
install -m 0644 "$SCRIPT_DIR/prometheus-node-sync.timer" /etc/systemd/system/prometheus-node-sync.timer
install -d -m 0755 /etc/prometheus /var/lib/prometheus
chown -R prometheus:prometheus /var/lib/prometheus /var/log/prometheus 2>/dev/null || true
chmod 0755 /var/lib/prometheus /var/log/prometheus 2>/dev/null || true

# Cockpit already owns 9090; keep Prometheus on loopback and use 9091.
cat > /etc/default/prometheus <<'ENV'
ARGS="--config.file=/etc/prometheus/prometheus.yml --storage.tsdb.path=/var/lib/prometheus --web.listen-address=127.0.0.1:9091"
ENV

systemctl daemon-reload
systemctl enable prometheus >/dev/null 2>&1 || true
systemctl restart prometheus
systemctl enable --now prometheus-node-sync.timer
/usr/local/bin/pingora-prometheus-nodes

echo "Prometheus is on 127.0.0.1:9091; targets:"
cat /etc/prometheus/pingora-nodes.json
