//! Wire protocol. One QUIC connection per peer, one bidirectional stream per file.
//!
//! ```text
//! sender -> Header   (u32 BE length + JSON)
//! sender <- Reply    (u32 BE length + JSON)   accept + resume offset
//! sender -> raw bytes [offset..size], then 32-byte BLAKE3 of the whole file
//! sender <- 1 byte   (1 = verified and stored)
//! ```
//! A transfer is resumable: the receiver keeps `<name>.<id>.part`, where the id
//! is derived from size and a hash of the first MiB, and reports how much it has.

use crate::{identity::fingerprint_of, peers::Peers, tls, Identity};
use std::sync::RwLock;
use anyhow::{bail, ensure, Context, Result};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{net::SocketAddr, path::{Path, PathBuf}, sync::Arc};
use tokio::{fs::File, io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt}};

const MAX_MSG: usize = 64 * 1024;
const CHUNK: usize = 1 << 20;
const PREFIX: u64 = 1 << 20;

#[derive(Serialize, Deserialize)]
struct Header {
    name: String,
    size: u64,
    prefix_hash: String,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    accept: bool,
    offset: u64,
    reason: Option<String>,
}

async fn write_msg(w: &mut SendStream, v: &impl Serialize) -> Result<()> {
    let b = serde_json::to_vec(v)?;
    w.write_all(&(b.len() as u32).to_be_bytes()).await?;
    w.write_all(&b).await?;
    Ok(())
}

async fn read_msg<T: DeserializeOwned>(r: &mut RecvStream) -> Result<T> {
    let mut l = [0u8; 4];
    r.read_exact(&mut l).await?;
    let n = u32::from_be_bytes(l) as usize;
    ensure!(n <= MAX_MSG, "oversized message");
    let mut b = vec![0u8; n];
    r.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&b)?)
}

/// Reduce an untrusted name to a plain file name (no directories, no tricks).
fn sanitize(name: &str) -> Result<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    ensure!(!base.is_empty() && base != "." && base != ".." && !base.contains('\0'), "invalid file name");
    Ok(base.to_string())
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = p.extension().and_then(|s| s.to_str());
    (1..)
        .map(|n| match ext {
            Some(e) => dir.join(format!("{stem} ({n}).{e}")),
            None => dir.join(format!("{stem} ({n})")),
        })
        .find(|c| !c.exists())
        .expect("infinite iterator")
}

/// Feed the first `n` bytes of `f` into `h`.
async fn hash_prefix(f: &mut File, h: &mut blake3::Hasher, mut n: u64, buf: &mut [u8]) -> Result<()> {
    while n > 0 {
        let want = buf.len().min(n as usize);
        let got = f.read(&mut buf[..want]).await?;
        ensure!(got > 0, "file shorter than expected");
        h.update(&buf[..got]);
        n -= got as u64;
    }
    Ok(())
}

// ---------------------------------------------------------------- sending

/// Open a connection to a paired peer.
pub async fn connect(id: &Identity, peer_fingerprint: &str, addr: SocketAddr) -> Result<Connection> {
    let bind: SocketAddr = if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" }.parse()?;
    let mut ep = Endpoint::client(bind)?;
    ep.set_default_client_config(tls::client_config(id, peer_fingerprint)?);
    Ok(ep.connect(addr, "quickdrop")?.await.context("connecting (is the peer running `recv` and paired with this device?)")?)
}

/// Send one file over an existing connection. `progress(done, total)` is called as bytes move.
pub async fn send_file(conn: &Connection, path: &Path, progress: impl Fn(u64, u64)) -> Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).context("file has no usable name")?.to_string();
    let mut f = File::open(path).await.with_context(|| format!("opening {}", path.display()))?;
    let size = f.metadata().await?.len();
    let mut buf = vec![0u8; CHUNK];

    let mut ph = blake3::Hasher::new();
    hash_prefix(&mut f, &mut ph, size.min(PREFIX), &mut buf).await?;
    f.rewind().await?;

    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &Header { name, size, prefix_hash: ph.finalize().to_hex().to_string() }).await?;
    let reply: Reply = read_msg(&mut rx).await?;
    if !reply.accept {
        bail!("peer rejected the file: {}", reply.reason.unwrap_or_default());
    }
    ensure!(reply.offset <= size, "peer reported an offset past the end of the file");

    // The whole-file hash covers bytes we skip on resume, so read them locally.
    let mut hasher = blake3::Hasher::new();
    hash_prefix(&mut f, &mut hasher, reply.offset, &mut buf).await?;
    let mut done = reply.offset;
    progress(done, size);
    while done < size {
        let got = f.read(&mut buf).await?;
        ensure!(got > 0, "file shrank while sending");
        hasher.update(&buf[..got]);
        tx.write_all(&buf[..got]).await?;
        done += got as u64;
        progress(done, size);
    }
    tx.write_all(hasher.finalize().as_bytes()).await?;
    tx.finish()?;
    let mut ok = [0u8; 1];
    rx.read_exact(&mut ok).await.context("waiting for receiver confirmation")?;
    ensure!(ok[0] == 1, "receiver reported a verification failure");
    Ok(())
}

// -------------------------------------------------------------- receiving

/// Listen for paired peers and store what they send in `out_dir`. Runs until the endpoint closes.
///
/// `load` is called at startup and then every couple of seconds; when the set of
/// peers changes (for example a new line in a shared devices file) the change
/// takes effect for new connections immediately, with no restart.
pub async fn serve(
    id: &Identity,
    load: impl Fn() -> Result<Peers> + Send + 'static,
    bind: SocketAddr,
    out_dir: PathBuf,
    log: impl Fn(String) + Send + Sync + 'static,
) -> Result<()> {
    let initial = load()?;
    let trust: tls::TrustSet = Arc::new(RwLock::new(initial.fingerprints()));
    let names = Arc::new(RwLock::new(initial.name_map()));
    let ep = Endpoint::server(tls::server_config(id, trust.clone())?, bind)?;
    tokio::fs::create_dir_all(&out_dir).await?;
    let log = Arc::new(log);
    log(format!("listening on {} -> {} ({} paired devices)", ep.local_addr()?, out_dir.display(), initial.fingerprints().len()));

    let reload = {
        let (trust, names, log) = (trust.clone(), names.clone(), log.clone());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(2));
            loop {
                tick.tick().await;
                // Keep the old list if the file is mid-write or briefly unreadable.
                let Ok(p) = load() else { continue };
                let fps = p.fingerprints();
                if trust.read().is_ok_and(|t| *t != fps) {
                    let n = fps.len();
                    if let (Ok(mut t), Ok(mut nm)) = (trust.write(), names.write()) {
                        *t = fps;
                        *nm = p.name_map();
                    }
                    log(format!("device list reloaded ({n} paired devices)"));
                }
            }
        })
    };

    while let Some(incoming) = ep.accept().await {
        let (out, names, log) = (out_dir.clone(), names.clone(), log.clone());
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => return log(format!("rejected connection: {e}")),
            };
            let who = conn
                .peer_identity()
                .and_then(|i| i.downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>().ok())
                .and_then(|c| c.first().map(fingerprint_of))
                .and_then(|fp| names.read().ok()?.iter().find(|(f, _)| *f == fp).map(|(_, n)| n.clone()))
                .unwrap_or_else(|| "unknown".into());
            log(format!("{who} connected"));
            while let Ok((tx, rx)) = conn.accept_bi().await {
                let (out, log, who) = (out.clone(), log.clone(), who.clone());
                tokio::spawn(async move {
                    match receive_file(&out, tx, rx).await {
                        Ok(p) => log(format!("received {} from {who}", p.display())),
                        Err(e) => log(format!("transfer from {who} failed: {e:#}")),
                    }
                });
            }
        });
    }
    reload.abort();
    Ok(())
}

async fn receive_file(out_dir: &Path, mut tx: SendStream, mut rx: RecvStream) -> Result<PathBuf> {
    let h: Header = read_msg(&mut rx).await?;
    let name = match sanitize(&h.name) {
        Ok(n) => n,
        Err(e) => {
            write_msg(&mut tx, &Reply { accept: false, offset: 0, reason: Some(e.to_string()) }).await?;
            return Err(e);
        }
    };
    ensure!(h.prefix_hash.len() == 64 && h.prefix_hash.bytes().all(|b| b.is_ascii_hexdigit()), "bad header");
    let part = out_dir.join(format!(".{name}.{}-{}.part", &h.prefix_hash[..16], h.size));

    let have = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    let offset = if have <= h.size { have } else { 0 };
    let mut file = tokio::fs::OpenOptions::new().read(true).write(true).create(true).open(&part).await?;
    file.set_len(offset).await?;

    let mut buf = vec![0u8; CHUNK];
    let mut hasher = blake3::Hasher::new();
    hash_prefix(&mut file, &mut hasher, offset, &mut buf).await?;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    write_msg(&mut tx, &Reply { accept: true, offset, reason: None }).await?;

    let mut done = offset;
    while done < h.size {
        let want = buf.len().min((h.size - done) as usize);
        let got = rx.read(&mut buf[..want]).await?.context("sender closed the stream early")?;
        hasher.update(&buf[..got]);
        file.write_all(&buf[..got]).await?;
        done += got as u64;
    }
    file.flush().await?;
    let mut want_hash = [0u8; 32];
    rx.read_exact(&mut want_hash).await.context("missing checksum")?;
    if hasher.finalize().as_bytes() != &want_hash {
        let _ = tokio::fs::remove_file(&part).await; // corrupt: don't resume from it
        tx.write_all(&[0]).await?;
        bail!("checksum mismatch for {name}");
    }
    let dest = unique_path(out_dir, &name);
    drop(file);
    tokio::fs::rename(&part, &dest).await?;
    tx.write_all(&[1]).await?;
    tx.finish()?;
    // Give the sender time to read the confirmation before the stream is dropped.
    let _ = tx.stopped().await;
    Ok(dest)
}
