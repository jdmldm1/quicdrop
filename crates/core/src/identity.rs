use anyhow::{Context, Result};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// This device's long-term identity.
#[derive(Clone)]
pub struct Identity {
    pub cert: CertificateDer<'static>,
    key_der: Vec<u8>,
    /// Lowercase hex SHA-256 of the certificate DER.
    pub fingerprint: String,
}

pub fn fingerprint_of(cert: &CertificateDer<'_>) -> String {
    hex(&Sha256::digest(cert.as_ref()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Default config directory (`~/.config/quickdrop` or the platform equivalent).
pub fn default_dir() -> Result<PathBuf> {
    Ok(dirs::config_dir().context("no config directory on this platform")?.join("quickdrop"))
}

impl Identity {
    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key_der.clone()).into()
    }

    pub fn load_or_create(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let (cp, kp) = (dir.join("cert.der"), dir.join("key.der"));
        if cp.exists() && kp.exists() {
            let cert = CertificateDer::from(std::fs::read(&cp)?);
            let fingerprint = fingerprint_of(&cert);
            return Ok(Self { cert, key_der: std::fs::read(&kp)?, fingerprint });
        }
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)?;
        let cert = rcgen::CertificateParams::new(vec!["quickdrop".to_string()])?.self_signed(&key)?;
        let cert_der = cert.der().clone();
        std::fs::write(&cp, cert_der.as_ref())?;
        write_private(&kp, &key.serialize_der())?;
        Ok(Self { fingerprint: fingerprint_of(&cert_der), cert: cert_der, key_der: key.serialize_der() })
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.write_all(data)?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, data)?;
    Ok(())
}
