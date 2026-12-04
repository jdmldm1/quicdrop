#!/bin/sh
# Install QuicDrop (`qd`) as a systemd service receiving into ~/quicdrop/received, plus a timer
# that pulls the shared devices file every 5 minutes.
# Usage: sudo packaging/linux/install.sh [user]      (default: the user who ran sudo)
set -eu

[ "$(id -u)" -eq 0 ] || { echo "run as root: sudo $0 [user]" >&2; exit 1; }
USER_NAME="${1:-${SUDO_USER:-}}"
[ -n "$USER_NAME" ] && [ "$USER_NAME" != root ] || { echo "pass the user that owns the device identity: $0 <user>" >&2; exit 1; }
HOME_DIR="$(getent passwd "$USER_NAME" | cut -d: -f6)"
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
[ -x "$REPO/target/release/qd" ] || { echo "build first: cargo build --release" >&2; exit 1; }

OUT="$HOME_DIR/quicdrop/received"
as_user() { runuser -u "$USER_NAME" -- env HOME="$HOME_DIR" "$@"; }

# Upgrading from the pre-rename "quickdrop": stop and remove it first, so nothing still running
# can recreate the old identity folder, then carry its receive folder over.
systemctl disable --now quickdrop-sync.timer quickdrop-sync.service quickdrop.service 2>/dev/null || true
rm -f /etc/systemd/system/quickdrop.service /etc/systemd/system/quickdrop-sync.service \
      /etc/systemd/system/quickdrop-sync.timer /usr/local/bin/quickdrop
if [ -d "$HOME_DIR/quickdrop" ] && [ ! -e "$HOME_DIR/quicdrop" ]; then
    mv "$HOME_DIR/quickdrop" "$HOME_DIR/quicdrop"
fi

install -d -o "$USER_NAME" -g "$(id -gn "$USER_NAME")" "$HOME_DIR/quicdrop" "$OUT"
install -m 0755 "$REPO/target/release/qd" /usr/local/bin/qd
as_user /usr/local/bin/qd id >/dev/null   # creates the identity on first install (or moves the old one over)
as_user /usr/local/bin/qd link --host localhost >/dev/null   # creates the upload-page token (the service cannot write to ~/.config)
CFG="$(as_user sh -c 'echo "${XDG_CONFIG_HOME:-$HOME/.config}"')/quicdrop"

# Upload page on the Tailscale address only (not the LAN). Skipped if Tailscale is not running.
TS_IP="$(tailscale ip -4 2>/dev/null | head -n1 || true)"
HTTP_ARGS=""
[ -n "$TS_IP" ] && HTTP_ARGS="--http $TS_IP:4456"
# Optional: put the page behind an SSO gateway. QD_TRUST_PROXY is the gateway's network (for the Keycloak
# gateway in Kubernetes: the pod range, e.g. 10.244.0.0/16); QD_SSO_GROUP the Keycloak group allowed in.
# Example: sudo QD_TRUST_PROXY=10.244.0.0/16 QD_SSO_GROUP=admins packaging/linux/install.sh
# QD_GATEWAY_BIND: a second address for the page that only the gateway can reach, e.g. the node's Kubernetes
# bridge 10.244.0.1:4456 (pods can connect to it, the LAN and tailnet cannot).
[ -n "$TS_IP" ] && [ -n "${QD_GATEWAY_BIND:-}" ] && HTTP_ARGS="$HTTP_ARGS --http $QD_GATEWAY_BIND"
[ -n "$TS_IP" ] && [ -n "${QD_TRUST_PROXY:-}" ] && HTTP_ARGS="$HTTP_ARGS --trust-proxy $QD_TRUST_PROXY${QD_SSO_GROUP:+ --sso-group $QD_SSO_GROUP}"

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

cat > /etc/systemd/system/quicdrop.service <<EOF
[Unit]
Description=QuicDrop file receiver
After=network-online.target tailscaled.service
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/qd recv --out $OUT $HTTP_ARGS
Restart=always
RestartSec=5
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
$(hardening "$HOME_DIR/quicdrop")

[Install]
WantedBy=multi-user.target
EOF

# The sync timer only makes sense once a devices file is configured.
DEVICES="$(as_user /usr/local/bin/qd devices show 2>/dev/null || true)"
case "$DEVICES" in
/*)
    cat > /etc/systemd/system/quicdrop-sync.service <<EOF
[Unit]
Description=QuicDrop: pull the shared devices file
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/bin/qd sync
TimeoutStartSec=120
$(hardening "$(dirname "$DEVICES") -$CFG")
EOF
    cat > /etc/systemd/system/quicdrop-sync.timer <<EOF
[Unit]
Description=QuicDrop: pull the shared devices file every 5 minutes

[Timer]
OnBootSec=1min
OnUnitActiveSec=5min
RandomizedDelaySec=20

[Install]
WantedBy=timers.target
EOF
    SYNC="pulled from $(dirname "$DEVICES") every 5 minutes" ;;
*)  systemctl disable --now quicdrop-sync.timer 2>/dev/null || true
    SYNC="off (no devices file; run: qd devices set <devices.txt>, then re-run this)" ;;
esac

systemctl daemon-reload
systemctl enable quicdrop.service
systemctl restart quicdrop.service
case "$DEVICES" in /*) systemctl enable --now quicdrop-sync.timer ;; esac

sleep 1
systemctl --no-pager --lines=3 status quicdrop.service || true
WEB="${TS_IP:+http://$TS_IP:4456 (Tailscale only)}"
printf '\nReceiving into %s on UDP 4455.\nUpload page: %s (open the link from `qd link`; it carries the page password).\nDevice list: %s (check it with `qd status`).\nAllow UDP 4455 and TCP 4456 from your tailnet if a firewall is active (ufw: allow in on tailscale0).\nTo pair a new device with a QR code run `qd pair`; it also needs UDP 4457 from your tailnet while it waits.\n' \
    "$OUT" "${WEB:-off (Tailscale not running)}" "$SYNC"
