//! Who this device is: its certificate, its key, and the fingerprint others know it by.

use anyhow::{Context, Result};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// This device's long-term identity: a self-signed Ed25519 certificate and its key.
#[derive(Clone)]
pub struct Identity {
    pub cert: CertificateDer<'static>,
    key_der: Vec<u8>,
    /// Lowercase hex SHA-256 of the certificate: the device's public name tag.
    pub fingerprint: String,
}

pub fn fingerprint_of(cert: &CertificateDer<'_>) -> String {
    format!("{:x}", Sha256::digest(cert.as_ref()))
}

/// Whether `s` is a fingerprint as we store them: 64 lowercase hex characters.
pub fn is_fingerprint(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `~/.config/quicdrop` (or the platform equivalent). A pre-rename `quickdrop` folder is moved
/// over, so existing devices keep their identity and their fingerprint does not change.
pub fn default_dir() -> Result<PathBuf> {
    let base = dirs::config_dir().context("no config directory on this platform")?;
    let (dir, old) = (base.join("quicdrop"), base.join("quickdrop"));
    if !dir.exists() && old.exists() {
        std::fs::rename(&old, &dir)?;
    }
    Ok(dir)
}

impl Identity {
    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key_der.clone()).into()
    }

    /// Load the identity from `dir`, generating one on first use.
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        let (cert_path, key_path) = (dir.join("cert.der"), dir.join("key.der"));
        if !(cert_path.exists() && key_path.exists()) {
            std::fs::create_dir_all(dir)?;
            let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)?;
            let cert = rcgen::CertificateParams::new(vec!["quickdrop".into()])?.self_signed(&key)?;
            std::fs::write(&cert_path, cert.der().as_ref())?;
            write_private(&key_path, &key.serialize_der())?;
        }
        let cert = CertificateDer::from(std::fs::read(&cert_path)?);
        Ok(Self { fingerprint: fingerprint_of(&cert), cert, key_der: std::fs::read(&key_path)? })
    }
}

/// Write a secret readable only by its owner (on Unix).
pub(crate) fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?.write_all(data)?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, data)?;
    Ok(())
}
