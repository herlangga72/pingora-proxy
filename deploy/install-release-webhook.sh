#!/bin/sh
# Install the GitHub release webhook receiver on the control plane.
# Run as root from a checkout of the repository:
#   sudo deploy/install-release-webhook.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)

if [ "$(id -u)" -ne 0 ]; then
	echo "run as root" >&2
	exit 1
fi

install -m 0755 "$here/github-release-webhook.py" /usr/local/sbin/pingora-release-webhook
install -m 0755 "$here/update-from-release.sh" /usr/local/sbin/pingora-update
install -m 0644 "$here/github-release-webhook.service" /etc/systemd/system/github-release-webhook.service

mkdir -p /etc/pingora-proxy
env_file=/etc/pingora-proxy/webhook.env
if [ ! -f "$env_file" ]; then
	secret=$(openssl rand -hex 32)
	umask 077
	cat > "$env_file" <<EOF
GITHUB_WEBHOOK_SECRET=$secret
WEBHOOK_HOST=127.0.0.1
WEBHOOK_PORT=8099
WEBHOOK_PATH=/webhook/github
UPDATE_SCRIPT=/usr/local/sbin/pingora-update
UPDATE_LOCK=/run/pingora-update.lock
EOF
	chmod 0600 "$env_file"
	echo "Created $env_file with a generated secret:"
	echo "  $secret"
fi

systemctl daemon-reload
systemctl enable --now github-release-webhook.service
systemctl --no-pager status github-release-webhook.service

cat <<'EOF'

Next steps:
1. Put the secret in GitHub under Settings -> Secrets and variables -> Actions:
   - UPDATE_WEBHOOK_URL    public URL that reaches /webhook/github on this host
   - UPDATE_WEBHOOK_SECRET the GITHUB_WEBHOOK_SECRET value above
2. Make that URL reachable, for example by adding a route in the admin UI to
   127.0.0.1:8099 on a host you control.
EOF
