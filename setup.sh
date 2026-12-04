#!/usr/bin/env bash
set -euo pipefail

if [[ $EUID -ne 0 ]]; then
  echo "Please run as root: sudo ./setup.sh"
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENV_DIR="/etc/pingora-proxy"
ENV_FILE="$ENV_DIR/pingora-proxy.env"
SERVICE_FILE="/etc/systemd/system/pingora-proxy.service"
SYSCTL_FILE="/etc/sysctl.d/99-pingora.conf"

prompt_input() {
  local title="$1"
  local prompt="$2"
  local default="$3"
  if command -v whiptail >/dev/null 2>&1; then
    whiptail --title "$title" --inputbox "$prompt" 10 64 "$default" 3>&1 1>&2 2>&3
  else
    read -rp "$prompt [$default]: " val
    echo "${val:-$default}"
  fi
}

prompt_secret() {
  local title="$1"
  local prompt="$2"
  if command -v whiptail >/dev/null 2>&1; then
    whiptail --title "$title" --passwordbox "$prompt" 10 64 3>&1 1>&2 2>&3
  else
    read -rsp "$prompt: " val
    echo "" >&2
    echo "$val"
  fi
}

ADMIN_HOST=$(prompt_input "Pingora Proxy Setup" "Admin Web UI Hostname:" "proxy-admin.example.com")
ROUTES_FILE=$(prompt_input "Pingora Proxy Setup" "Routes JSON File Path:" "/etc/pingora-proxy/routes.json")
GOOGLE_CLIENT_ID=$(prompt_input "Google OAuth" "Google OAuth Client ID:" "")
GOOGLE_CLIENT_SECRET=$(prompt_secret "Google OAuth" "Google OAuth Client Secret:")
ALLOWED_EMAILS=$(prompt_input "Access Control" "Allowed Google Emails (comma-separated):" "")
SESSION_SECRET=$(prompt_input "Security" "Session Secret (leave blank to auto-generate):" "")

if [[ -z "$SESSION_SECRET" ]]; then
  SESSION_SECRET=$(openssl rand -hex 32)
fi

mkdir -p "$ENV_DIR"
cat > "$ENV_FILE" <<EOF
ADMIN_HOST=$ADMIN_HOST
ROUTES_FILE=$ROUTES_FILE
GOOGLE_CLIENT_ID=$GOOGLE_CLIENT_ID
GOOGLE_CLIENT_SECRET=$GOOGLE_CLIENT_SECRET
ALLOWED_EMAILS=$ALLOWED_EMAILS
SESSION_SECRET=$SESSION_SECRET
EOF
chmod 600 "$ENV_FILE"

if [[ -f "$SCRIPT_DIR/target/release/pingora-proxy" ]]; then
  install -m 755 "$SCRIPT_DIR/target/release/pingora-proxy" /usr/local/bin/pingora-proxy
elif [[ -f "$SCRIPT_DIR/pingora-proxy" ]]; then
  install -m 755 "$SCRIPT_DIR/pingora-proxy" /usr/local/bin/pingora-proxy
fi

cp "$SCRIPT_DIR/deploy/99-pingora.conf" "$SYSCTL_FILE"
sysctl --system >/dev/null

cat > "$SERVICE_FILE" <<EOF
[Unit]
Description=Pingora Reverse Proxy
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
EnvironmentFile=$ENV_FILE
ExecStart=/usr/local/bin/pingora-proxy
Restart=always
RestartSec=2
LimitNOFILE=65536
Nice=-10

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
echo ""
echo "Setup complete!"
echo "  Env file:     $ENV_FILE"
echo "  Service file: $SERVICE_FILE"
echo "  Sysctl file:  $SYSCTL_FILE"
echo ""
echo "To switch from Nginx to Pingora:"
echo "  sudo systemctl disable --now nginx && sudo systemctl enable --now pingora-proxy"
