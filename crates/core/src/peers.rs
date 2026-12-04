use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::{Path, PathBuf}};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Peer {
    pub fingerprint: String,
    /// `host` or `host:port` (a tailnet IP or MagicDNS name).
    pub addr: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Peers {
    pub peers: BTreeMap<String, Peer>,
    #[serde(skip)]
    path: PathBuf,
}

impl Peers {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("peers.json");
        let mut p: Peers = if path.exists() { serde_json::from_slice(&std::fs::read(&path)?)? } else { Peers::default() };
        p.path = path;
        Ok(p)
    }

    pub fn save(&self) -> Result<()> {
        std::fs::write(&self.path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    pub fn add(&mut self, name: &str, fingerprint: &str, addr: Option<String>) -> Result<()> {
        let fp = fingerprint.trim().to_lowercase();
        if fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("fingerprint must be 64 hex characters (SHA-256)");
        }
        self.peers.insert(name.to_string(), Peer { fingerprint: fp, addr });
        Ok(())
    }

    pub fn name_for(&self, fingerprint: &str) -> Option<&str> {
        self.peers.iter().find(|(_, p)| p.fingerprint == fingerprint).map(|(n, _)| n.as_str())
    }

    /// Import `name fingerprint [address]` lines (`#` comments allowed), skipping
    /// the entry that is this device. Returns the names added or updated.
    pub fn import(&mut self, text: &str, own_fingerprint: &str) -> Result<Vec<String>> {
        let mut added = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut f = line.split_whitespace();
            let (Some(name), Some(fp)) = (f.next(), f.next()) else { bail!("line {}: expected `name fingerprint [address]`", n + 1) };
            if fp.eq_ignore_ascii_case(own_fingerprint) {
                continue;
            }
            self.add(name, fp, f.next().map(String::from))?;
            added.push(name.to_string());
        }
        Ok(added)
    }
}
