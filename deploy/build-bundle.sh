#!/usr/bin/env bash
# Build a single deployable artifact for a headless edge node.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
cargo build --release

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

install -m 0755 target/release/pingora-proxy "$stage/pingora-proxy"
install -m 0755 deploy/install-node.sh "$stage/install-node.sh"
install -m 0755 deploy/pingora-node-sync.sh "$stage/pingora-node-sync.sh"
install -m 0755 deploy/wg-transport.sh "$stage/wg-transport.sh"
install -m 0644 deploy/pingora-node-sync.service "$stage/pingora-node-sync.service"
install -m 0644 deploy/pingora-node-sync.timer "$stage/pingora-node-sync.timer"
install -m 0644 deploy/node.env.example "$stage/node.env.example"

tar -C "$stage" -czf pingora-node.tar.gz .
echo "built $ROOT/pingora-node.tar.gz"
