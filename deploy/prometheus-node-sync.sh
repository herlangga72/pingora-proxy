#!/usr/bin/env bash
# Render Prometheus file_sd targets from the node registry.
set -euo pipefail

NODES_FILE="${NODES_FILE:-/etc/pingora-proxy/nodes.json}"
OUT="${PROMETHEUS_NODES_FILE:-/etc/prometheus/pingora-nodes.json}"

python3 - "$NODES_FILE" "$OUT" <<'PY'
import json
import os
import sys

nodes_file, out_file = sys.argv[1], sys.argv[2]
try:
    with open(nodes_file, encoding="utf-8") as fh:
        nodes = json.load(fh)
except (FileNotFoundError, json.JSONDecodeError):
    nodes = {}

groups = []
for node in nodes.values():
    if not node.get("enabled", True):
        continue
    wg_ip = (node.get("wg_ip") or "").strip()
    if not wg_ip:
        continue
    name = node.get("name") or node.get("id") or "node"
    port = int(node.get("port") or 18080)
    labels = {"node": name, "role": "pingora"}
    groups.append({"targets": [f"{wg_ip}:{port}"], "labels": labels})
    labels = {"node": name, "role": "node_exporter"}
    groups.append({"targets": [f"{wg_ip}:9100"], "labels": labels})

directory = os.path.dirname(out_file) or "."
os.makedirs(directory, exist_ok=True)
tmp = f"{out_file}.tmp.{os.getpid()}"
with open(tmp, "w", encoding="utf-8") as fh:
    json.dump(groups, fh, indent=2)
    fh.write("\n")
os.chmod(tmp, 0o644)
os.replace(tmp, out_file)
PY
