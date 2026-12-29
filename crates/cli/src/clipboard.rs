//! Clipboard text between devices: `qd clip <device>` pushes this device's clipboard (or the text
//! given) to one device, and `qd clipd` keeps the clipboard in this desktop session in step.
//!
//! The receiver (`qd recv`) may run where no clipboard is reachable (a Windows scheduled task has no
//! desktop, a Linux service has no display), so it only writes what arrives to `clip-inbox.json` in
//! the config folder, and `qd clipd`, which runs in your own session, puts it on the clipboard.
//! Pushing your clipboard to other devices automatically is opt-in per device (`--to`), because a
//! clipboard often holds passwords.

use anyhow::{bail, Context, Result};
use quicdrop_core::{clip, Identity, Peers};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize, Default)]
struct Inbox {
    /// Changes with every arrival.
    id: u128,
    from: String,
    text: String,
}

fn inbox_path(dir: &Path) -> PathBuf {
    dir.join("clip-inbox.json")
}

/// Called by the receiver for each text that arrives.
pub fn deliver(dir: &Path, from: &str, text: &str) -> Result<()> {
    let id = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let tmp = dir.join("clip-inbox.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&Inbox { id, from: from.into(), text: text.into() })?)?;
    std::fs::rename(tmp, inbox_path(dir))?;
    Ok(())
}

fn read_inbox(dir: &Path) -> Option<Inbox> {
    serde_json::from_slice(&std::fs::read(inbox_path(dir)).ok()?).ok()
}

fn open() -> Result<arboard::Clipboard> {
    arboard::Clipboard::new().context("no clipboard here (is there a desktop session?)")
}

pub fn get() -> Result<String> {
    open()?.get_text().context("the clipboard holds no text")
}

fn set(text: &str) -> Result<()> {
    open()?.set_text(text).context("could not write the clipboard")
}

/// `qd clip <device> [text...]`
pub async fn push(dir: &Path, id: &Identity, device: &str, text: Vec<String>) -> Result<()> {
    let text = if text.is_empty() { get()? } else { text.join(" ") };
    if text.is_empty() {
        bail!("nothing to send: the clipboard is empty");
    }
    let peers = Peers::load(dir, &id.fingerprint)?;
    clip::push(id, peers.require(device)?, &text).await?;
    println!("sent {} character(s) to {device}", text.chars().count());
    Ok(())
}

/// `qd clipd`: run in your desktop session.
pub async fn daemon(dir: &Path, id: &Identity, to: Vec<String>) -> Result<()> {
    let peers = Peers::load(dir, &id.fingerprint)?;
    for name in &to {
        peers.require(name)?;
    }
    if to.is_empty() {
        println!("clipboard: receiving only. Use `qd clip <device>` to send, or `qd clipd --to <device>` to send every copy.");
    } else {
        println!("clipboard: every text you copy is sent to {}. Do not run this where you copy passwords you do not want shared.", to.join(", "));
    }
    // What the clipboard holds that we already know about, so neither side echoes the other forever.
    let mut known = get().unwrap_or_default();
    let mut last_inbox = read_inbox(dir).map_or(0, |i| i.id);
    let mut tick = tokio::time::interval(Duration::from_millis(600));
    loop {
        tick.tick().await;
        if let Some(inbox) = read_inbox(dir).filter(|i| i.id != last_inbox) {
            last_inbox = inbox.id;
            if inbox.text != known && set(&inbox.text).is_ok() {
                println!("clipboard from {} ({} characters)", inbox.from, inbox.text.chars().count());
                known = inbox.text;
            }
        }
        if to.is_empty() {
            continue;
        }
        let Ok(now) = get() else { continue };
        if now != known && !now.is_empty() && now.len() <= clip::MAX_TEXT {
            for name in &to {
                tokio::spawn(push_copy(dir.to_path_buf(), id.clone(), name.clone(), now.clone()));
            }
            known = now;
        }
    }
}

/// Send one copied text to one device, in the background. A device removed since `qd clipd` started is skipped.
async fn push_copy(dir: PathBuf, id: Identity, name: String, text: String) {
    let Ok(peers) = Peers::load(&dir, &id.fingerprint) else { return };
    let Some(peer) = peers.get(&name) else { return };
    if let Err(e) = clip::push(&id, peer, &text).await {
        eprintln!("clipboard to {name} failed: {e:#}");
    }
}
