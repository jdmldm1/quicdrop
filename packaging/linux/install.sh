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

# Keep the shared devices file fresh: `quickdrop sync` (git pull) every 5 minutes.
# The receiver re-reads the file itself, so new devices are trusted a few seconds after the pull.
DEVICES="$(runuser -u "$USER_NAME" -- env HOME="$HOME_DIR" /usr/local/bin/quickdrop devices show 2>/dev/null || true)"
case "$DEVICES" in
/*)
    SYNC_REPO="$(dirname "$DEVICES")"
    cat > /etc/systemd/system/quickdrop-sync.service <<UNIT
[Unit]
Description=quickdrop: pull the shared devices file
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
User=$USER_NAME
Environment=HOME=$HOME_DIR
ExecStart=/usr/local/bin/quickdrop sync
TimeoutStartSec=120

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=read-only
ReadWritePaths=$SYNC_REPO
PrivateTmp=yes
PrivateDevices=yes
RestrictNamespaces=yes
LockPersonality=yes
UNIT
    cat > /etc/systemd/system/quickdrop-sync.timer <<UNIT
[Unit]
Description=quickdrop: pull the shared devices file every 5 minutes

[Timer]
OnBootSec=1min
OnUnitActiveSec=5min
RandomizedDelaySec=20
AccuracySec=10s

[Install]
WantedBy=timers.target
UNIT
    SYNC=yes
    ;;
*)
    systemctl disable --now quickdrop-sync.timer >/dev/null 2>&1 || true
    SYNC=no
    ;;
esac

systemctl daemon-reload
systemctl enable quickdrop.service
systemctl restart quickdrop.service
[ "$SYNC" = yes ] && systemctl enable --now quickdrop-sync.timer
sleep 1
systemctl --no-pager --lines=5 status quickdrop.service || true
echo
echo "Receiving into $OUT on UDP 4455."
if [ "$SYNC" = yes ]; then echo "Device list: pulled from $SYNC_REPO every 5 minutes (systemctl list-timers quickdrop-sync)."; else echo "No devices file set, so no sync timer. Run: quickdrop devices set <devices.txt>, then re-run this installer."; fi
echo "Allow UDP 4455 from your tailnet if a firewall is active (ufw: allow in on tailscale0)."
