#!/bin/sh
# Make this machine a GitHub Actions runner for the quicdrop repo, so the "deploy" workflow can build the
# newest commit here and install it, with no manual steps.
# Usage: sudo packaging/linux/setup-runner.sh <user> <node> <registration-token>
#   user   the account that owns the QuicDrop identity and the Rust toolchain (the runner runs as it)
#   node   this machine's name; the workflow targets it by the label qd-<node>
#   token  from: gh api -X POST repos/<owner>/<repo>/actions/runners/registration-token --jq .token
# It also installs /usr/local/sbin/qd-deploy and a sudoers rule letting that user run exactly that one
# command without a password, so a deploy can swap /usr/local/bin/qd and restart the service.
set -eu
[ "$(id -u)" -eq 0 ] || {
    echo "run as root: sudo $0 <user> <node> <token>" >&2; exit 1
}
USER_NAME="${1:?user}"
NODE="${2:?node}"
TOKEN="${3:?registration token}"
REPO_URL="${QD_REPO_URL:-https://github.com/jdmldm1/quicdrop}"
HOME_DIR="$(getent passwd "$USER_NAME" | cut -d: -f6)"
DIR="$HOME_DIR/actions-runner-quicdrop"
STAGE="$HOME_DIR/.local/share/quicdrop-deploy"
as_user() { runuser -u "$USER_NAME" -- env HOME="$HOME_DIR" "$@"; }

# The one privileged action a deploy needs. It only copies a file the runner staged and restarts the service.
cat >/usr/local/sbin/qd-deploy <<EOT
#!/bin/sh
set -eu
SRC="$STAGE/qd"
[ -f "\$SRC" ] || { echo "nothing staged at \$SRC" >&2; exit 1; }
install -m 0755 "\$SRC" /usr/local/bin/qd.new
mv -f /usr/local/bin/qd.new /usr/local/bin/qd
systemctl restart quicdrop.service
EOT
chmod 0755 /usr/local/sbin/qd-deploy
echo "$USER_NAME ALL=(root) NOPASSWD: /usr/local/sbin/qd-deploy" >/etc/sudoers.d/quicdrop-deploy
chmod 0440 /etc/sudoers.d/quicdrop-deploy
visudo -cf /etc/sudoers.d/quicdrop-deploy >/dev/null || {
    rm -f /etc/sudoers.d/quicdrop-deploy
    echo "sudoers check failed" >&2; exit 1
}
install -d -o "$USER_NAME" -g "$(id -gn "$USER_NAME")" "$STAGE"

if [ ! -x "$DIR/config.sh" ]; then
    VERSION="$(curl -fsSL https://api.github.com/repos/actions/runner/releases/latest | grep -o '"tag_name": *"v[0-9.]*"' | grep -o '[0-9][0-9.]*')"
    ARCH=x64
    [ "$(uname -m)" = aarch64 ] && ARCH=arm64
    install -d -o "$USER_NAME" -g "$(id -gn "$USER_NAME")" "$DIR"
    as_user sh -c "cd '$DIR' && curl -fsSL -o runner.tgz https://github.com/actions/runner/releases/download/v$VERSION/actions-runner-linux-$ARCH-$VERSION.tar.gz && tar xzf runner.tgz && rm runner.tgz"
fi
# The service does not read your shell profile: tell it where cargo and the Android SDK are.
printf 'ANDROID_HOME=%s/Android/Sdk\n' "$HOME_DIR" >"$DIR/.env"
chown "$USER_NAME" "$DIR/.env"

as_user sh -c "cd '$DIR' && ./config.sh --unattended --replace --url '$REPO_URL' --token '$TOKEN' --name '$NODE-quicdrop' --labels 'quicdrop,qd-$NODE' --work _work"
# The runner takes PATH from the `.path` file (not from `.env`), so put cargo on it.
printf '%s' "$HOME_DIR/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/snap/bin" >"$DIR/.path"
chown "$USER_NAME" "$DIR/.path"
(cd "$DIR" && ./svc.sh install "$USER_NAME" && ./svc.sh start)
echo "Runner $NODE-quicdrop is installed (label qd-$NODE) and running in $DIR."
