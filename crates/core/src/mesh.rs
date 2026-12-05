//! The device list, replicated across every paired device by QuicDrop itself.
//!
//! Each device keeps `mesh.json`: one entry per device (keyed by certificate fingerprint) with its
//! name, the addresses it can be reached on, and when the entry last changed. Paired devices
//! exchange their lists over a mutually authenticated connection (ALPN `quicdrop-mesh/1`) and keep,
//! per device, the newest entry, so every device converges on the same list. A device that is
//! removed is kept as a *tombstone* so the removal spreads instead of being undone by a device that
//! has not heard of it yet.
//!
//! Trust is transitive by design: pairing a new device with any one member makes it a member of the
//! whole mesh (its fingerprint reaches everyone within about 30 seconds). Anyone you do not want
//! must be removed (`qd peer rm`), which also spreads.
//!
//! Nothing here goes through source control, and no Tailscale is needed: addresses are whatever each
//! device reports for itself (Tailscale and/or its LAN address).

use crate::{net, pair::peer_name, peers::Peers, syncstate, tls, transfer::{self, read_msg_max, write_msg, Log}, Identity, ALPN_MESH, DEFAULT_PORT};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::{Path, PathBuf}, sync::Mutex, time::Duration};
use tokio::task::JoinSet;

const MAX_ENTRIES: usize = 2000;
const MAX_ADDRS: usize = 8;
const MAX_MESH_MSG: usize = 1 << 20;
const FUTURE_SLACK: u64 = 300;
/// How often a running receiver talks to the other devices.
const ROUND: Duration = Duration::from_secs(30);

/// Serialises read-merge-write of `mesh.json` inside this process.
static LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub fingerprint: String,
    pub name: String,
    /// `host` or `host:port`, best first.
    #[serde(default)]
    pub addrs: Vec<String>,
    /// Unix seconds of the last change; the newest entry for a fingerprint wins.
    pub updated: u64,
    #[serde(default)]
    pub removed: bool,
}

/// A total order, so two devices comparing the same pair of entries always pick the same winner.
fn rank(e: &Entry) -> (u64, bool, &str, &[String]) {
    (e.updated, e.removed, &e.name, &e.addrs)
}

fn plain_addr(a: &str) -> bool {
    !a.is_empty() && a.len() <= 255 && a.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
}

fn good_fingerprint(fp: &str) -> bool {
    fp.len() == 64 && fp.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Default, Serialize, Deserialize, Clone, Debug)]
pub struct Mesh {
    pub entries: BTreeMap<String, Entry>,
}

impl Mesh {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join("mesh.json")
    }

    pub fn load(dir: &Path) -> Result<Self> {
        match std::fs::read(Self::path(dir)) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Write atomically (a reader never sees half a file), merging with whatever is on disk first,
    /// so two processes saving at once lose nothing.
    pub fn save(&self, dir: &Path) -> Result<()> {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut merged = Self::load(dir).unwrap_or_default();
        for e in self.entries.values() {
            merged.merge_entry(e.clone());
        }
        merged.write(dir)
    }

    fn write(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join("mesh.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, Self::path(dir))?;
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Keep `e` if it is newer than what we have. True if it changed anything.
    fn merge_entry(&mut self, e: Entry) -> bool {
        match self.entries.get(&e.fingerprint) {
            Some(cur) if rank(cur) >= rank(&e) => false,
            _ => {
                self.entries.insert(e.fingerprint.clone(), e);
                true
            }
        }
    }

    /// Merge entries received from another device: validated, never about ourselves, and with
    /// timestamps from the far future pulled back (they could otherwise never be overruled).
    pub fn merge_incoming(&mut self, incoming: Vec<Entry>, own: &str, now: u64) -> usize {
        let mut changed = 0;
        for e in incoming.into_iter().take(MAX_ENTRIES) {
            if !good_fingerprint(&e.fingerprint) || e.fingerprint == own {
                continue;
            }
            let addrs: Vec<String> = e.addrs.into_iter().filter(|a| plain_addr(a)).take(MAX_ADDRS).collect();
            let clean = Entry { name: peer_name(&e.name), addrs, updated: e.updated.min(now + FUTURE_SLACK), ..e };
            changed += self.merge_entry(clean) as usize;
        }
        changed
    }

    /// Add `fingerprint` as a known device if nothing (not even a removal) is recorded for it yet.
    /// Used to bring in old `peers.json` and `devices.txt` entries without overriding newer news.
    pub fn seed(&mut self, fingerprint: &str, name: &str, addrs: Vec<String>) -> bool {
        if self.entries.contains_key(fingerprint) {
            return false;
        }
        self.entries.insert(fingerprint.into(), Entry { fingerprint: fingerprint.into(), name: peer_name(name), addrs, updated: 1, removed: false });
        true
    }

    /// Set (or re-add) a device. `addrs: None` keeps the addresses we already know.
    pub fn upsert(&mut self, fingerprint: &str, name: &str, addrs: Option<Vec<String>>, now: u64) {
        let addrs = addrs.or_else(|| self.entries.get(fingerprint).map(|e| e.addrs.clone())).unwrap_or_default();
        let updated = now.max(self.entries.get(fingerprint).map_or(0, |e| e.updated + 1));
        self.entries.insert(fingerprint.into(), Entry { fingerprint: fingerprint.into(), name: peer_name(name), addrs, updated, removed: false });
    }

    /// Mark a device as removed everywhere.
    pub fn tombstone(&mut self, fingerprint: &str, now: u64) {
        if let Some(e) = self.entries.get_mut(fingerprint) {
            e.removed = true;
            e.updated = now.max(e.updated + 1);
        }
    }
}

/// Tell the mesh this device's own name and addresses (only touches the file if they changed).
pub fn announce(dir: &Path, id: &Identity, name: &str, addrs: Vec<String>) -> Result<bool> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut mesh = Mesh::load(dir)?;
    let name = peer_name(name);
    let same = mesh.entries.get(&id.fingerprint).is_some_and(|e| !e.removed && e.name == name && (addrs.is_empty() || e.addrs == addrs));
    if same || (addrs.is_empty() && mesh.entries.contains_key(&id.fingerprint)) {
        return Ok(false);
    }
    mesh.upsert(&id.fingerprint, &name, Some(addrs), syncstate::now());
    mesh.write(dir)?;
    Ok(true)
}

fn absorb(dir: &Path, own: &str, entries: Vec<Entry>) -> Result<usize> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut mesh = Mesh::load(dir)?;
    let changed = mesh.merge_incoming(entries, own, syncstate::now());
    if changed > 0 {
        mesh.write(dir)?;
    }
    Ok(changed)
}

fn snapshot(dir: &Path) -> Vec<Entry> {
    Mesh::load(dir).map(|m| m.entries.into_values().collect()).unwrap_or_default()
}

#[derive(Serialize, Deserialize)]
struct Exchange {
    entries: Vec<Entry>,
}

/// Where a running receiver keeps the mesh, handed to its connection handler.
#[derive(Clone)]
pub struct Ctx {
    pub dir: PathBuf,
    pub own: String,
}

/// Answer one device-list exchange: take its entries, reply with ours (after merging, so both
/// sides end up identical). Returns how many entries were new to us.
pub(crate) async fn serve_conn(conn: quinn::Connection, ctx: &Ctx) -> Result<usize> {
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let theirs: Exchange = read_msg_max(&mut rx, MAX_MESH_MSG).await?;
    let changed = absorb(&ctx.dir, &ctx.own, theirs.entries)?;
    write_msg(&mut tx, &Exchange { entries: snapshot(&ctx.dir) }).await?;
    tx.finish()?;
    let _ = tx.stopped().await;
    Ok(changed)
}

async fn exchange_at(id: &Identity, dir: &Path, fingerprint: &str, addr: &str) -> Result<usize> {
    let socket = net::resolve(addr, DEFAULT_PORT).await?;
    let conn = transfer::connect_alpn(id, fingerprint, socket, &[ALPN_MESH]).await?;
    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &Exchange { entries: snapshot(dir) }).await?;
    tx.finish()?;
    let reply: Exchange = read_msg_max(&mut rx, MAX_MESH_MSG).await?;
    conn.close(0u32.into(), b"done");
    absorb(dir, &id.fingerprint, reply.entries)
}

/// Swap device lists with one peer, trying each of its addresses in turn. Returns how many entries
/// were new to us.
pub async fn exchange(id: &Identity, dir: &Path, peer: &crate::Peer) -> Result<usize> {
    let mut last = anyhow!("no address known for this device");
    for addr in peer.addresses_live() {
        match tokio::time::timeout(Duration::from_secs(6), exchange_at(id, dir, &peer.fingerprint, &addr)).await {
            Ok(Ok(changed)) => return Ok(changed),
            Ok(Err(e)) => last = e.context(addr.to_string()),
            Err(_) => last = anyhow!("{addr}: timed out"),
        }
    }
    Err(last)
}

/// What one round of syncing achieved.
#[derive(Debug, Default)]
pub struct Round {
    pub reached: usize,
    pub total: usize,
    /// Entries that were new to this device.
    pub changed: usize,
}

/// Announce this device, then swap lists with every paired device that is reachable right now.
pub async fn sync_once(id: &Identity, dir: &Path, log: &Log) -> Result<Round> {
    // Direct addresses first; the relay (if this device uses one) is the last resort.
    let mut addrs = net::local_addrs();
    addrs.extend(crate::relay::advertised(dir));
    announce(dir, id, &net::device_name(), addrs)?;
    let peers = Peers::load(dir, &id.fingerprint)?;
    let mut tasks = JoinSet::new();
    for (name, peer) in peers.all() {
        let (id, dir, name, peer) = (id.clone(), dir.to_path_buf(), name.to_string(), peer.clone());
        tasks.spawn(async move { (name, exchange(&id, &dir, &peer).await) });
    }
    let mut round = Round { total: peers.all().len(), ..Round::default() };
    while let Some(done) = tasks.join_next().await {
        if let Ok((name, Ok(changed))) = done {
            round.reached += 1;
            round.changed += changed;
            if changed > 0 {
                log(format!("device list: {changed} update(s) from {name}"));
            }
        }
    }
    let error = (round.total > 0 && round.reached == 0).then_some("no paired device reachable");
    let _ = syncstate::record(dir, error);
    Ok(round)
}

/// Sync with the other devices every 30 seconds, for as long as it is polled.
pub async fn sync_loop(id: Identity, dir: PathBuf, log: Log) {
    let mut tick = tokio::time::interval(ROUND);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(e) = sync_once(&id, &dir, &log).await {
            log(format!("device list sync failed: {e:#}"));
        }
    }
}

/// True if a connection negotiated the device-list protocol.
pub(crate) fn wants(conn: &quinn::Connection) -> bool {
    tls::is_mesh(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "4318d27cbef3fbcde7f372b712ec80d5b7abd9c490d24714ce0a02c3db788d84";
    const B: &str = "48840282d0e16fa2e2b55ab0e10833a0d5c438373177a0a77af885151b22dd95";
    const ME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn entry(fp: &str, name: &str, updated: u64, removed: bool) -> Entry {
        Entry { fingerprint: fp.into(), name: name.into(), addrs: vec!["10.0.0.1".into()], updated, removed }
    }

    #[test]
    fn the_newest_entry_wins_and_order_does_not_matter() {
        let (old, new) = (entry(A, "old", 10, false), entry(A, "new", 20, false));
        let mut one = Mesh::default();
        one.merge_incoming(vec![old.clone(), new.clone()], ME, 100);
        let mut two = Mesh::default();
        two.merge_incoming(vec![new, old], ME, 100);
        assert_eq!(one.entries[A].name, "new");
        assert_eq!(one.entries, two.entries, "converges whichever arrives first");
    }

    #[test]
    fn a_removal_spreads_and_is_not_undone_by_an_older_entry() {
        let mut m = Mesh::default();
        m.merge_incoming(vec![entry(A, "a", 10, false)], ME, 100);
        m.merge_incoming(vec![entry(A, "a", 30, true)], ME, 100);
        assert!(m.entries[A].removed);
        assert_eq!(m.merge_incoming(vec![entry(A, "a", 20, false)], ME, 100), 0, "stale re-add is ignored");
        assert!(m.entries[A].removed);
        m.upsert(A, "a", None, 200);
        assert!(!m.entries[A].removed, "a deliberate re-add after the removal wins");
    }

    #[test]
    fn hostile_entries_are_cleaned_or_dropped() {
        let mut m = Mesh::default();
        let bad = vec![
            entry("nothex", "x", 5, false),
            entry(ME, "me", 5, true),
            Entry { addrs: vec!["ok.example".into(), "a b;rm".into(), "".into()], ..entry(B, "Evil Name/../", 9_999_999_999, false) },
        ];
        assert_eq!(m.merge_incoming(bad, ME, 1000), 1);
        assert!(!m.entries.contains_key(ME), "nobody else decides about this device");
        let e = &m.entries[B];
        assert_eq!(e.addrs, vec!["ok.example"]);
        assert_eq!(e.name, "evil-name----");
        assert_eq!(e.updated, 1300, "far-future timestamps are pulled back");
    }

    #[test]
    fn seeding_never_overrides_what_the_mesh_already_knows() {
        let mut m = Mesh::default();
        m.upsert(A, "a", Some(vec![]), 50);
        m.tombstone(A, 60);
        assert!(!m.seed(A, "a", vec![]), "a removed device is not resurrected by an old file");
        assert!(m.seed(B, "b", vec!["1.1.1.1".into()]));
        assert_eq!(m.entries[B].updated, 1);
    }

    #[test]
    fn announce_only_writes_when_something_changed() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::load_or_create(dir.path()).unwrap();
        assert!(announce(dir.path(), &id, "laptop", vec!["10.0.0.5".into()]).unwrap());
        let first = Mesh::load(dir.path()).unwrap().entries[&id.fingerprint].updated;
        assert!(!announce(dir.path(), &id, "laptop", vec!["10.0.0.5".into()]).unwrap());
        assert!(announce(dir.path(), &id, "laptop", vec!["10.0.0.6".into()]).unwrap());
        assert!(Mesh::load(dir.path()).unwrap().entries[&id.fingerprint].updated > first);
        assert!(!announce(dir.path(), &id, "laptop", vec![]).unwrap(), "no network must not erase known addresses");
    }

    struct Node {
        _dir: tempfile::TempDir,
        path: PathBuf,
        id: Identity,
    }

    fn node() -> Node {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let id = Identity::load_or_create(&path).unwrap();
        Node { _dir: dir, path, id }
    }

    fn pair(a: &Node, a_calls_b: &str, b: &Node) {
        let mut pa = Peers::load(&a.path, &a.id.fingerprint).unwrap();
        pa.add("peer", &b.id.fingerprint, Some(a_calls_b.into())).unwrap();
        pa.save().unwrap();
        let mut pb = Peers::load(&b.path, &b.id.fingerprint).unwrap();
        pb.add("peer", &a.id.fingerprint, None).unwrap();
        pb.save().unwrap();
    }

    #[tokio::test]
    async fn a_device_paired_with_one_member_reaches_the_whole_mesh() {
        let (a, hub, c) = (node(), node(), node());
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let hub_addr = format!("127.0.0.1:{port}");
        pair(&a, &hub_addr, &hub);
        // `c` joins the mesh by pairing with the hub only.
        let mut hub_peers = Peers::load(&hub.path, &hub.id.fingerprint).unwrap();
        hub_peers.add("carol", &c.id.fingerprint, None).unwrap();
        hub_peers.save().unwrap();

        let (hub_id, hub_dir) = (hub.id.clone(), hub.path.clone());
        let server = tokio::spawn(async move { transfer::serve_mesh(&hub_id, &hub_dir, format!("127.0.0.1:{port}").parse().unwrap(), std::env::temp_dir().join("qd-mesh-test"), |_| {}).await });
        tokio::time::sleep(Duration::from_millis(400)).await;

        let hub_as_seen_by_a = Peers::load(&a.path, &a.id.fingerprint).unwrap().get("peer").unwrap().clone();
        assert!(Peers::load(&a.path, &a.id.fingerprint).unwrap().name_of(&c.id.fingerprint).is_none());
        let learned = exchange(&a.id, &a.path, &hub_as_seen_by_a).await.unwrap();
        assert!(learned >= 1);
        let after = Peers::load(&a.path, &a.id.fingerprint).unwrap();
        assert!(after.name_of(&c.id.fingerprint).is_some(), "a learned about c through the hub");

        // a removal made at a spreads back to the hub.
        let mut pa = Peers::load(&a.path, &a.id.fingerprint).unwrap();
        let carol = pa.name_of(&c.id.fingerprint).unwrap().to_string();
        assert!(pa.remove(&carol));
        pa.save().unwrap();
        exchange(&a.id, &a.path, &hub_as_seen_by_a).await.unwrap();
        assert!(Peers::load(&hub.path, &hub.id.fingerprint).unwrap().name_of(&c.id.fingerprint).is_none(), "the hub no longer trusts c");
        server.abort();
    }

    #[tokio::test]
    async fn an_unpaired_device_cannot_read_or_change_the_list() {
        let (stranger, hub) = (node(), node());
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut hp = Peers::load(&hub.path, &hub.id.fingerprint).unwrap();
        hp.add("x", &"b".repeat(64), None).unwrap();
        hp.save().unwrap();
        let (hub_id, hub_dir) = (hub.id.clone(), hub.path.clone());
        let server = tokio::spawn(async move { transfer::serve_mesh(&hub_id, &hub_dir, format!("127.0.0.1:{port}").parse().unwrap(), std::env::temp_dir().join("qd-mesh-test"), |_| {}).await });
        tokio::time::sleep(Duration::from_millis(400)).await;
        let peer = crate::Peer { fingerprint: hub.id.fingerprint.clone(), addr: Some(format!("127.0.0.1:{port}")), alt: vec![] };
        assert!(exchange(&stranger.id, &stranger.path, &peer).await.is_err());
        assert!(Mesh::load(&stranger.path).unwrap().is_empty());
        server.abort();
    }
}
