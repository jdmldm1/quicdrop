#!/bin/sh
# Install quickdrop as a systemd service that receives into ~/quickdrop/received.
# Usage: sudo packaging/linux/install.sh [user]      (default: the user who ran sudo)
set -eu

[ "$(id -u)" -eq 0 ] || { echo "run as root: sudo $0 [user]" >&2; exit 1; }
USER_NAME="${1:-${SUDO_USER:-}}"
[ -n "$USER_NAME" ] && [ "$USER_NAME" != root ] || { echo "pass the user that owns the device identity: $0 <user>" >&2; exit 1; }
HOME_DIR="$(getent passwd "$USER_NAME" | cut -d: -f6)"
[ -d "$HOME_DIR" ] || { echo "no home directory for $USER_NAME" >&2; exit 1; }
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
BIN="$REPO/target/release/quickdrop"
[ -x "$BIN" ] || { echo "build first: cargo build --release" >&2; exit 1; }

OUT="$HOME_DIR/quickdrop/received"
install -d -o "$USER_NAME" -g "$(id -gn "$USER_NAME")" "$HOME_DIR/quickdrop" "$OUT"
install -m 0755 "$BIN" /usr/local/bin/quickdrop

# The identity must exist before the service starts (created on first run as that user).
runuser -u "$USER_NAME" -- env HOME="$HOME_DIR" /usr/local/bin/quickdrop id >/dev/null

cat > /etc/systemd/system/quickdrop.service <<UNIT
[Unit]
Description=quickdrop file receiver
After=network-online.target tailscaled.service
Wants=network-online.target

[Service]
User=$USER_NAME
Environment=HOME=$HOME_DIR
ExecStart=/usr/local/bin/quickdrop recv --out $OUT
Restart=always
RestartSec=5

# Only the receive folder is writable; everything else is read-only or hidden.
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=$HOME_DIR/quickdrop
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
RestrictNamespaces=yes
LockPersonality=yes

[Install]
WantedBy=multi-user.target
UNIT

systemctl daemon-reload
systemctl enable quickdrop.service
systemctl restart quickdrop.service
sleep 1
systemctl --no-pager --lines=5 status quickdrop.service || true
echo
echo "Receiving into $OUT on UDP 4455."
echo "Allow UDP 4455 from your tailnet if a firewall is active (ufw: allow in on tailscale0)."
