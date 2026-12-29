//! Drop folders: anything you move into `<outbox>/<device>/` is sent to that device, then moved
//! aside into `<outbox>/.sent/` (and forgotten after three days). A file is only picked up once it
//! has stopped changing, so a copy that is still in progress is not sent half-finished.

use anyhow::Result;
use quicdrop_api::Node;
use quicdrop_core::{Identity, Peers};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

const POLL: Duration = Duration::from_secs(3);
/// How long to leave a device alone after a send to it failed.
const RETRY: Duration = Duration::from_secs(60);
/// How long sent items are kept.
const KEEP: Duration = Duration::from_secs(3 * 24 * 3600);

pub fn default_root() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("quicdrop").join("outbox"))
}

/// Total size and newest time: a cheap summary that changes while something is still being written.
type Stamp = (u64, SystemTime);

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_dir() {
        return Some((meta.len(), meta.modified().ok()?));
    }
    let (mut size, mut newest) = (0, meta.modified().ok()?);
    for entry in fs::read_dir(path).ok()?.flatten() {
        let (s, t) = stamp(&entry.path())?;
        size += s;
        newest = newest.max(t);
    }
    Some((size, newest))
}

/// Send whatever appears under `root`, for as long as it is polled.
pub async fn watch(dir: &Path, id: &Identity, root: &Path, log: impl Fn(String)) {
    let mut outbox = Outbox { dir, id, root, log, seen: HashMap::new(), retry_at: HashMap::new() };
    let mut tick = tokio::time::interval(POLL);
    loop {
        tick.tick().await;
        if let Err(e) = outbox.round().await {
            (outbox.log)(format!("outbox: {e:#}"));
        }
    }
}

struct Outbox<'a, L> {
    /// This device's config folder.
    dir: &'a Path,
    id: &'a Identity,
    root: &'a Path,
    log: L,
    /// What each waiting item looked like last time.
    seen: HashMap<PathBuf, Stamp>,
    /// Devices that could not be reached, and when to try again.
    retry_at: HashMap<String, Instant>,
}

impl<L: Fn(String)> Outbox<'_, L> {
    async fn round(&mut self) -> Result<()> {
        let peers = Peers::load(self.dir, &self.id.fingerprint)?;
        let mut waiting = Vec::new();
        for (name, _) in peers.all() {
            let folder = self.root.join(name);
            fs::create_dir_all(&folder)?;
            let ready = self.ready(&folder, &mut waiting)?;
            let resting = self.retry_at.get(name).is_some_and(|until| *until > Instant::now());
            if !ready.is_empty() && !resting {
                self.send(name, ready).await?;
            }
        }
        self.seen.retain(|path, _| waiting.contains(path));
        prune(&self.root.join(".sent"));
        Ok(())
    }

    /// The items in `folder` that have stopped changing. Everything found there is added to `waiting`.
    fn ready(&mut self, folder: &Path, waiting: &mut Vec<PathBuf>) -> Result<Vec<PathBuf>> {
        let mut ready = Vec::new();
        for entry in fs::read_dir(folder)?.flatten() {
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Some(now) = stamp(&path) else { continue };
            waiting.push(path.clone());
            if age(now.1) >= POLL && self.seen.get(&path) == Some(&now) {
                ready.push(path);
            } else {
                self.seen.insert(path, now);
            }
        }
        Ok(ready)
    }

    async fn send(&mut self, name: &str, items: Vec<PathBuf>) -> Result<()> {
        let node = Node::open(self.dir)?;
        (self.log)(format!("outbox: sending {} item(s) to {name}", items.len()));
        match node.send(name, &items, None, 4, |_| {}).await {
            Ok(done) => {
                (self.log)(format!("outbox: sent {} file(s) to {name}", done.files));
                self.move_aside(name, items)
            }
            Err(e) => {
                (self.log)(format!("outbox: could not send to {name} ({e:#}); trying again in a minute"));
                self.retry_at.insert(name.to_string(), Instant::now() + RETRY);
                Ok(())
            }
        }
    }

    fn move_aside(&mut self, name: &str, items: Vec<PathBuf>) -> Result<()> {
        let sent = self.root.join(".sent").join(name);
        fs::create_dir_all(&sent)?;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_secs();
        for path in items {
            self.seen.remove(&path);
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            if fs::rename(&path, sent.join(format!("{now}-{file}"))).is_err() {
                (self.log)(format!("outbox: could not move {} aside; it will be sent again", path.display()));
            }
        }
        Ok(())
    }
}

fn age(time: SystemTime) -> Duration {
    SystemTime::now().duration_since(time).unwrap_or_default()
}

/// Forget sent items older than [`KEEP`].
fn prune(sent: &Path) {
    let devices = fs::read_dir(sent).into_iter().flatten().flatten();
    for item in devices.flat_map(|device| fs::read_dir(device.path())).flatten().flatten() {
        let old = item.metadata().and_then(|m| m.modified()).is_ok_and(|t| age(t) > KEEP);
        if old {
            let path = item.path();
            let _ = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        }
    }
}
