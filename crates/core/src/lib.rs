//! QuicDrop core: authenticated device-to-device file transfer over QUIC.
//!
//! Trust model: every device has a self-signed Ed25519 certificate. Peers are
//! paired once by exchanging certificate fingerprints; after that both sides
//! of every connection must present a pinned certificate (mutual TLS).

pub mod app;
pub mod clip;
pub mod connect;
pub mod discover;
pub mod identity;
pub mod mesh;
pub mod names;
pub mod net;
pub mod pair;
pub mod peers;
pub mod relay;
pub mod server;
pub mod syncstate;
pub mod tls;
pub mod transfer;
mod wire;

#[cfg(test)]
mod testing;

pub use identity::Identity;
pub use peers::{Peer, Peers};

/// Current wire protocol. Same framing as v1, but a file name may be a relative path
/// (`folder/sub/file.txt`), which is how directories are sent.
pub const ALPN_V2: &[u8] = b"quicdrop/2";
/// Original protocol (flat file names only). Still the id older devices speak, and still
/// accepted, so a device that has not been updated keeps working.
pub const ALPN_V1: &[u8] = b"quickdrop/1";
/// Protocols this build speaks, newest first.
pub const ALPNS: &[&[u8]] = &[ALPN_V2, ALPN_V1];
/// One-time pairing handshake (see [`pair`]).
pub const ALPN_PAIR: &[u8] = b"quicdrop-pair/1";
/// Device-list exchange between paired devices (see [`mesh`]).
pub const ALPN_MESH: &[u8] = b"quicdrop-mesh/1";
/// A short piece of text (the clipboard) pushed to a paired device (see [`clip`]).
pub const ALPN_CLIP: &[u8] = b"quicdrop-clip/1";
/// The Android app, offered to paired devices so they can update themselves (see [`app`]).
pub const ALPN_APP: &[u8] = b"quicdrop-app/1";
/// Default UDP port for transfers.
pub const DEFAULT_PORT: u16 = 4455;
/// Default TCP port of the browser upload page.
pub const DEFAULT_HTTP_PORT: u16 = 4456;
/// UDP port used only while `qd pair` is waiting for a new device.
pub const PAIR_PORT: u16 = 4457;
/// Default UDP control port of a relay.
pub const RELAY_PORT: u16 = 4460;
