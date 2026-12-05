//! Drop folders: anything you move into `<outbox>/<device>/` is sent to that device, then moved
//! aside into `<outbox>/.sent/` (and forgotten after three days). A file is only picked up once it
//! has stopped changing, so a copy that is still in progress is not sent half-finished.

use anyhow::Result;
use quicdrop_core::{Identity, Peers};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const POLL: Duration = Duration::from_secs(3);
const KEEP: Duration = Duration::from_secs(3 * 24 * 3600);

pub fn default_root() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("quicdrop").join("outbox"))
}

/// A cheap summary that changes while something is still being written: total size and newest time.
fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_dir() {
        return Some((meta.len(), meta.modified().ok()?));
    }
    let (mut size, mut newest) = (0, meta.modified().ok()?);
    for entry in std::fs::read_dir(path).ok()?.flatten() {
        let (s, t) = stamp(&entry.path())?;
        size += s;
        newest = newest.max(t);
    }
    Some((size, newest))
}

pub async fn watch(dir: PathBuf, id: Identity, root: PathBuf, log: impl Fn(String) + Send + Sync + 'static) {
    let mut seen: HashMap<PathBuf, (u64, SystemTime)> = HashMap::new();
    let mut backoff: HashMap<String, std::time::Instant> = HashMap::new();
    let mut tick = tokio::time::interval(POLL);
    loop {
        tick.tick().await;
        if let Err(e) = round(&dir, &id, &root, &mut seen, &mut backoff, &log).await {
            log(format!("outbox: {e:#}"));
        }
    }
}

async fn round(
    dir: &Path,
    id: &Identity,
    root: &Path,
    seen: &mut HashMap<PathBuf, (u64, SystemTime)>,
    backoff: &mut HashMap<String, std::time::Instant>,
    log: &(impl Fn(String) + Send + Sync),
) -> Result<()> {
    let peers = Peers::load(dir, &id.fingerprint)?;
    let mut still_there = Vec::new();
    for (name, _) in peers.all() {
        let folder = root.join(name);
        std::fs::create_dir_all(&folder)?;
        let mut ready = Vec::new();
        for entry in std::fs::read_dir(&folder)?.flatten() {
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Some(now) = stamp(&path) else { continue };
            still_there.push(path.clone());
            let quiet = SystemTime::now().duration_since(now.1).unwrap_or_default() >= POLL;
            if quiet && seen.get(&path) == Some(&now) {
                ready.push(path);
            } else {
                seen.insert(path, now);
            }
        }
        if ready.is_empty() || backoff.get(name).is_some_and(|until| *until > std::time::Instant::now()) {
            continue;
        }
        let node = quicdrop_api::Node::open(dir)?;
        log(format!("outbox: sending {} item(s) to {name}", ready.len()));
        match node.send(name, &ready, None, 4, |_| {}).await {
            Ok(done) => {
                log(format!("outbox: sent {} file(s) to {name}", done.files));
                let sent = root.join(".sent").join(name);
                std::fs::create_dir_all(&sent)?;
                let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?.as_secs();
                for path in ready {
                    seen.remove(&path);
                    let to = sent.join(format!("{stamp}-{}", path.file_name().unwrap_or_default().to_string_lossy()));
                    if std::fs::rename(&path, &to).is_err() {
                        log(format!("outbox: could not move {} aside; it will be sent again", path.display()));
                    }
                }
            }
            Err(e) => {
                log(format!("outbox: could not send to {name} ({e:#}); trying again in a minute"));
                backoff.insert(name.to_string(), std::time::Instant::now() + Duration::from_secs(60));
            }
        }
    }
    seen.retain(|path, _| still_there.contains(path));
    prune(&root.join(".sent"));
    Ok(())
}

/// Forget sent items older than [`KEEP`].
fn prune(sent: &Path) {
    let Ok(devices) = std::fs::read_dir(sent) else { return };
    for device in devices.flatten() {
        for item in std::fs::read_dir(device.path()).into_iter().flatten().flatten() {
            let old = item.metadata().and_then(|m| m.modified()).is_ok_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() > KEEP);
            if old {
                let _ = if item.path().is_dir() { std::fs::remove_dir_all(item.path()) } else { std::fs::remove_file(item.path()) };
            }
        }
    }
}
