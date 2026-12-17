#!/bin/sh
# One-line update for the hub. Run as root on the hub:
#   curl -fsSL https://raw.githubusercontent.com/herlangga72/pingora-proxy/master/deploy/update-from-release.sh | sh
#
# Downloads the binary straight from the release URL so it does not depend on
# the GitHub API (unauthenticated API calls are rate limited per IP). Set TAG
# for a specific release, or UPDATE_ARCH for a different target (default
# x86_64-v3).
set -eu

repo="herlangga72/pingora-proxy"
arch="${UPDATE_ARCH:-x86_64-v3}"
asset="pingora-proxy-linux-${arch}"
if [ -n "${TAG:-}" ]; then
	base="https://github.com/${repo}/releases/download/${TAG}/${asset}"
else
	base="https://github.com/${repo}/releases/latest/download/${asset}"
fi

tmp=$(mktemp -d /var/tmp/pingora-update.XXXXXX)
trap 'rm -rf "$tmp"' EXIT

if curl -fsSL "$base" -o "$tmp/$asset" && curl -fsSL "$base.sha256" -o "$tmp/$asset.sha256"; then
	:
else
	# Old releases only carry <asset>-<short-sha> files; fall back to the API.
	endpoint="latest"
	if [ -n "${TAG:-}" ]; then
		endpoint="tags/${TAG}"
	fi
	url=$(
		curl -fsSL "https://api.github.com/repos/${repo}/releases/${endpoint}" |
			grep -o "https://[^\"]*${asset}[^\"]*" |
			grep -v '\.sha256$' |
			head -1
	)
	[ -n "$url" ] || {
		echo "no ${asset} asset in the release" >&2
		exit 1
	}
	name=${url##*/}
	rm -f "$tmp/$asset"
	asset="$name"
	curl -fsSL "$url" -o "$tmp/$asset"
	curl -fsSL "$url.sha256" -o "$tmp/$asset.sha256"
fi

(cd "$tmp" && sha256sum -c "$asset.sha256")

stamp=$(date +%s)
if [ -x /usr/local/bin/pingora-proxy ]; then
	cp -a /usr/local/bin/pingora-proxy "/usr/local/bin/pingora-proxy.pre-${stamp}"
fi
install -m 0755 "$tmp/$asset" /usr/local/bin/pingora-proxy
systemctl restart pingora-proxy
systemctl is-active pingora-proxy
