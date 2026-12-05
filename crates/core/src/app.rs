//! Offering the Android app to paired devices, so a phone (or the car box) can update itself from any
//! computer it is paired with. It rides on the same pinned, mutually authenticated connection as every
//! other transfer: only a paired device can ask, and the web upload token is not involved.
//!
//! The deploy workflow publishes `<config>/apk/quicdrop.apk` together with `quicdrop.apk.version`, a single
//! number that grows with every build. A device says which version it has; the other side answers with
//! what it offers and, if that is newer, streams the file right after.

use crate::{
    transfer::{self, read_msg_max, write_msg},
    Identity, Peer, ALPN_APP,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Largest app accepted (256 MiB): an app, not a general download.
const MAX_APK: u64 = 256 << 20;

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
    let version = std::fs::read_to_string(dir.join("apk").join("quicdrop.apk.version")).ok()?.trim().parse::<u64>().ok()?;
    let size = std::fs::metadata(&apk).ok()?.len();
    (version > 0 && size > 0 && size <= MAX_APK).then_some((version, apk, size))
}

/// Ask `peer` for an app newer than `have`. If it has one, it is saved to `out` and its version returned;
/// `None` means there is nothing newer there.
pub async fn fetch(id: &Identity, peer: &Peer, have: u64, out: &Path) -> Result<Option<u64>> {
    let conn = transfer::connect_peer_alpn(id, peer, None, &[ALPN_APP]).await?;
    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &Want { have }).await?;
    tx.finish()?;
    let offer: Offer = read_msg_max(&mut rx, 1024).await?;
    if offer.version <= have || offer.size == 0 {
        conn.close(0u32.into(), b"done");
        return Ok(None);
    }
    ensure!(offer.size <= MAX_APK, "the offered app is too large");
    let part = out.with_extension("part");
    let mut file = tokio::fs::File::create(&part).await.with_context(|| format!("cannot write {}", part.display()))?;
    let mut left = offer.size;
    let mut buf = vec![0u8; 64 * 1024];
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
pub(crate) async fn serve_conn(conn: quinn::Connection, dir: &Path) -> Result<u64> {
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let want: Want = read_msg_max(&mut rx, 1024).await?;
    let offer = published(dir).filter(|(version, _, _)| *version > want.have);
    match offer {
        None => {
            write_msg(&mut tx, &Offer { version: 0, size: 0 }).await?;
            tx.finish()?;
            let _ = tx.stopped().await;
            Ok(0)
        }
        Some((version, apk, size)) => {
            write_msg(&mut tx, &Offer { version, size }).await?;
            let mut file = tokio::fs::File::open(&apk).await?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut sent = 0u64;
            while sent < size {
                let want = buf.len().min((size - sent) as usize);
                let n = file.read(&mut buf[..want]).await?;
                ensure!(n > 0, "the published app changed while it was being sent");
                tx.write_all(&buf[..n]).await?;
                sent += n as u64;
            }
            tx.finish()?;
            let _ = tx.stopped().await;
            Ok(version)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Peers;

    #[tokio::test]
    async fn a_paired_device_gets_a_newer_app_and_nothing_when_it_is_current() {
        let mk = || {
            let dir = tempfile::tempdir().unwrap();
            let id = Identity::load_or_create(dir.path()).unwrap();
            (dir, id)
        };
        let ((hub_dir, hub), (a_dir, a), (s_dir, stranger)) = (mk(), mk(), mk());
        let mut peers = Peers::load(hub_dir.path(), &hub.fingerprint).unwrap();
        peers.add("phone", &a.fingerprint, None).unwrap();
        peers.save().unwrap();
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let (hub_id, dir) = (hub.clone(), hub_dir.path().to_path_buf());
        let out = std::env::temp_dir().join("qd-app-test");
        let server = tokio::spawn(async move { transfer::serve_mesh(&hub_id, &dir, format!("127.0.0.1:{port}").parse().unwrap(), out, |_| {}).await });
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let hub_peer = Peer { fingerprint: hub.fingerprint.clone(), addr: Some(format!("127.0.0.1:{port}")), alt: vec![] };
        let dest = a_dir.path().join("update.apk");

        // Nothing published yet.
        assert_eq!(fetch(&a, &hub_peer, 3, &dest).await.unwrap(), None);

        // An app big enough to need several reads.
        let bytes: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::create_dir_all(hub_dir.path().join("apk")).unwrap();
        std::fs::write(hub_dir.path().join("apk/quicdrop.apk"), &bytes).unwrap();
        std::fs::write(hub_dir.path().join("apk/quicdrop.apk.version"), "12\n").unwrap();

        assert_eq!(fetch(&a, &hub_peer, 12, &dest).await.unwrap(), None, "already current");
        assert_eq!(fetch(&a, &hub_peer, 3, &dest).await.unwrap(), Some(12));
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);

        assert!(fetch(&stranger, &hub_peer, 0, &s_dir.path().join("x.apk")).await.is_err(), "an unpaired device is refused");
        server.abort();
    }
}
