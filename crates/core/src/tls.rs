//! Certificate-pinning TLS: a peer is trusted iff its certificate's SHA-256 fingerprint
//! is in the trust map. No CAs, no hostnames, no expiry.

#![allow(deprecated)] // ring provider: no PQ key exchange; fine inside WireGuard, easy to cross-compile

use crate::{identity::fingerprint_of, peers::TrustMap, Identity, ALPNS, ALPN_MESH, ALPN_PAIR};
use anyhow::Result;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{ring, verify_tls12_signature, verify_tls13_signature, CryptoProvider},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
};
use std::{sync::{Arc, RwLock}, time::Duration};

/// Trusted peers. Shared with the receiver so it can change while the server runs.
pub type Trust = Arc<RwLock<TrustMap>>;

fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

#[derive(Debug)]
struct Pinned {
    /// `None` accepts any certificate (only for the pairing listener, which then checks a one-time secret).
    trust: Option<Trust>,
    provider: Arc<CryptoProvider>,
}

impl Pinned {
    fn new(trust: Option<Trust>) -> Arc<Self> {
        Arc::new(Self { trust, provider: provider() })
    }

    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), rustls::Error> {
        let Some(trust) = &self.trust else { return Ok(()) };
        let known = trust.read().unwrap().contains_key(&fingerprint_of(cert));
        known.then_some(()).ok_or_else(|| rustls::Error::General("peer certificate is not paired".into()))
    }

    fn sig12(&self, msg: &[u8], cert: &CertificateDer<'_>, sig: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(msg, cert, sig, &self.provider.signature_verification_algorithms)
    }

    fn sig13(&self, msg: &[u8], cert: &CertificateDer<'_>, sig: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(msg, cert, sig, &self.provider.signature_verification_algorithms)
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(&self, end: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        self.check(end).map(|_| ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, s: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.sig12(m, c, s)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, s: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.sig13(m, c, s)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for Pinned {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(&self, end: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: UnixTime) -> Result<ClientCertVerified, rustls::Error> {
        self.check(end).map(|_| ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, s: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.sig12(m, c, s)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, s: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.sig13(m, c, s)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(10)));
    t.max_idle_timeout(Some(Duration::from_secs(30).try_into().expect("valid timeout")));
    // Bigger flow-control windows than the defaults (about 1.2 MB per stream), so a long, fat
    // link (high round-trip time) is not throttled by waiting for window updates.
    t.stream_receive_window((16u32 << 20).into());
    t.receive_window((64u32 << 20).into());
    t.send_window(64 << 20);
    Arc::new(t)
}

fn server_tls(id: &Identity, verifier: Arc<Pinned>, alpns: &[&[u8]]) -> Result<quinn::ServerConfig> {
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![id.cert.clone()], id.key())?;
    tls.alpn_protocols = alpns.iter().map(|a| a.to_vec()).collect();
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    cfg.transport_config(transport());
    Ok(cfg)
}

/// Server config accepting only peers in `trust`, speaking every protocol in [`ALPNS`].
pub fn server_config(id: &Identity, trust: Trust) -> Result<quinn::ServerConfig> {
    let alpns: Vec<&[u8]> = ALPNS.iter().copied().chain([ALPN_MESH, crate::ALPN_CLIP, crate::ALPN_APP]).collect();
    server_tls(id, Pinned::new(Some(trust)), &alpns)
}

/// Server config for the one-time pairing handshake: any client certificate is allowed to
/// connect (it is then identified by its fingerprint and must present the one-time secret).
pub fn pair_server_config(id: &Identity) -> Result<quinn::ServerConfig> {
    server_tls(id, Pinned::new(None), &[ALPN_PAIR])
}

/// Client config that only connects to a server presenting `peer_fingerprint`.
pub fn client_config(id: &Identity, peer_fingerprint: &str) -> Result<quinn::ClientConfig> {
    client_config_alpn(id, peer_fingerprint, ALPNS)
}

/// As [`client_config`], offering only the given protocols.
pub fn client_config_alpn(id: &Identity, peer_fingerprint: &str, alpns: &[&[u8]]) -> Result<quinn::ClientConfig> {
    let only_peer = TrustMap::from([(peer_fingerprint.to_string(), String::new())]);
    let mut tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Pinned::new(Some(Arc::new(RwLock::new(only_peer)))))
        .with_client_auth_cert(vec![id.cert.clone()], id.key())?;
    tls.alpn_protocols = alpns.iter().map(|a| a.to_vec()).collect();
    let mut cfg = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    cfg.transport_config(transport());
    Ok(cfg)
}

/// The fingerprint of the certificate the remote end of `conn` presented.
pub fn peer_fingerprint(conn: &quinn::Connection) -> Option<String> {
    let certs = conn.peer_identity()?.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    Some(fingerprint_of(certs.first()?))
}

/// True if the handshake settled on the device-list exchange protocol.
pub fn is_mesh(conn: &quinn::Connection) -> bool {
    let proto = conn.handshake_data().and_then(|d| d.downcast::<quinn::crypto::rustls::HandshakeData>().ok()).and_then(|d| d.protocol.clone());
    proto.as_deref() == Some(ALPN_MESH)
}

/// True if the handshake settled on the clipboard protocol.
pub fn is_clip(conn: &quinn::Connection) -> bool {
    let proto = conn.handshake_data().and_then(|d| d.downcast::<quinn::crypto::rustls::HandshakeData>().ok()).and_then(|d| d.protocol.clone());
    proto.as_deref() == Some(crate::ALPN_CLIP)
}

/// True if the handshake settled on the app-update protocol.
pub fn is_app(conn: &quinn::Connection) -> bool {
    let proto = conn.handshake_data().and_then(|d| d.downcast::<quinn::crypto::rustls::HandshakeData>().ok()).and_then(|d| d.protocol.clone());
    proto.as_deref() == Some(crate::ALPN_APP)
}

/// Which protocol the handshake settled on: 2 or 1.
pub fn protocol_version(conn: &quinn::Connection) -> u8 {
    let proto = conn
        .handshake_data()
        .and_then(|d| d.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
        .and_then(|d| d.protocol.clone());
    if proto.as_deref() == Some(crate::ALPN_V2) { 2 } else { 1 }
}
