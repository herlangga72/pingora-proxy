#!/bin/sh
# Configure automatic updates for the control plane.
# Run as root from a checkout of the repository:
#   sudo deploy/install-release-webhook.sh
#
# The GitHub release webhook is served by pingora-proxy itself at
# https://<ADMIN_HOST>/webhook/github. This script installs the updater and
# writes the hidden HMAC secret used to verify requests.
set -eu

here=$(cd "$(dirname "$0")" && pwd)

if [ "$(id -u)" -ne 0 ]; then
	echo "run as root" >&2
	exit 1
fi

if [ -f "$here/update-from-release.sh" ]; then
	update_src="$here/update-from-release.sh"
elif [ -f "$here/pingora-update" ]; then
	update_src="$here/pingora-update"
else
	echo "missing update-from-release.sh next to this script" >&2
	exit 1
fi
install -m 0755 "$update_src" /usr/local/sbin/pingora-update

mkdir -p /etc/pingora-proxy
env_file=/etc/pingora-proxy/webhook.env
if [ ! -f "$env_file" ]; then
	secret=$(openssl rand -hex 32)
	umask 077
	cat > "$env_file" <<EOF
GITHUB_WEBHOOK_SECRET=$secret
UPDATE_SCRIPT=/usr/local/sbin/pingora-update
EOF
	chmod 0600 "$env_file"
	echo "Created $env_file with a generated secret:"
	echo "  $secret"
fi

cat <<'EOF'

Next steps:
1. Put the values in GitHub under Settings -> Secrets and variables -> Actions:
   - UPDATE_WEBHOOK_URL    https://<ADMIN_HOST>/webhook/github
   - UPDATE_WEBHOOK_SECRET the GITHUB_WEBHOOK_SECRET value above
2. On demand, run Actions -> Update server -> Run workflow, or on this host:
   sudo /usr/local/sbin/pingora-update
EOF
