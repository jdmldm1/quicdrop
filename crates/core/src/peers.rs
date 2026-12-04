use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Peer {
    pub fingerprint: String,
    /// `host` or `host:port` (a tailnet IP or MagicDNS name).
    pub addr: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    /// A shared `devices.txt` that is merged in on every load.
    devices_file: Option<PathBuf>,
}

/// Paired devices: those added by hand (`peers.json`) plus those listed in the
/// shared devices file, if one is configured. Hand-added entries win on name clashes.
#[derive(Default)]
pub struct Peers {
    own: BTreeMap<String, Peer>,
    shared: BTreeMap<String, Peer>,
    path: PathBuf,
}

#[derive(Serialize, Deserialize, Default)]
struct PeersFile {
    peers: BTreeMap<String, Peer>,
}

fn settings_path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

fn load_settings(dir: &Path) -> Result<Settings> {
    let p = settings_path(dir);
    Ok(if p.exists() { serde_json::from_slice(&std::fs::read(p)?)? } else { Settings::default() })
}

pub fn devices_file(dir: &Path) -> Result<Option<PathBuf>> {
    Ok(load_settings(dir)?.devices_file)
}

pub fn set_devices_file(dir: &Path, file: Option<PathBuf>) -> Result<()> {
    let file = file.map(std::fs::canonicalize).transpose()?;
    std::fs::write(settings_path(dir), serde_json::to_vec_pretty(&Settings { devices_file: file })?)?;
    Ok(())
}

/// Parse `name fingerprint [address]` lines (`#` comments allowed), skipping this device.
pub fn parse_devices(text: &str, own_fingerprint: &str) -> Result<BTreeMap<String, Peer>> {
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut f = line.split_whitespace();
        let (Some(name), Some(fp)) = (f.next(), f.next()) else { bail!("line {}: expected `name fingerprint [address]`", n + 1) };
        let fp = normalize(fp)?;
        if fp.eq_ignore_ascii_case(own_fingerprint) {
            continue;
        }
        out.insert(name.to_string(), Peer { fingerprint: fp, addr: f.next().map(String::from) });
    }
    Ok(out)
}

fn normalize(fingerprint: &str) -> Result<String> {
    let fp = fingerprint.trim().to_lowercase();
    if fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("fingerprint must be 64 hex characters (SHA-256)");
    }
    Ok(fp)
}

impl Peers {
    /// Load hand-added peers and, if configured, the shared devices file.
    /// A missing or malformed devices file is an error, so a typo is not silently ignored.
    pub fn load(dir: &Path, own_fingerprint: &str) -> Result<Self> {
        let path = dir.join("peers.json");
        let own = if path.exists() { serde_json::from_slice::<PeersFile>(&std::fs::read(&path)?)?.peers } else { BTreeMap::new() };
        let shared = match load_settings(dir)?.devices_file {
            Some(f) => parse_devices(&std::fs::read_to_string(&f).map_err(|e| anyhow::anyhow!("reading {}: {e}", f.display()))?, own_fingerprint)?,
            None => BTreeMap::new(),
        };
        Ok(Self { own, shared, path })
    }

    /// Persist hand-added peers only; entries from the devices file stay in that file.
    pub fn save(&self) -> Result<()> {
        std::fs::write(&self.path, serde_json::to_vec_pretty(&PeersFile { peers: self.own.clone() })?)?;
        Ok(())
    }

    pub fn add(&mut self, name: &str, fingerprint: &str, addr: Option<String>) -> Result<()> {
        self.own.insert(name.to_string(), Peer { fingerprint: normalize(fingerprint)?, addr });
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        self.own.remove(name).is_some()
    }

    pub fn get(&self, name: &str) -> Option<&Peer> {
        self.own.get(name).or_else(|| self.shared.get(name))
    }

    /// Every known peer as (name, peer, from_devices_file).
    pub fn all(&self) -> Vec<(&str, &Peer, bool)> {
        let mut v: Vec<_> = self.own.iter().map(|(n, p)| (n.as_str(), p, false)).collect();
        v.extend(self.shared.iter().filter(|(n, _)| !self.own.contains_key(*n)).map(|(n, p)| (n.as_str(), p, true)));
        v
    }

    pub fn fingerprints(&self) -> HashSet<String> {
        self.all().iter().map(|(_, p, _)| p.fingerprint.clone()).collect()
    }

    pub fn name_map(&self) -> Vec<(String, String)> {
        self.all().iter().map(|(n, p, _)| (p.fingerprint.clone(), n.to_string())).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.own.is_empty() && self.shared.is_empty()
    }
}
