use anyhow::{bail, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{collections::BTreeMap, path::{Path, PathBuf}};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Peer {
    pub fingerprint: String,
    /// `host` or `host:port` (a tailnet IP or MagicDNS name).
    pub addr: Option<String>,
}

/// Trusted fingerprint -> device name.
pub type TrustMap = BTreeMap<String, String>;

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    /// A shared `devices.txt`, merged in on every load.
    devices_file: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Default)]
struct PeersFile {
    peers: BTreeMap<String, Peer>,
}

fn read_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    if path.exists() { Ok(serde_json::from_slice(&std::fs::read(path)?)?) } else { Ok(T::default()) }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    Ok(std::fs::write(path, serde_json::to_vec_pretty(value)?)?)
}

pub fn devices_file(dir: &Path) -> Result<Option<PathBuf>> {
    Ok(read_json::<Settings>(&dir.join("settings.json"))?.devices_file)
}

pub fn set_devices_file(dir: &Path, file: Option<PathBuf>) -> Result<()> {
    let devices_file = file.map(std::fs::canonicalize).transpose()?;
    write_json(&dir.join("settings.json"), &Settings { devices_file })
}

fn normalize(fingerprint: &str) -> Result<String> {
    let fp = fingerprint.trim().to_lowercase();
    if fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("fingerprint must be 64 hex characters (SHA-256)");
    }
    Ok(fp)
}

/// Parse `name fingerprint [address]` lines (`#` comments allowed), skipping this device.
pub fn parse_devices(text: &str, own_fingerprint: &str) -> Result<BTreeMap<String, Peer>> {
    let mut peers = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let mut fields = line.split('#').next().unwrap_or("").split_whitespace();
        let Some(name) = fields.next() else { continue };
        let Some(fp) = fields.next() else { bail!("line {}: expected `name fingerprint [address]`", n + 1) };
        let fingerprint = normalize(fp)?;
        if fingerprint != own_fingerprint {
            peers.insert(name.to_string(), Peer { fingerprint, addr: fields.next().map(String::from) });
        }
    }
    Ok(peers)
}

/// Paired devices: hand-added ones (`peers.json`) plus those in the shared devices file.
/// A hand-added entry wins over a file entry with the same name.
pub struct Peers {
    own: BTreeMap<String, Peer>,
    shared: BTreeMap<String, Peer>,
    path: PathBuf,
}

impl Peers {
    /// A missing or malformed devices file is an error, so a typo is never silently ignored.
    pub fn load(dir: &Path, own_fingerprint: &str) -> Result<Self> {
        let path = dir.join("peers.json");
        let shared = match devices_file(dir)? {
            Some(f) => parse_devices(&std::fs::read_to_string(&f).map_err(|e| anyhow::anyhow!("{}: {e}", f.display()))?, own_fingerprint)?,
            None => BTreeMap::new(),
        };
        Ok(Self { own: read_json::<PeersFile>(&path)?.peers, shared, path })
    }

    /// Persist hand-added peers only; devices-file entries stay in that file.
    pub fn save(&self) -> Result<()> {
        write_json(&self.path, &PeersFile { peers: self.own.clone() })
    }

    pub fn add(&mut self, name: &str, fingerprint: &str, addr: Option<String>) -> Result<()> {
        self.own.insert(name.into(), Peer { fingerprint: normalize(fingerprint)?, addr });
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        self.own.remove(name).is_some()
    }

    /// The name a device is known by here, if it is paired.
    pub fn name_of(&self, fingerprint: &str) -> Option<&str> {
        self.all().into_iter().find(|(_, p, _)| p.fingerprint == fingerprint).map(|(name, _, _)| name)
    }

    pub fn get(&self, name: &str) -> Option<&Peer> {
        self.own.get(name).or_else(|| self.shared.get(name))
    }

    /// Every peer as (name, peer, comes_from_devices_file).
    pub fn all(&self) -> Vec<(&str, &Peer, bool)> {
        let own = self.own.iter().map(|(n, p)| (n.as_str(), p, false));
        let shared = self.shared.iter().filter(|(n, _)| !self.own.contains_key(*n)).map(|(n, p)| (n.as_str(), p, true));
        own.chain(shared).collect()
    }

    pub fn trust_map(&self) -> TrustMap {
        self.all().into_iter().map(|(name, p, _)| (p.fingerprint.clone(), name.to_string())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "4318d27cbef3fbcde7f372b712ec80d5b7abd9c490d24714ce0a02c3db788d84";
    const B: &str = "48840282d0e16fa2e2b55ab0e10833a0d5c438373177a0a77af885151b22dd95";

    #[test]
    fn parses_devices_with_comments_and_skips_self() {
        let text = format!("# header\n\nshiloh {A} 100.1.1.1  # a trailing comment\nmanassas {} \nme {B}\n", B.to_uppercase().replace("ME", "me"));
        let peers = parse_devices(&text, B).unwrap();
        assert_eq!(peers.len(), 1, "own fingerprint is skipped");
        assert_eq!(peers["shiloh"].addr.as_deref(), Some("100.1.1.1"));
        let all = parse_devices(&text, "x").unwrap();
        assert_eq!(all["manassas"].fingerprint, B, "fingerprints are normalised to lowercase");
        assert_eq!(all["manassas"].addr, None);
    }

    #[test]
    fn rejects_malformed_lines_instead_of_ignoring_them() {
        assert!(parse_devices("justaname\n", "x").unwrap_err().to_string().contains("line 1"));
        assert!(parse_devices(&format!("ok {A}\nbad nothex\n"), "x").unwrap_err().to_string().contains("64 hex"));
        assert!(parse_devices(&format!("n {}\n", &A[..63]), "x").is_err());
    }

    #[test]
    fn hand_added_peers_win_and_only_they_are_saved() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("devices.txt");
        std::fs::write(&file, format!("shiloh {A} 1.1.1.1\n")).unwrap();
        set_devices_file(dir.path(), Some(file)).unwrap();

        let mut peers = Peers::load(dir.path(), "me").unwrap();
        assert_eq!(peers.get("shiloh").unwrap().addr.as_deref(), Some("1.1.1.1"));
        peers.add("shiloh", B, Some("2.2.2.2".into())).unwrap();
        peers.add("phone", A, None).unwrap();
        peers.save().unwrap();

        let reloaded = Peers::load(dir.path(), "me").unwrap();
        assert_eq!(reloaded.get("shiloh").unwrap().fingerprint, B, "manual entry shadows the shared one");
        assert_eq!(reloaded.all().len(), 2);
        assert_eq!(reloaded.name_of(A), Some("phone"));
        assert_eq!(reloaded.trust_map().len(), 2);
        assert!(!std::fs::read_to_string(dir.path().join("peers.json")).unwrap().contains("1.1.1.1"));
    }

    #[test]
    fn a_missing_devices_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), r#"{"devices_file":"nope.txt"}"#).unwrap();
        assert!(Peers::load(dir.path(), "me").is_err());
    }
}
