//! The paired devices, by name: a view of the replicated device list for everything that sends or receives.

use crate::{discover, identity::is_fingerprint, mesh::Mesh, syncstate};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Peer {
    pub fingerprint: String,
    /// Preferred `host` or `host:port` (a Tailscale or LAN address, or a name).
    pub addr: Option<String>,
    /// Further addresses to try if `addr` does not answer.
    #[serde(default)]
    pub alt: Vec<String>,
}

impl Peer {
    /// Every address to try, best first.
    pub fn addresses(&self) -> Vec<&str> {
        self.addr.iter().chain(&self.alt).map(String::as_str).collect()
    }

    /// Like [`Peer::addresses`], but with wherever the device was just seen on the local network first.
    pub fn addresses_live(&self) -> Vec<String> {
        let mut all = discover::live(&self.fingerprint);
        for a in self.addresses() {
            if !all.iter().any(|x| x == a) {
                all.push(a.to_string());
            }
        }
        all
    }
}

/// Trusted fingerprint -> device name.
pub type TrustMap = BTreeMap<String, String>;

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    /// A shared `devices.txt`, merged in on every load.
    devices_file: Option<PathBuf>,
    /// `false` turns off finding devices on the local network (mDNS); unset means on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery: Option<bool>,
}

#[derive(Serialize, Deserialize, Default)]
struct PeersFile {
    peers: BTreeMap<String, Peer>,
}

fn settings_path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

fn read_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    if path.exists() {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    } else {
        Ok(T::default())
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    Ok(std::fs::write(path, serde_json::to_vec_pretty(value)?)?)
}

/// The `devices.txt` this device imports from, if any.
pub fn devices_file(dir: &Path) -> Result<Option<PathBuf>> {
    Ok(read_json::<Settings>(&settings_path(dir))?.devices_file)
}

pub fn set_devices_file(dir: &Path, file: Option<PathBuf>) -> Result<()> {
    let path = settings_path(dir);
    let devices_file = file.map(std::fs::canonicalize).transpose()?;
    write_json(&path, &Settings { devices_file, ..read_json(&path)? })
}

/// Whether to find devices on the local network by themselves (mDNS). On unless settings.json says
/// `"discovery": false`: worth it on a machine with very many network interfaces, such as a Kubernetes
/// node, where the mDNS thread works on every one of them and can keep a processor core busy.
pub fn discovery(dir: &Path) -> Result<bool> {
    Ok(read_json::<Settings>(&settings_path(dir))?.discovery.unwrap_or(true))
}

fn normalize(fingerprint: &str) -> Result<String> {
    let fp = fingerprint.trim().to_lowercase();
    ensure!(is_fingerprint(&fp), "fingerprint must be 64 hex characters (SHA-256)");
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
            peers
                .insert(name.to_string(), Peer { fingerprint, addr: fields.next().map(String::from), alt: Vec::new() });
        }
    }
    Ok(peers)
}

/// Bring a pre-mesh `peers.json` into the list, once. True if there was one.
fn import_legacy(dir: &Path, mesh: &mut Mesh) -> Result<bool> {
    let legacy = dir.join("peers.json");
    if !legacy.exists() {
        return Ok(false);
    }
    for (name, p) in read_json::<PeersFile>(&legacy)?.peers {
        if let Ok(fingerprint) = normalize(&p.fingerprint) {
            mesh.seed(&fingerprint, &name, p.addr.into_iter().collect());
        }
    }
    let _ = std::fs::rename(&legacy, dir.join("peers.json.migrated"));
    Ok(true)
}

/// Bring in what the configured `devices.txt` lists and the mesh has never heard of. True if anything was new.
fn import_devices_file(dir: &Path, own: &str, mesh: &mut Mesh) -> Result<bool> {
    let Some(file) = devices_file(dir)? else { return Ok(false) };
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if mesh.is_empty() => return Err(anyhow!("{}: {e}", file.display())),
        Err(_) => return Ok(false),
    };
    let mut changed = false;
    for (name, p) in parse_devices(&text, own)? {
        changed |= mesh.seed(&p.fingerprint, &name, p.addr.into_iter().collect());
    }
    Ok(changed)
}

/// Paired devices: everything in the replicated device list ([`crate::mesh`]). Entries from an old
/// `peers.json` or from a `devices.txt` are brought into that list once, then it is the only source.
pub struct Peers {
    mesh: Mesh,
    dir: PathBuf,
    own: String,
    view: BTreeMap<String, Peer>,
}

impl Peers {
    /// A malformed devices file is an error, so a typo is never silently ignored. A missing one is
    /// fine once the mesh knows other devices (it was only ever a way to get them in).
    pub fn load(dir: &Path, own_fingerprint: &str) -> Result<Self> {
        let mut mesh = Mesh::load(dir)?;
        let migrated = import_legacy(dir, &mut mesh)?;
        let imported = import_devices_file(dir, own_fingerprint, &mut mesh)?;
        if migrated || imported {
            let _ = mesh.save(dir); // a read-only config dir still works for this run
        }
        let mut peers = Self { mesh, dir: dir.to_path_buf(), own: own_fingerprint.to_string(), view: BTreeMap::new() };
        peers.rebuild();
        Ok(peers)
    }

    fn rebuild(&mut self) {
        let mut view = BTreeMap::new();
        for e in self.mesh.entries.values().filter(|e| !e.removed && e.fingerprint != self.own) {
            let taken = view.contains_key(&e.name);
            let name = if taken { format!("{}-{}", e.name, &e.fingerprint[..4]) } else { e.name.clone() };
            let mut addrs = e.addrs.iter().cloned();
            view.insert(name, Peer { fingerprint: e.fingerprint.clone(), addr: addrs.next(), alt: addrs.collect() });
        }
        self.view = view;
    }

    /// Persist changes; they reach the other devices at their next sync.
    pub fn save(&self) -> Result<()> {
        self.mesh.save(&self.dir)
    }

    pub fn add(&mut self, name: &str, fingerprint: &str, addr: Option<String>) -> Result<()> {
        let fingerprint = normalize(fingerprint)?;
        self.mesh.upsert(&fingerprint, name, addr.map(|a| vec![a]), syncstate::now());
        self.rebuild();
        Ok(())
    }

    /// Remove a device here and, once synced, on every device.
    pub fn remove(&mut self, name: &str) -> bool {
        let Some(fingerprint) = self.view.get(name).map(|p| p.fingerprint.clone()) else { return false };
        self.mesh.tombstone(&fingerprint, syncstate::now());
        self.rebuild();
        true
    }

    /// The name a device is known by here, if it is paired.
    pub fn name_of(&self, fingerprint: &str) -> Option<&str> {
        self.all().into_iter().find(|(_, p)| p.fingerprint == fingerprint).map(|(name, _)| name)
    }

    pub fn get(&self, name: &str) -> Option<&Peer> {
        self.view.get(name)
    }

    /// [`Peers::get`], or an error that names the device.
    pub fn require(&self, name: &str) -> Result<&Peer> {
        self.get(name).with_context(|| format!("unknown device {name}; pair first"))
    }

    /// Every paired device as (name, peer).
    pub fn all(&self) -> Vec<(&str, &Peer)> {
        self.view.iter().map(|(n, p)| (n.as_str(), p)).collect()
    }

    pub fn trust_map(&self) -> TrustMap {
        self.all().into_iter().map(|(name, p)| (p.fingerprint.clone(), name.to_string())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "4318d27cbef3fbcde7f372b712ec80d5b7abd9c490d24714ce0a02c3db788d84";
    const B: &str = "48840282d0e16fa2e2b55ab0e10833a0d5c438373177a0a77af885151b22dd95";

    #[test]
    fn parses_devices_with_comments_and_skips_self() {
        let text = format!(
            "# header\n\nshiloh {A} 100.1.1.1  # a trailing comment\nmanassas {} \nme {B}\n",
            B.to_uppercase().replace("ME", "me")
        );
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
    fn devices_file_and_old_peers_json_are_imported_once_into_the_mesh() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("devices.txt");
        std::fs::write(&file, format!("shiloh {A} 1.1.1.1\n")).unwrap();
        set_devices_file(dir.path(), Some(file.clone())).unwrap();
        std::fs::write(
            dir.path().join("peers.json"),
            format!(r#"{{"peers":{{"phone":{{"fingerprint":"{B}","addr":"2.2.2.2"}}}}}}"#),
        )
        .unwrap();

        let peers = Peers::load(dir.path(), "me").unwrap();
        assert_eq!(peers.get("shiloh").unwrap().addr.as_deref(), Some("1.1.1.1"));
        assert_eq!(peers.get("phone").unwrap().addr.as_deref(), Some("2.2.2.2"));
        assert!(dir.path().join("peers.json.migrated").exists() && !dir.path().join("peers.json").exists());

        std::fs::remove_file(&file).unwrap();
        let again = Peers::load(dir.path(), "me").unwrap();
        assert_eq!(again.all().len(), 2, "the file is no longer needed once imported");
    }

    #[test]
    fn removing_a_device_sticks_even_though_the_old_file_still_lists_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("devices.txt");
        std::fs::write(&file, format!("shiloh {A}\n")).unwrap();
        set_devices_file(dir.path(), Some(file)).unwrap();
        let mut peers = Peers::load(dir.path(), "me").unwrap();
        assert!(peers.remove("shiloh"));
        peers.save().unwrap();
        assert!(Peers::load(dir.path(), "me").unwrap().all().is_empty());
    }

    #[test]
    fn added_devices_persist_and_clashing_names_stay_distinct() {
        let dir = tempfile::tempdir().unwrap();
        let mut peers = Peers::load(dir.path(), "me").unwrap();
        peers.add("laptop", A, Some("10.0.0.2".into())).unwrap();
        peers.add("laptop", B, None).unwrap();
        peers.save().unwrap();
        let reloaded = Peers::load(dir.path(), "me").unwrap();
        assert_eq!(reloaded.all().len(), 2);
        assert_eq!(reloaded.trust_map().len(), 2);
        assert_eq!(reloaded.name_of(A).map(|n| n.starts_with("laptop")), Some(true));
    }

    #[test]
    fn discovery_is_on_unless_turned_off_and_survives_other_changes() {
        let dir = tempfile::tempdir().unwrap();
        assert!(discovery(dir.path()).unwrap());
        std::fs::write(dir.path().join("settings.json"), r#"{"devices_file":null}"#).unwrap();
        assert!(discovery(dir.path()).unwrap(), "settings from before this option existed");
        std::fs::write(dir.path().join("settings.json"), r#"{"devices_file":null,"discovery":false}"#).unwrap();
        assert!(!discovery(dir.path()).unwrap());
        set_devices_file(dir.path(), None).unwrap();
        assert!(!discovery(dir.path()).unwrap(), "changing the devices file must not turn it back on");
    }

    #[test]
    fn a_missing_devices_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), r#"{"devices_file":"nope.txt"}"#).unwrap();
        assert!(Peers::load(dir.path(), "me").is_err());
    }
}
