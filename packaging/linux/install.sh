#!/bin/sh
# Install quickdrop as a systemd service receiving into ~/quickdrop/received, plus a timer
# that pulls the shared devices file every 5 minutes.
# Usage: sudo packaging/linux/install.sh [user]      (default: the user who ran sudo)
set -eu

[ "$(id -u)" -eq 0 ] || { echo "run as root: sudo $0 [user]" >&2; exit 1; }
USER_NAME="${1:-${SUDO_USER:-}}"
[ -n "$USER_NAME" ] && [ "$USER_NAME" != root ] || { echo "pass the user that owns the device identity: $0 <user>" >&2; exit 1; }
HOME_DIR="$(getent passwd "$USER_NAME" | cut -d: -f6)"
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
[ -x "$REPO/target/release/quickdrop" ] || { echo "build first: cargo build --release" >&2; exit 1; }

OUT="$HOME_DIR/quickdrop/received"
as_user() { runuser -u "$USER_NAME" -- env HOME="$HOME_DIR" "$@"; }

install -d -o "$USER_NAME" -g "$(id -gn "$USER_NAME")" "$HOME_DIR/quickdrop" "$OUT"
install -m 0755 "$REPO/target/release/quickdrop" /usr/local/bin/quickdrop
as_user /usr/local/bin/quickdrop id >/dev/null   # creates the identity on first install

# Upload page on the Tailscale address only (not the LAN). Skipped if Tailscale is not running.
TS_IP="$(tailscale ip -4 2>/dev/null | head -n1 || true)"
HTTP_ARGS=""
[ -n "$TS_IP" ] && HTTP_ARGS="--http $TS_IP:4456"

# Run as the user; the whole system read-only except one writable folder ($1).
hardening() {
    cat <<EOT
User=$USER_NAME
Environment=HOME=$HOME_DIR
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=$1
PrivateTmp=yes
PrivateDevices=yes
RestrictNamespaces=yes
LockPersonality=yes
EOT
}

cat > /etc/systemd/system/quickdrop.service <<EOF
[Unit]
Description=quickdrop file receiver
After=network-online.target tailscaled.service
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/quickdrop recv --out $OUT $HTTP_ARGS
Restart=always
RestartSec=5
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
$(hardening "$HOME_DIR/quickdrop")

[Install]
WantedBy=multi-user.target
EOF

# The sync timer only makes sense once a devices file is configured.
DEVICES="$(as_user /usr/local/bin/quickdrop devices show 2>/dev/null || true)"
case "$DEVICES" in
/*)
    cat > /etc/systemd/system/quickdrop-sync.service <<EOF
[Unit]
Description=quickdrop: pull the shared devices file
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/bin/quickdrop sync
TimeoutStartSec=120
$(hardening "$(dirname "$DEVICES")")
EOF
    cat > /etc/systemd/system/quickdrop-sync.timer <<EOF
[Unit]
Description=quickdrop: pull the shared devices file every 5 minutes

[Timer]
OnBootSec=1min
OnUnitActiveSec=5min
RandomizedDelaySec=20

[Install]
WantedBy=timers.target
EOF
    SYNC="pulled from $(dirname "$DEVICES") every 5 minutes" ;;
*)  systemctl disable --now quickdrop-sync.timer 2>/dev/null || true
    SYNC="off (no devices file; run: quickdrop devices set <devices.txt>, then re-run this)" ;;
esac

systemctl daemon-reload
systemctl enable quickdrop.service
systemctl restart quickdrop.service
case "$DEVICES" in /*) systemctl enable --now quickdrop-sync.timer ;; esac

sleep 1
systemctl --no-pager --lines=3 status quickdrop.service || true
WEB="${TS_IP:+http://$TS_IP:4456 (Tailscale only)}"
printf '\nReceiving into %s on UDP 4455.\nUpload page: %s.\nDevice list: %s.\nAllow UDP 4455 and TCP 4456 from your tailnet if a firewall is active (ufw: allow in on tailscale0).\n' \
    "$OUT" "${WEB:-off (Tailscale not running)}" "$SYNC"
