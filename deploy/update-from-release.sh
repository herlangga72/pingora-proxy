#!/bin/sh
# One-line update for the hub. Run as root on the hub:
#   curl -fsSL https://raw.githubusercontent.com/herlangga72/pingora-proxy/master/deploy/update-from-release.sh | sh
set -eu

repo="herlangga72/pingora-proxy"
asset="x86_64-v3"
if [ -n "${TAG:-}" ]; then
	endpoint="tags/${TAG}"
else
	endpoint="latest"
fi
url=$(
	curl -fsSL "https://api.github.com/repos/${repo}/releases/${endpoint}" |
		grep -o "https://[^\"]*${asset}[^\"]*" |
		grep -v '\.sha256$' |
		head -1
)
[ -n "$url" ] || {
	echo "no ${asset} asset in the latest release" >&2
	exit 1
}

name=${url##*/}
tmp=$(mktemp -d /var/tmp/pingora-update.XXXXXX)
trap 'rm -rf "$tmp"' EXIT

curl -fsSL "$url" -o "$tmp/$name"
curl -fsSL "$url.sha256" -o "$tmp/$name.sha256"
(cd "$tmp" && sha256sum -c "$name.sha256")

stamp=$(date +%s)
if [ -x /usr/local/bin/pingora-proxy ]; then
	cp -a /usr/local/bin/pingora-proxy "/usr/local/bin/pingora-proxy.pre-${stamp}"
fi
install -m 0755 "$tmp/$name" /usr/local/bin/pingora-proxy
systemctl restart pingora-proxy
systemctl is-active pingora-proxy
