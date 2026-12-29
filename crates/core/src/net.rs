//! Small helpers shared by the CLI, the upload page and pairing.

use anyhow::{ensure, Context, Result};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
    sync::Mutex,
};

/// `host` or `host:port` -> socket address (`default_port` if none given).
pub async fn resolve(addr: &str, default_port: u16) -> Result<SocketAddr> {
    let target = if addr.parse::<Ipv6Addr>().is_ok() {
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

static NAME: Mutex<Option<String>> = Mutex::new(None);

/// Use this name for the device instead of the host name (Android has no host name worth showing).
pub fn set_device_name(name: &str) {
    *NAME.lock().unwrap() = Some(name.to_string());
}

/// This device's name: the host name, lowercase, plain characters only.
pub fn device_name() -> String {
    let chosen = NAME.lock().unwrap().clone();
    let raw = chosen
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .unwrap_or_default();
    plain_name(plain_chars(&raw).trim_matches('-'))
}

/// Any text as a device name: `[a-z0-9_-]`, 1 to 32 characters.
pub fn plain_name(raw: &str) -> String {
    let name: String = plain_chars(raw).chars().take(32).collect();
    if name.is_empty() {
        "device".into()
    } else {
        name
    }
}

fn plain_chars(raw: &str) -> String {
    let odd = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    raw.trim().to_lowercase().replace(odd, "-")
}

/// Free space kept back on the receive disk so a transfer never fills it completely.
pub const RESERVE: u64 = 64 << 20;

/// Fail unless `dir`'s disk can take `need` more bytes and still have [`RESERVE`] left.
/// If the free space cannot be determined the transfer is allowed.
pub fn ensure_space(dir: &Path, need: u64) -> Result<()> {
    let Ok(free) = fs4::available_space(dir) else { return Ok(()) };
    ensure!(
        free >= need.saturating_add(RESERVE),
        "not enough free disk space ({} MiB free, {} MiB needed)",
        free >> 20,
        need >> 20
    );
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

/// An IP range such as `10.244.0.0/16`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cidr {
    net: IpAddr,
    bits: u8,
}

impl std::str::FromStr for Cidr {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let (ip, bits) = s.split_once('/').context("expected an address range like 10.244.0.0/16")?;
        let net: IpAddr = ip.parse().context("bad address in range")?;
        let bits: u8 = bits.parse().context("bad prefix length")?;
        ensure!(bits <= if net.is_ipv4() { 32 } else { 128 }, "prefix length too long");
        Ok(Self { net, bits })
    }
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        // The first `bits` bits must match; shift the rest out (a shift by the full width leaves nothing).
        let bits = u32::from(self.bits);
        match (self.net, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                (u32::from(net) ^ u32::from(ip)).checked_shr(32 - bits).unwrap_or(0) == 0
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                (u128::from(net) ^ u128::from(ip)).checked_shr(128 - bits).unwrap_or(0) == 0
            }
            _ => false,
        }
    }
}

/// This device's Tailscale IPv4 address, if the `tailscale` command exists and is connected.
pub fn tailscale_ip() -> Option<String> {
    let out = std::process::Command::new("tailscale").args(["ip", "-4"]).output().ok()?;
    let ip = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
    ip.parse::<Ipv4Addr>().ok().map(|_| ip)
}

/// The address of the interface this device would use to reach other machines on its network.
/// Opening a UDP socket "towards" an address sends nothing; it only makes the OS pick a route.
pub fn lan_ip() -> Option<String> {
    for probe in ["192.0.2.1:9", "10.255.255.254:9", "192.168.255.254:9"] {
        let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") else { continue };
        if socket.connect(probe).is_err() {
            continue;
        }
        if let Ok(addr) = socket.local_addr() {
            if !addr.ip().is_unspecified() && !addr.ip().is_loopback() {
                return Some(addr.ip().to_string());
            }
        }
    }
    None
}

/// Addresses other devices can try to reach this one on, best first: Tailscale (stable) if present,
/// then the local network address. Works with no Tailscale at all.
pub fn local_addrs() -> Vec<String> {
    let mut addrs: Vec<String> = tailscale_ip().into_iter().chain(lan_ip()).collect();
    addrs.dedup();
    addrs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_matches_only_its_range() {
        let pods: Cidr = "10.244.0.0/16".parse().unwrap();
        for (ip, want) in [
            ("10.244.0.35", true),
            ("10.244.255.1", true),
            ("10.245.0.1", false),
            ("100.74.16.89", false),
            ("::1", false),
        ] {
            assert_eq!(pods.contains(ip.parse().unwrap()), want, "{ip}");
        }
        assert!("0.0.0.0/0".parse::<Cidr>().unwrap().contains("8.8.8.8".parse().unwrap()));
        assert!("10.0.0.1/32".parse::<Cidr>().unwrap().contains("10.0.0.1".parse().unwrap()));
        assert!("fd00::/8".parse::<Cidr>().unwrap().contains("fd12::1".parse().unwrap()));
        for bad in ["10.0.0.0", "10.0.0.0/33", "x/8", "10.0.0.0/x"] {
            assert!(bad.parse::<Cidr>().is_err(), "{bad}");
        }
    }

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
