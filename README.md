# quickdrop

Device-to-device file transfer over QUIC (Quinn), meant to run on Windows, Linux, Android and iOS.
Devices reach each other over Tailscale; quickdrop adds its own pinned-certificate mutual TLS on top.

## Try it

```bash
cargo build --release          # binary: target/release/quickdrop

# on each device
quickdrop id                   # prints this device's fingerprint

# auto-pair with everyone in devices.txt (set once; the file is re-read live)
quickdrop devices set path/to/devices.txt
quickdrop sync                 # git pull, to pick up newly added devices

# or pair one device manually (on both sides; --addr is a tailnet IP or MagicDNS name)
quickdrop peer add bethel <bethel-fingerprint> --addr bethel
quickdrop peer add shiloh <shiloh-fingerprint> --addr shiloh

quickdrop recv --out ~/Downloads        # receiver (UDP 4455)
quickdrop send bethel photo.jpg video.mp4
```

## Run the receiver at all times

Receives into `~/quickdrop/received` (UDP 4455), starts at boot, restarts if it dies.

```bash
# Linux (systemd)
cargo build --release && sudo packaging/linux/install.sh      # logs: journalctl -u quickdrop -f
```
```powershell
# Windows (elevated PowerShell): a Scheduled Task running as you, not a Windows Service,
# so it uses the same identity as devices.txt. Opens UDP 4455 to Tailscale addresses only.
cargo build --release; .\packaging\windows\install.ps1      # log: %LOCALAPPDATA%\quickdrop\receiver.log
```
The installers also set up a timer (systemd timer / scheduled task) that runs `quickdrop sync` every 5 minutes, so devices added to `devices.txt` are trusted shortly after they push. This needs `quickdrop devices set` to have been run first.

Upgrade by rebuilding and re-running the installer. Windows removal: `packaging\windows\uninstall.ps1`.

## Design
- Identity: self-signed Ed25519 cert per device (`cert.der`, `key.der` in the config dir).
- Trust: peers are pinned by SHA-256 certificate fingerprint, both directions. Unpaired devices fail the handshake.
- Transfer: one QUIC stream per file; the receiver reports a resume offset; BLAKE3 over the whole file is verified before the file appears.
- Receiver sanitises names (no paths) and never overwrites (`name (1).ext`).

## Roadmap
1. [x] Core + CLI: pairing, send/recv, resume, checksum
2. [ ] Parallel streams, directory send, throughput tuning for WAN
3. [ ] Pairing by QR/short code instead of copy-pasting fingerprints
4. [ ] Flutter UI via flutter_rust_bridge (desktop first)
5. [ ] Android (share target + foreground service), then iOS (share extension)
