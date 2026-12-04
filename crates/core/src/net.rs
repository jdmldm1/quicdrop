//! Small helpers shared by the CLI, the upload page and pairing.

use anyhow::{ensure, Context, Result};
use std::{net::SocketAddr, path::Path};

/// `host` or `host:port` -> socket address (`default_port` if none given).
pub async fn resolve(addr: &str, default_port: u16) -> Result<SocketAddr> {
    let target = if addr.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{addr}]:{default_port}")
    } else if addr.parse::<SocketAddr>().is_ok() {
        addr.to_string()
    } else {
        match addr.rsplit_once(':') {
            Some((host, port)) if port.parse::<u16>().is_ok() && !host.contains(':') => addr.to_string(),
            _ => format!("{addr}:{default_port}"),
        }
    };
    let found = tokio::net::lookup_host(&target).await?.next();
    found.with_context(|| format!("cannot resolve {target}"))
}

/// This device's name: the host name, lowercase, plain characters only.
pub fn device_name() -> String {
    let raw = std::env::var("COMPUTERNAME").ok().or_else(|| std::env::var("HOSTNAME").ok()).or_else(|| std::fs::read_to_string("/etc/hostname").ok()).unwrap_or_default();
    let name: String = raw.trim().to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '-' }).collect();
    let name = name.trim_matches('-');
    if name.is_empty() { "device".into() } else { name.chars().take(32).collect() }
}

/// Free space kept back on the receive disk so a transfer never fills it completely.
pub const RESERVE: u64 = 64 << 20;

/// Fail unless `dir`'s disk can take `need` more bytes and still have [`RESERVE`] left.
/// If the free space cannot be determined the transfer is allowed.
pub fn ensure_space(dir: &Path, need: u64) -> Result<()> {
    let Ok(free) = fs4::available_space(dir) else { return Ok(()) };
    ensure!(free >= need.saturating_add(RESERVE), "not enough free disk space ({} MiB free, {} MiB needed)", free >> 20, need >> 20);
    Ok(())
}

/// Constant-time equality for secrets.
pub fn secret_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `n` random bytes as lowercase hex.
pub fn random_hex(n: usize) -> Result<String> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no system randomness: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The secret that guards the upload page, created on first use.
pub fn web_token(dir: &Path) -> Result<String> {
    let path = dir.join("web-token");
    if let Ok(token) = std::fs::read_to_string(&path) {
        if token.trim().len() >= 32 {
            return Ok(token.trim().to_string());
        }
    }
    std::fs::create_dir_all(dir)?;
    let token = random_hex(16)?;
    crate::identity::write_private(&path, token.as_bytes())?;
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_compare() {
        assert!(secret_eq("abc", "abc"));
        assert!(!secret_eq("abc", "abd"));
        assert!(!secret_eq("abc", "abcd"));
    }

    #[test]
    fn token_is_stable_and_long() {
        let dir = tempfile::tempdir().unwrap();
        let a = web_token(dir.path()).unwrap();
        assert_eq!(a.len(), 32);
        assert_eq!(a, web_token(dir.path()).unwrap());
    }

    #[test]
    fn device_name_is_plain() {
        let n = device_name();
        assert!(!n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[tokio::test]
    async fn resolves_with_and_without_port() {
        assert_eq!(resolve("127.0.0.1", 4455).await.unwrap().port(), 4455);
        assert_eq!(resolve("127.0.0.1:99", 4455).await.unwrap().port(), 99);
        assert_eq!(resolve("::1", 4455).await.unwrap().port(), 4455);
    }
}
