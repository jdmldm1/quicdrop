# QuicDrop

Fast device-to-device file transfer over QUIC (Quinn), for Windows, Linux, Android and iOS.
Devices reach each other over Tailscale; QuicDrop adds its own pinned-certificate mutual TLS on top.
The command is `qd`.

## Try it

```bash
cargo build --release          # binary: target/release/qd

# on each device
qd id                          # prints this device's fingerprint

# auto-pair with everyone in devices.txt (set once; the file is re-read live)
qd devices set path/to/devices.txt
qd sync                        # git pull, to pick up newly added devices

# or pair one device manually (on both sides; --addr is a tailnet IP or MagicDNS name)
qd peer add bethel <bethel-fingerprint> --addr bethel
qd peer add shiloh <shiloh-fingerprint> --addr shiloh

qd recv --out ~/Downloads      # receiver (UDP 4455)
qd send bethel photo.jpg video.mp4
```

## Run the receiver at all times

Receives into `~/quicdrop/received` (UDP 4455), starts at boot, restarts if it dies.

```bash
# Linux (systemd)
cargo build --release && sudo packaging/linux/install.sh      # logs: journalctl -u quicdrop -f
```
```powershell
# Windows (elevated PowerShell): a Scheduled Task running as you, not a Windows Service,
# so it uses the same identity as devices.txt. Opens UDP 4455 and TCP 4456 to Tailscale addresses only.
cargo build --release; .\packaging\windows\install.ps1      # log: %LOCALAPPDATA%\quicdrop\receiver.log
```
The installers also set up a timer (systemd timer / scheduled task) that runs `qd sync` every 5 minutes,
so devices added to `devices.txt` are trusted shortly after they push. This needs `qd devices set` to have
been run first. Upgrade by rebuilding and re-running the installer. Windows removal: `packaging\windows\uninstall.ps1`.
Both installers put `qd` on your PATH (`/usr/local/bin` on Linux, your user PATH on Windows; open a new terminal after the first Windows install).

**Upgrading from the old name (`quickdrop`):** just re-run the installer. It removes the old services and
binary and moves the old config and received-files folders over, so the device keeps its identity and
fingerprint and `devices.txt` stays valid.

## Upload page (any browser)

The installers start the receiver with `--http <tailscale-ip>:4456`. Open `http://<device>:4456` in any
browser on your tailnet (a phone works), drop or paste files, and they land in the receive folder. From a terminal:
`curl -T file.zip http://shiloh:4456/upload/file.zip`.

It is bound to the Tailscale address only, never the LAN, and accepts only `PUT` (so another website
cannot post to it from your browser). It has **no login**: any device on your tailnet can upload.
Paired-device transfers over QUIC remain certificate-authenticated. Drop `--http` from the service
to turn the page off.

## Android

A native app (`android/`, Kotlin) around the same Rust core (`crates/android`, via JNI). It has a foreground-service
receiver (files land in `Downloads/QuicDrop`), a **Share → QuicDrop** target for sending from any app, and a device list
you can fill by importing `devices.txt` or adding a device by hand. Requires Android 10+ and the Tailscale app running.

```powershell
# needs Android Studio, SDK + NDK r27, `cargo install cargo-ndk`, and the two rustup android targets
.\packaging\android\build.ps1      # -> android\app\build\outputs\apk\debug\app-debug.apk
adb install -r android\app\build\outputs\apk\debug\app-debug.apk
```
To pair: open the app, copy its fingerprint, add it to `devices.txt` (name, fingerprint, tailnet address) and push;
on the phone import the updated `devices.txt` (there is no `git` on Android, so re-import after changes).
Not done yet: sending whole folders, a progress bar, and a release signing config.

## Design
- Identity: self-signed Ed25519 cert per device (`cert.der`, `key.der` in the config dir).
- Trust: peers are pinned by SHA-256 certificate fingerprint, both directions. Unpaired devices fail the handshake.
- Transfer: one QUIC stream per file; the receiver reports a resume offset; BLAKE3 over the whole file is verified before the file appears.
- Receiver sanitises names (no paths) and never overwrites (`name (1).ext`).
- The wire-protocol id is still `quickdrop/1` (a rename would cut off devices not yet updated).

## Roadmap
1. [x] Core + CLI: pairing, send/recv, resume, checksum
2. [x] Always-on receiver, shared device list with auto-sync, browser upload page
3. [ ] Parallel streams, directory send, throughput tuning for WAN
4. [ ] Pairing by QR/short code instead of copy-pasting fingerprints
5. [ ] Flutter UI via flutter_rust_bridge (desktop first)
6. [x] Android (share target + foreground service, native app)
7. [ ] iOS (share extension)
