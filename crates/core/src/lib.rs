//! QuicDrop core: authenticated device-to-device file transfer over QUIC.
//!
//! Trust model: every device has a self-signed Ed25519 certificate. Peers are
//! paired once by exchanging certificate fingerprints; after that both sides
//! of every connection must present a pinned certificate (mutual TLS).

pub mod identity;
pub mod peers;
pub mod tls;
pub mod transfer;

pub use identity::Identity;
pub use peers::{Peer, Peers};

/// Wire-protocol id. Bump the suffix on incompatible wire changes. Deliberately still
/// `quickdrop/1` after the rename: changing it would cut off devices not yet updated.
pub const ALPN: &[u8] = b"quickdrop/1";
/// Default UDP port.
pub const DEFAULT_PORT: u16 = 4455;
