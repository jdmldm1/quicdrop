//! Offering the Android app to paired devices, so a phone (or the car box) can update itself from any
//! computer it is paired with. It rides on the same pinned, mutually authenticated connection as every
//! other transfer: only a paired device can ask, and the web upload token is not involved.
//!
//! The deploy workflow publishes `<config>/apk/quicdrop.apk` together with `quicdrop.apk.version`, a single
//! number that grows with every build. A device says which version it has; the other side answers with
//! what it offers and, if that is newer, streams the file right after.

use crate::{
    connect::connect_peer,
    wire::{finish, read_msg_max, write_msg},
    Identity, Peer, ALPN_APP,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};

/// Largest app accepted (256 MiB): an app, not a general download.
const MAX_APK: u64 = 256 << 20;
const MAX_MSG: usize = 1024;
const CHUNK: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct Want {
    /// The version the asking device already has.
    have: u64,
}

#[derive(Serialize, Deserialize)]
struct Offer {
    /// 0 when nothing is published here.
    version: u64,
    size: u64,
}

/// The published app in `dir`: its version, where it is, and its size.
pub fn published(dir: &Path) -> Option<(u64, PathBuf, u64)> {
    let apk = dir.join("apk").join("quicdrop.apk");
    let version = std::fs::read_to_string(apk.with_extension("apk.version")).ok()?.trim().parse().ok()?;
    let size = std::fs::metadata(&apk).ok()?.len();
    (version > 0 && size > 0 && size <= MAX_APK).then_some((version, apk, size))
}

/// Ask `peer` for an app newer than `have`. If it has one, it is saved to `out` and its version returned;
/// `None` means there is nothing newer there.
pub async fn fetch(id: &Identity, peer: &Peer, have: u64, out: &Path) -> Result<Option<u64>> {
    let conn = connect_peer(id, peer, None, &[ALPN_APP]).await?;
    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &Want { have }).await?;
    tx.finish()?;
    let offer: Offer = read_msg_max(&mut rx, MAX_MSG).await?;
    if offer.version <= have || offer.size == 0 {
        conn.close(0u32.into(), b"done");
        return Ok(None);
    }
    ensure!(offer.size <= MAX_APK, "the offered app is too large");
    let part = out.with_extension("part");
    let mut file = File::create(&part).await.with_context(|| format!("cannot write {}", part.display()))?;
    let mut left = offer.size;
    let mut buf = vec![0u8; CHUNK];
    while left > 0 {
        let want = buf.len().min(left as usize);
        let n = rx.read(&mut buf[..want]).await?.context("the connection ended before the whole app arrived")?;
        file.write_all(&buf[..n]).await?;
        left -= n as u64;
    }
    file.flush().await?;
    drop(file);
    tokio::fs::rename(&part, out).await?;
    conn.close(0u32.into(), b"done");
    Ok(Some(offer.version))
}

/// Answer one request on an already-authenticated connection; `dir` is this device's config folder.
/// Returns the version sent, or `None` if there was nothing newer to send.
pub(crate) async fn serve_conn(conn: quinn::Connection, dir: &Path) -> Result<Option<u64>> {
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let want: Want = read_msg_max(&mut rx, MAX_MSG).await?;
    let Some((version, apk, size)) = published(dir).filter(|(version, ..)| *version > want.have) else {
        write_msg(&mut tx, &Offer { version: 0, size: 0 }).await?;
        finish(&mut tx).await?;
        return Ok(None);
    };
    write_msg(&mut tx, &Offer { version, size }).await?;
    let mut file = File::open(&apk).await?;
    let mut buf = vec![0u8; CHUNK];
    let mut left = size;
    while left > 0 {
        let want = buf.len().min(left as usize);
        let n = file.read(&mut buf[..want]).await?;
        ensure!(n > 0, "the published app changed while it was being sent");
        tx.write_all(&buf[..n]).await?;
        left -= n as u64;
    }
    finish(&mut tx).await?;
    Ok(Some(version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{device, free_addr};

    #[tokio::test]
    async fn a_paired_device_gets_a_newer_app_and_nothing_when_it_is_current() {
        let (hub, phone, stranger) = (device(), device(), device());
        hub.trust("phone", &phone, None);
        let addr = free_addr();
        let server = hub.serve(addr, |_| {}).await;
        let hub_peer = hub.as_peer(addr);
        let dest = phone.path().join("update.apk");

        // Nothing published yet.
        assert_eq!(fetch(&phone.id, &hub_peer, 3, &dest).await.unwrap(), None);

        // An app big enough to need several reads.
        let bytes: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::create_dir_all(hub.path().join("apk")).unwrap();
        std::fs::write(hub.path().join("apk/quicdrop.apk"), &bytes).unwrap();
        std::fs::write(hub.path().join("apk/quicdrop.apk.version"), "12\n").unwrap();

        assert_eq!(fetch(&phone.id, &hub_peer, 12, &dest).await.unwrap(), None, "already current");
        assert_eq!(fetch(&phone.id, &hub_peer, 3, &dest).await.unwrap(), Some(12));
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);

        assert!(
            fetch(&stranger.id, &hub_peer, 0, &stranger.path().join("x.apk")).await.is_err(),
            "an unpaired device is refused"
        );
        server.abort();
    }
}
