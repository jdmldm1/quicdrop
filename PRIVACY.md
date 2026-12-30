# Privacy

QuicDrop moves files directly between your own devices. There is no QuicDrop account, cloud service,
telemetry, analytics or advertising.

## What stays on your devices

- Each device's certificate and private key, the list of paired devices and settings, in QuicDrop's
  config folder (`qd status` shows where).
- Files you receive, in the folder you choose (by default `~/quicdrop/received`, or
  `Downloads/QuicDrop` on Android).

## What crosses the network

- **Transfers and device-list sync** go only to devices you paired, over QUIC with mutual TLS pinned
  to each device's certificate.
- **Discovery** announces the device on the local network over mDNS so your other devices can find
  it. It can be turned off in `settings.json`.
- **Relay** (optional): if you run `qd relay`, encrypted traffic passes through the relay machine you
  choose. The relay cannot read it.
- **Upload page and `qd share` links** use plain HTTP on the address you bind, unless you put them
  behind your own reverse proxy. Use them only on networks you trust.

## Android permissions

| Permission | Used for |
|---|---|
| Camera | Scanning pairing QR codes. Images are not stored or sent. |
| Photos and videos | Sending new photos and videos to your default device, only if you turn that on |
| Wi-Fi state and multicast | Finding your devices on the local network |
| Notifications, foreground service, start at boot | Receiving in the background |
| Install packages | Installing app updates downloaded from your own devices |

Nothing is shared with the developer or any third party.
