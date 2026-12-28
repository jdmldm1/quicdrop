# QuicDrop

Fast device-to-device file transfer over QUIC (Quinn), for Windows, Linux, Android and iOS.
Devices reach each other over Tailscale or any ordinary network (an office LAN works, no Tailscale needed);
QuicDrop adds its own pinned-certificate mutual TLS on top.
The command is `qd`.

## Try it

```bash
cargo build --release          # binary: target/release/qd

# on each device
qd id                          # prints this device's fingerprint

# pair with a QR code (no fingerprints to copy; see "Pairing" below)
qd pair                        # on one device: shows a QR code and waits
qd pair 'quicdrop://pair?...'  # on the other: paste the link it printed
# that is all: the new device is shared with every other device automatically (see "The device mesh")

qd recv --out ~/Downloads      # receiver (UDP 4455)
qd send bethel photo.jpg video.mp4 ~/Pictures/trip   # files and whole folders
qd status                      # who you are paired with, this device's addresses, and whether the list is syncing
qd peer rm laptop              # remove a device here and on every other device
```

`qd send` sends up to 4 files at once (`--parallel N`) and resumes an interrupted file where it stopped.
Folders keep their structure; empty folders and symlinks are skipped.

## Pairing

`qd pair` shows a QR code and a `quicdrop://pair?...` link and waits (5 minutes, UDP 4457). The other
device scans or pastes it. The code carries this device's fingerprint, so the joining device knows it
reached the right machine, plus a one-time secret, so this device knows the joiner saw the code. Both
sides then trust each other. The secret works once; five wrong guesses stop the wait. Treat the code
like a password until it is used. (Manual pairing with `qd peer add name fingerprint --addr host` still works.)

## The device mesh (no shared file, no git)

Every device keeps a list of the devices it trusts (`mesh.json` in its config folder) and swaps it with
its paired devices over QuicDrop itself, every 30 seconds while `qd recv` runs (and right after a
pairing; `qd sync` does it on demand). Per device the newest entry wins, so the lists converge. So you
pair a new device with **any one** existing device, and it is trusted by all of them within about half a
minute. `qd peer rm <name>` removes a device everywhere (the removal spreads the same way).

Each device announces the addresses it can be reached on (Tailscale and/or its LAN address), and `qd send`
tries them in turn, so Tailscale is optional. Trust is **transitive**: whoever you pair with can bring in
further devices, so pair only with devices you trust, and remove a lost one with `qd peer rm`. Nothing
about who is trusted lives in source control. An old `devices.txt` or `peers.json` is imported once
(`qd devices set <file>` still works for that) and is not needed afterwards.

**Without Tailscale (an office network):** it just works on one subnet; `qd pair` puts the LAN address in
the code. The installers open the ports to your own subnet as well as Tailscale (Windows: `-AllowFrom Any`
for several subnets; Linux: allow UDP 4455 in your firewall). The upload web page is off unless you turn it on:
`QD_HTTP_BIND=<ip>:4456` (Linux) or `-Http <ip>:4456` (Windows). Peers must be able to reach each other's
UDP 4455 directly (QUIC, no relay), and a device's address should be stable, such as a DHCP reservation;
if it changes the device announces the new one at its next sync.

**Finding devices by themselves:** running receivers advertise themselves on the local network (mDNS, UDP 5353),
and `qd send` and the list sync try wherever a paired device was just seen before its saved addresses. So on one
network, or a phone's hotspot, nobody types an address. This is only a hint of where to try: every connection is still
checked against the paired device's certificate. To turn it off, add `"discovery": false` to `settings.json` in the config
folder (`qd status` shows where) and restart the receiver; saved addresses keep working. Do this on a machine with very many
network interfaces, such as a Kubernetes node, where it can keep a processor core busy.

## Quick ways to share

- **Right-click → Send to.** `qd sendto` (the installers and a running `qd recv` do this for you) adds one entry per
  paired device: Windows "Send to" menu, Nautilus scripts and a Dolphin menu on Linux. Right-click a file or folder, pick the device.
  On Windows the menu also has **QuicDrop - Get a link** (a one-off download link, see below).
- **Windows 11 right-click menu.** Windows 11 hides "Send to" under *Show more options*. For a **QuicDrop** entry in the new menu
  (a submenu: one item per device, plus *Get a link*) run `cargo build --release -p quicdrop-shell`, then
  `packaging\windows\shellmenu.ps1` (it asks for administrator rights once: it signs a small package with a certificate that is
  trusted on this PC only). `shellmenu.ps1 -Remove` takes it out again. It needs the Windows SDK (for `makeappx` and `signtool`).
- **Drop folders.** Move files into `~/quicdrop/outbox/<device>/` and `qd recv` sends them there once they stop changing,
  then keeps them for three days in `outbox/.sent/`. (`--outbox <dir>` changes the folder, `--no-outbox` turns it off.)
- **Clipboard.** `qd clip <device>` sends your clipboard (or the text you give); the other device gets it on its clipboard.
  `qd clipd` runs in your desktop session and applies what arrives; `qd clipd --to phone,laptop` also sends every copy you
  make to those devices (off by default, as clipboards hold passwords). Windows: `install.ps1 -Clipboard [-ClipboardTo phone,bethel]`.
  On Android, Share → QuicDrop of plain text sends it to the other device's clipboard.
- **Tray icon (Windows).** `install.ps1` starts a small icon near the clock (`-NoTray` skips it): right-click → Send files to / Send clipboard to a device, open the send window, or the received folder.
- **A window.** `qd ui` opens a small window (Edge/Chrome app mode, else your browser) to send by dragging files in, and to send text.
  It listens on this computer only and needs the secret in the address it opened.
- **Download links.** `qd share file.zip` (or *Send to -> QuicDrop - Get a link* on Windows) prints a link and QR code anyone on your network can open to download that one file
  (once, within 30 minutes by default: `--times`, `--minutes`). TCP 4458; plain HTTP, so share it only on a network you trust.
- **Other networks, no Tailscale: a relay.** Run `qd relay serve --secret <secret>` on a machine both sides can reach (a server with a
  public address, or your router forwarding UDP 4460 and 20000-20099 to a machine at home) and on each device `qd relay use host:4460 --secret <secret>`
  (the Android app has a *Relay server* button). Each device then also announces a relay address that the others try after the direct ones. The relay only forwards
  packets: encryption and certificate pinning stay end to end between your devices. One peer at a time per device while it is relayed.

## Run the receiver at all times

Receives into `~/quicdrop/received` (UDP 4455), starts at boot, restarts if it dies.

```bash
# Linux (systemd)
cargo build --release && sudo packaging/linux/install.sh      # logs: journalctl -u quicdrop -f
```
```powershell
# Windows (elevated PowerShell): a Scheduled Task running as you, not a Windows Service,
# so it keeps the identity you paired with. Opens UDP 4455, 4457 and TCP 4456 to Tailscale and your own subnet.
cargo build --release; .\packaging\windows\install.ps1      # log: %LOCALAPPDATA%\quicdrop\receiver.log
```
The device list syncs inside the receiver (see "The device mesh"), so the old 5-minute `qd sync` timer is gone and the
installers remove it. `qd status` shows when the last sync reached another device. Upgrade by rebuilding and
re-running the installer. Windows removal: `packaging\windows\uninstall.ps1`.
Both installers put `qd` on your PATH (`/usr/local/bin` on Linux, your user PATH on Windows; open a new terminal after the first Windows install).

## Automatic builds and deploys (GitHub runners)

Each machine can be its own GitHub Actions runner, so a push to `main` is built and installed on every machine
with no manual steps. `.github/workflows/deploy.yml` runs after `ci` passes on `main` (never for pull
requests, and only for this repository's own commits). On each machine it builds `qd`, swaps the installed
binary, restarts the receiver and checks that it came back; it also builds the Android app on the machines that
have the Android SDK and publishes it on each machine's upload page, as a **Download the Android app** button next to the QR code (behind the same secret or SSO as uploads).

```bash
# Linux (once, as root): Android SDK first if this machine should build the app (as the normal user: sh packaging/android/setup-sdk.sh)
sudo packaging/linux/setup-runner.sh <user> <node> $(gh api -X POST repos/<owner>/<repo>/actions/runners/registration-token --jq .token)
```
```powershell
# Windows (elevated, once): a service that logs on as you; it asks for your Windows password once
.\packaging\windows\setup-runner.ps1 -Node <node>
```
The workflow targets a machine by the runner label `qd-<node>`. Which machines take part is the repository
variable `QD_DEPLOY_NODES` (and `QD_APK_NODES` for those that build the app), so add one with
`gh variable set` after its runner is online, with no commit; a listed machine whose runner is offline would hold up every later deploy.
Notes: a runner runs whatever the workflow says, as your user, so keep the repository private and do not let pull requests
trigger it. The Linux setup also lets that user run exactly one root command without a password (`/usr/local/sbin/qd-deploy`, which installs the
staged `qd` and restarts the service). The workflow replaces only the binary: if the installer scripts change, re-run the installer once. Every machine that builds the app must sign it with the same key (copy `~/.android/debug.keystore` between them), or the phone refuses the update.

**Upgrading from the old name (`quickdrop`):** just re-run the installer. It removes the old services and
binary and moves the old config and received-files folders over, so the device keeps its identity and
fingerprint.

## Upload page (any browser)

The installers start the receiver with `--http <tailscale-ip>:4456`. Run `qd link` on the receiving device: it
shows a QR code and a link like `http://<device>:4456/#t=<secret>`. Open it in any browser on your tailnet (a
phone works; scan the QR), drop or paste files, and they land in the receive folder. The page remembers the
secret, so you can bookmark the plain address afterwards. From a terminal:
`curl -T file.zip -H "Authorization: Bearer <secret>" http://shiloh:4456/upload/file.zip`.

It is bound to the Tailscale address only, never the LAN, and accepts only `PUT` (so another website cannot
post to it from your browser). Uploads need the secret in the link (stored in `web-token` in the config
folder; delete that file and restart to change it), and are refused when a file is over `--max-upload-mib`
(default 20 GiB) or the disk would be left with less than 64 MiB free. `--no-web-token` removes the secret
(anyone on your tailnet can then upload), and for finer control use a Tailscale ACL on TCP 4456. Drop `--http`
from the service to turn the page off. Paired-device transfers over QUIC are certificate-authenticated.

### Behind an SSO gateway (Keycloak)

`--trust-proxy <CIDR> --sso-group <group>` makes the page accept the user a reverse proxy has already signed
in (`X-Forwarded-User` / `X-Forwarded-Groups`), with no secret needed, but only for connections from that
network and only for that group. Anyone connecting from elsewhere cannot forge those headers and still needs
the secret. The Linux installer takes `QD_TRUST_PROXY`, `QD_SSO_GROUP` and `QD_GATEWAY_BIND` (a second
address, such as the node's Kubernetes bridge `10.244.0.1:4456`, for the gateway to reach); see its header.
Caveat: any pod that can reach that address can claim to be the gateway, so only pods you trust should be able to.

## Android

A native app (`android/`, Kotlin) around the same Rust core (`crates/android`, via JNI). Requires Android 10+.
Get it from the **Download the Android app** button on any device's upload page (see above), or build it:

```powershell
# needs Android Studio, SDK + NDK r27, `cargo install cargo-ndk`, and the two rustup android targets
.\packagingndroiduild.ps1      # -> androidppuild\outputspk\debugpp-debug.apk
adb install -r androidppuild\outputspk\debugpp-debug.apk
```
- **Pairing:** *Scan a code* (the QR that `qd pair` shows), *Show my code* (another device scans it, or runs `qd pair '<link>'`), or
  paste a link. Tapping a `quicdrop://pair?...` link also works. Pair with any one device and the rest follow (see "The device mesh").
- **Receive:** a foreground service saving to `Downloads/QuicDrop`; a Quick Settings tile turns it on and off, and an option starts it
  when the device boots. Devices on the same network are found by themselves (Tailscale is optional).
- **Browser upload page:** an option serves the same drop page as the computers (TCP 4456, secret in the link) so anyone with a
  browser can send files to the phone; *Show the upload page link* gives a QR code.
- **Send:** **Share → QuicDrop** from any app (files, folders from *Choose a folder…*, or text for the other device's clipboard), with a progress bar and an Open notification when something arrives. Mark a device as the default (★) and an option makes Share go straight to it,
  and another sends new pictures from a folder (default `Pictures/Screenshots`) to it automatically.
- Not done yet: sending whole folders, a progress bar, and a release signing config.

## Design
- Identity: self-signed Ed25519 cert per device (`cert.der`, `key.der` in the config dir).
- Trust: peers are pinned by SHA-256 certificate fingerprint, both directions. Unpaired devices fail the handshake.
- Transfer: one QUIC stream per file, several at once; the receiver reports a resume offset; BLAKE3 over the whole file is verified before the file appears. Flow-control windows are enlarged for high-latency links.
- Receiver sanitises every path component (no `..`, no absolute paths, no `C:`, no stream names, no reserved Windows names), never overwrites (`name (1).ext`), and refuses a file the disk cannot hold.
- Protocol: `quicdrop/2` adds relative paths (folders). `quickdrop/1` (the old id) is still accepted, so devices that have not updated keep working; sending a folder to one is refused with a clear message.
- Code layout: `crates/core` (protocol, trust, pairing), `crates/api` (the plain-types API a UI calls), `crates/cli` (`qd` and the upload page).

## Development

```bash
cargo test --workspace      # unit tests, loopback transfer/resume/pairing tests, upload-page tests
cargo clippy --workspace --all-targets -- -D warnings
```
CI (`.github/workflows/ci.yml`) runs both on Linux, Windows and macOS.

## Roadmap
1. [x] Core + CLI: pairing, send/recv, resume, checksum
2. [x] Always-on receiver, shared device list with auto-sync, browser upload page (token, size and disk limits)
3. [x] Directory send, parallel files, larger flow-control windows (not yet measured on a real WAN link)
4. [x] Pairing by QR/link instead of copy-pasting fingerprints
5. [ ] Flutter UI via flutter_rust_bridge (desktop first): the Rust side is ready (`crates/api`); needs the Flutter SDK
6. [x] Android (share target + foreground service, native app)
7. [ ] iOS (share extension): not planned for now
