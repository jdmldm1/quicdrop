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

use crate::{
    connect::connect,
    identity::is_fingerprint,
    net, relay,
    server::Ctx,
    syncstate,
    wire::{finish, read_msg_max, write_msg},
    Identity, Peer, Peers, ALPN_MESH, DEFAULT_PORT,
};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{
    task::JoinSet,
    time::{interval, timeout, MissedTickBehavior},
};

const MAX_ENTRIES: usize = 2000;
const MAX_ADDRS: usize = 8;
const MAX_MESH_MSG: usize = 1 << 20;
/// How many seconds another device's clock may run ahead before its timestamps are pulled back.
const FUTURE_SLACK: u64 = 300;
/// How often a running receiver talks to the other devices.
const ROUND: Duration = Duration::from_secs(30);
/// How long one address of a device gets to complete an exchange.
const ATTEMPT: Duration = Duration::from_secs(6);

/// Serialises read-merge-write of `mesh.json` inside this process.
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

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

impl Entry {
    fn new(fingerprint: &str, name: &str, addrs: Vec<String>, updated: u64) -> Self {
        Self { fingerprint: fingerprint.into(), name: net::plain_name(name), addrs, updated, removed: false }
    }
}

/// A total order, so two devices comparing the same pair of entries always pick the same winner.
fn rank(e: &Entry) -> (u64, bool, &str, &[String]) {
    (e.updated, e.removed, &e.name, &e.addrs)
}

fn plain_addr(a: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']');
    !a.is_empty() && a.len() <= 255 && a.chars().all(plain)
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
        let _guard = lock();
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
            if !is_fingerprint(&e.fingerprint) || e.fingerprint == own {
                continue;
            }
            let clean = Entry {
                name: net::plain_name(&e.name),
                addrs: e.addrs.into_iter().filter(|a| plain_addr(a)).take(MAX_ADDRS).collect(),
                updated: e.updated.min(now + FUTURE_SLACK),
                ..e
            };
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
        self.entries.insert(fingerprint.into(), Entry::new(fingerprint, name, addrs, 1));
        true
    }

    /// Set (or re-add) a device. `addrs: None` keeps the addresses we already know.
    pub fn upsert(&mut self, fingerprint: &str, name: &str, addrs: Option<Vec<String>>, now: u64) {
        let known = self.entries.get(fingerprint);
        let addrs = addrs.or_else(|| known.map(|e| e.addrs.clone())).unwrap_or_default();
        let updated = now.max(known.map_or(0, |e| e.updated + 1));
        self.entries.insert(fingerprint.into(), Entry::new(fingerprint, name, addrs, updated));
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
    let _guard = lock();
    let mut mesh = Mesh::load(dir)?;
    if let Some(e) = mesh.entries.get(&id.fingerprint) {
        // With no network there is nothing new to say, and the addresses others know are worth keeping.
        if addrs.is_empty() || (!e.removed && e.name == net::plain_name(name) && e.addrs == addrs) {
            return Ok(false);
        }
    }
    mesh.upsert(&id.fingerprint, name, Some(addrs), syncstate::now());
    mesh.write(dir)?;
    Ok(true)
}

/// Merge another device's list into ours. Returns how many entries were new to us.
fn absorb(dir: &Path, own: &str, entries: Vec<Entry>) -> Result<usize> {
    let _guard = lock();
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

/// Answer one device-list exchange: take its entries, reply with ours (after merging, so both
/// sides end up identical). Returns how many entries were new to us.
pub(crate) async fn serve_conn(conn: quinn::Connection, dir: &Path, own: &str) -> Result<usize> {
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let theirs: Exchange = read_msg_max(&mut rx, MAX_MESH_MSG).await?;
    let changed = absorb(dir, own, theirs.entries)?;
    write_msg(&mut tx, &Exchange { entries: snapshot(dir) }).await?;
    finish(&mut tx).await?;
    Ok(changed)
}

async fn exchange_at(id: &Identity, dir: &Path, fingerprint: &str, addr: &str) -> Result<usize> {
    let socket = net::resolve(addr, DEFAULT_PORT).await?;
    let conn = connect(id, fingerprint, socket, &[ALPN_MESH]).await?;
    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &Exchange { entries: snapshot(dir) }).await?;
    tx.finish()?;
    let reply: Exchange = read_msg_max(&mut rx, MAX_MESH_MSG).await?;
    conn.close(0u32.into(), b"done");
    absorb(dir, &id.fingerprint, reply.entries)
}

/// Swap device lists with one peer, trying each of its addresses in turn. Returns how many entries
/// were new to us.
pub async fn exchange(id: &Identity, dir: &Path, peer: &Peer) -> Result<usize> {
    let mut last = anyhow!("no address known for this device");
    for addr in peer.addresses_live() {
        match timeout(ATTEMPT, exchange_at(id, dir, &peer.fingerprint, &addr)).await {
            Ok(Ok(changed)) => return Ok(changed),
            Ok(Err(e)) => last = e.context(addr),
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
pub async fn sync_once(id: &Identity, dir: &Path, log: &(impl Fn(String) + ?Sized)) -> Result<Round> {
    // Direct addresses first; the relay (if this device uses one) is the last resort.
    let mut addrs = net::local_addrs();
    addrs.extend(relay::advertised(dir));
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
pub(crate) async fn sync_loop(id: Identity, ctx: Arc<Ctx>) {
    let mut tick = interval(ROUND);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(e) = sync_once(&id, &ctx.dir, &*ctx.log).await {
            (ctx.log)(format!("device list sync failed: {e:#}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{device, free_addr};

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
            Entry {
                addrs: vec!["ok.example".into(), "a b;rm".into(), "".into()],
                ..entry(B, "Evil Name/../", 9_999_999_999, false)
            },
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
        let laptop = device();
        let announce = |addrs: &[&str]| {
            let addrs = addrs.iter().map(|a| a.to_string()).collect();
            announce(laptop.path(), &laptop.id, "laptop", addrs).unwrap()
        };
        let updated = || Mesh::load(laptop.path()).unwrap().entries[&laptop.id.fingerprint].updated;
        assert!(announce(&["10.0.0.5"]));
        let first = updated();
        assert!(!announce(&["10.0.0.5"]));
        assert!(announce(&["10.0.0.6"]));
        assert!(updated() > first);
        assert!(!announce(&[]), "no network must not erase known addresses");
    }

    #[tokio::test]
    async fn a_device_paired_with_one_member_reaches_the_whole_mesh() {
        let (a, hub, carol) = (device(), device(), device());
        let addr = free_addr();
        a.trust("hub", &hub, Some(addr.to_string()));
        hub.trust("a", &a, None);
        hub.trust("carol", &carol, None); // carol joins the mesh by pairing with the hub only
        let server = hub.serve(addr, |_| {}).await;

        let hub_seen_by_a = a.peers().get("hub").unwrap().clone();
        assert!(a.peers().name_of(&carol.id.fingerprint).is_none());
        assert!(exchange(&a.id, a.path(), &hub_seen_by_a).await.unwrap() >= 1);
        assert_eq!(a.peers().name_of(&carol.id.fingerprint), Some("carol"), "a learned about carol through the hub");

        // A removal made at a spreads back to the hub.
        let mut peers = a.peers();
        assert!(peers.remove("carol"));
        peers.save().unwrap();
        exchange(&a.id, a.path(), &hub_seen_by_a).await.unwrap();
        assert!(hub.peers().name_of(&carol.id.fingerprint).is_none(), "the hub no longer trusts carol");
        server.abort();
    }

    #[tokio::test]
    async fn an_unpaired_device_cannot_read_or_change_the_list() {
        let (stranger, hub, friend) = (device(), device(), device());
        hub.trust("friend", &friend, None);
        let addr = free_addr();
        let server = hub.serve(addr, |_| {}).await;
        assert!(exchange(&stranger.id, stranger.path(), &hub.as_peer(addr)).await.is_err());
        assert!(Mesh::load(stranger.path()).unwrap().is_empty());
        assert!(hub.peers().name_of(&stranger.id.fingerprint).is_none());
        server.abort();
    }
}
