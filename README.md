# QuicDrop

Fast device-to-device file transfer over QUIC for Windows, Linux and Android. Works on a LAN or over
Tailscale, with mutual TLS pinned to each device's certificate. The command is `qd`.

## Quick start

```bash
cargo build --release              # binary: target/release/qd

qd pair                            # on one device: shows a QR code and link
qd pair 'quicdrop://pair?...'      # on the other: paste the link
qd recv --out ~/Downloads          # receive
qd send laptop photo.jpg ~/trip    # send files and folders; interrupted files resume
qd status                          # this device, its peers and sync state
```

The pairing code works once and expires after 5 minutes; treat it like a password.

**Trust is shared.** Pair a new device with any one of yours and the rest trust it within about 30 seconds (while
`qd recv` runs). Anyone you pair with can add more devices, so pair only with devices you trust.
`qd peer rm <name>` removes a device everywhere.

## Install the receiver

Starts at boot, saves to `~/quicdrop/received` and puts `qd` on your PATH. Re-run to upgrade.

```bash
cargo build --release && sudo packaging/linux/install.sh        # Linux (systemd)
```
```powershell
cargo build --release; .\packaging\windows\install.ps1          # Windows (elevated)
```

Remove it on Windows with `packaging\windows\uninstall.ps1`.

## Ways to share

| | |
|---|---|
| Right-click → Send to | Added by the installers (Windows, Nautilus, Dolphin) |
| Windows 11 right-click menu | `cargo build --release -p quicdrop-shell`, then `packaging\windows\shellmenu.ps1` (needs the Windows SDK) |
| Drop folder | Move files into `~/quicdrop/outbox/<device>/` |
| Clipboard | `qd clip <device>`; run `qd clipd` on the receiving desktop to apply it |
| Window | `qd ui` |
| Link for an unpaired device | `qd share <file>`: one download within 30 minutes by default, over plain HTTP, so use a trusted network |
| Browser upload page | `qd link` shows its QR code and link |

**Upload page:** on by default only if the device has Tailscale. Otherwise install with `QD_HTTP_BIND=<ip>:4456`
(Linux) or `-Http <ip>:4456` (Windows). Uploads need the secret in the link, except from Tailscale addresses
(`qd recv --no-trust-tailscale` requires it there too). For SSO behind a reverse proxy, see `--trust-proxy` in
`qd recv --help` and the header of `packaging/linux/install.sh`.

## Android

Requires Android 10+. Download the app from any device's upload page, if that device publishes it, or build it
with `packaging\android\build.ps1` (prerequisites are listed in the script). Pair by scanning the QR code, then use
**Share → QuicDrop** from any app. Received files go to `Downloads/QuicDrop`.

## Network

| Port | Use |
|---|---|
| UDP 4455 | Transfers and device-list sync |
| UDP 4457 | Pairing |
| TCP 4456 | Upload page |
| TCP 4458 | `qd share` links |
| UDP 5353 | Local discovery (mDNS) |
| UDP 4460, 20000-20099 | Relay server only |

- **No direct route between devices?** Run `qd relay serve --secret <secret>` on a machine both can reach, then
  `qd relay use <host>:4460 --secret <secret>` on each device. Traffic stays end-to-end encrypted.
- **Many network interfaces (e.g. a Kubernetes node)?** Discovery can keep a CPU core busy. Set `"discovery": false`
  in `settings.json` in the config folder (`qd status` shows where) and restart the receiver.

## Automatic deploys

`.github/workflows/deploy.yml` builds and installs each push to `main` on your own machines once CI passes.
Register each machine with `packaging/linux/setup-runner.sh` or `packaging\windows\setup-runner.ps1`, then add it to
the repository variable `QD_DEPLOY_NODES` (and `QD_APK_NODES` to build the Android app).

- Keep the repository private: runners execute the workflow as your user.
- A listed machine that is offline holds up later deploys.
- Machines that build the app must share the same `~/.android/debug.keystore`, or phones refuse the update.

## Development

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

`crates/core` holds the protocol, trust and pairing; `crates/api` the API for UIs; `crates/cli` the `qd` command and
upload page; `crates/android` the JNI bindings for the app in `android/`.
