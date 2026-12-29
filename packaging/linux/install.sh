#!/bin/sh
# Install QuicDrop (`qd`) as a systemd service receiving into ~/quicdrop/received. The service also keeps the
# device list in sync with your other devices (over QuicDrop itself; Tailscale is optional).
# Usage: sudo packaging/linux/install.sh [user]      (default: the user who ran sudo)
# Optional environment: QD_HTTP_BIND (serve the upload page there, e.g. 192.168.1.20:4456; default: the
# Tailscale address if there is one, else no page), QD_GATEWAY_BIND, QD_TRUST_PROXY, QD_SSO_GROUP (below).
set -eu

[ "$(id -u)" -eq 0 ] || {
    echo "run as root: sudo $0 [user]" >&2; exit 1
}
USER_NAME="${1:-${SUDO_USER:-}}"
[ -n "$USER_NAME" ] && [ "$USER_NAME" != root ] || {
    echo "pass the user that owns the device identity: $0 <user>" >&2; exit 1
}
HOME_DIR="$(getent passwd "$USER_NAME" | cut -d: -f6)"
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
[ -x "$REPO/target/release/qd" ] || {
    echo "build first: cargo build --release" >&2; exit 1
}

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
as_user /usr/local/bin/qd id >/dev/null                    # creates the identity on first install (or moves the old one over)
as_user /usr/local/bin/qd link --host localhost >/dev/null # creates the upload-page token (the service cannot write to ~/.config)
CFG="$(as_user sh -c 'echo "${XDG_CONFIG_HOME:-$HOME/.config}"')/quicdrop"

# Upload page: where QD_HTTP_BIND says, else on the Tailscale address, else off.
TS_IP="$(tailscale ip -4 2>/dev/null | head -n1 || true)"
HTTP_ARGS=""
WEB=""
if [ -n "${QD_HTTP_BIND:-}" ]; then WEB="$QD_HTTP_BIND"; elif [ -n "$TS_IP" ]; then WEB="$TS_IP:4456"; fi
[ -n "$WEB" ] && HTTP_ARGS="--http $WEB"
# Optional: put the page behind an SSO gateway. QD_TRUST_PROXY is the gateway's network (for the Keycloak
# gateway in Kubernetes: the pod range, e.g. 10.244.0.0/16); QD_SSO_GROUP the Keycloak group allowed in.
# Example: sudo QD_TRUST_PROXY=10.244.0.0/16 QD_SSO_GROUP=admins packaging/linux/install.sh
# QD_GATEWAY_BIND: a second address for the page that only the gateway can reach, e.g. the node's Kubernetes
# bridge 10.244.0.1:4456 (pods can connect to it, the LAN and tailnet cannot).
[ -n "$WEB" ] && [ -n "${QD_GATEWAY_BIND:-}" ] && HTTP_ARGS="$HTTP_ARGS --http $QD_GATEWAY_BIND"
[ -n "$WEB" ] && [ -n "${QD_TRUST_PROXY:-}" ] && HTTP_ARGS="$HTTP_ARGS --trust-proxy $QD_TRUST_PROXY${QD_SSO_GROUP:+ --sso-group $QD_SSO_GROUP}"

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

cat >/etc/systemd/system/quicdrop.service <<EOF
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
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK
$(hardening "$HOME_DIR/quicdrop $CFG")

[Install]
WantedBy=multi-user.target
EOF

# The device list syncs inside the receiver now; the old git-pull timer is not needed.
systemctl disable --now quicdrop-sync.timer quicdrop-sync.service 2>/dev/null || true
rm -f /etc/systemd/system/quicdrop-sync.service /etc/systemd/system/quicdrop-sync.timer

systemctl daemon-reload
systemctl enable quicdrop.service
systemctl restart quicdrop.service

sleep 1
systemctl --no-pager --lines=3 status quicdrop.service || true
if [ -n "$WEB" ]; then PAGE="http://$WEB (open the link from 'qd link'; it carries the page password)"; else PAGE="off (set QD_HTTP_BIND=<ip>:4456 to turn it on)"; fi
# shellcheck disable=SC2016 # the backticks are literal text
printf '\nReceiving into %s on UDP 4455.\nUpload page: %s\nThe device list syncs by itself with your other devices (check it with `qd status`).\nAllow UDP 4455 from your other devices if a firewall is active (ufw: allow in on tailscale0, or from your subnet).\nTo pair a new device with a QR code run `qd pair`; it also needs UDP 4457 while it waits.\n' "$OUT" "$PAGE"
