//! Wire protocol: one QUIC connection per peer, one bidirectional stream per file.
//!
//! ```text
//! sender   -> Header  (u32 BE length + JSON)
//! receiver -> Reply   (u32 BE length + JSON)  accept, and how many bytes it already has
//! sender   -> file bytes [offset..size], then a 32-byte BLAKE3 of the whole file
//! receiver -> 1 byte  (1 = checksum verified and file stored)
//! ```
//! Transfers resume: the receiver keeps `.<name>.<id>.part`, where the id is the size plus
//! a hash of the first MiB, so a retry of the same file continues from the saved offset.

use crate::{identity::fingerprint_of, peers::Peers, tls, tls::Trust, Identity};
use anyhow::{bail, ensure, Context, Result};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rustls::pki_types::CertificateDer;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{net::SocketAddr, path::{Path, PathBuf}, sync::{Arc, RwLock}, time::Duration};
use tokio::{fs::File, io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt}};

const CHUNK: usize = 1 << 20;
const MAX_MSG: usize = 64 * 1024;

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

async fn write_msg(tx: &mut SendStream, msg: &impl Serialize) -> Result<()> {
    let json = serde_json::to_vec(msg)?;
    tx.write_all(&[&(json.len() as u32).to_be_bytes()[..], &json].concat()).await?;
    Ok(())
}

async fn read_msg<T: DeserializeOwned>(rx: &mut RecvStream) -> Result<T> {
    let mut len = [0u8; 4];
    rx.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    ensure!(len <= MAX_MSG, "oversized message");
    let mut json = vec![0u8; len];
    rx.read_exact(&mut json).await?;
    Ok(serde_json::from_slice(&json)?)
}

/// Reduce an untrusted name to a plain file name: no directories, no `..`.
pub fn sanitize(name: &str) -> Result<&str> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim();
    ensure!(!matches!(base, "" | "." | "..") && !base.contains('\0'), "invalid file name");
    Ok(base)
}

/// `dir/name`, or `dir/stem (1).ext`, `dir/stem (2).ext`... if it already exists.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    let numbered = (1..).map(|n| format!("{stem} ({n}){ext}"));
    std::iter::once(name.to_string()).chain(numbered).map(|n| dir.join(n)).find(|p| !p.exists()).expect("endless iterator")
}

/// Read the next `n` bytes of `file` into `hasher` without keeping them.
async fn hash_bytes(file: &mut File, hasher: &mut blake3::Hasher, mut n: u64, buf: &mut [u8]) -> Result<()> {
    while n > 0 {
        let want = buf.len().min(n as usize);
        let got = file.read(&mut buf[..want]).await?;
        ensure!(got > 0, "file shorter than expected");
        hasher.update(&buf[..got]);
        n -= got as u64;
    }
    Ok(())
}

// ---------------------------------------------------------------- sending

/// Connect to a paired peer; fails unless it presents `peer_fingerprint`.
/// `host` or `host:port` -> socket address (default port if none given).
pub async fn resolve(addr: &str) -> Result<SocketAddr> {
    let has_port = addr.rsplit_once(':').is_some_and(|(_, port)| port.parse::<u16>().is_ok());
    let target = if has_port { addr.to_string() } else { format!("{addr}:{}", crate::DEFAULT_PORT) };
    let found = tokio::net::lookup_host(&target).await?.next();
    found.with_context(|| format!("cannot resolve {target}"))
}

pub async fn connect(id: &Identity, peer_fingerprint: &str, addr: SocketAddr) -> Result<Connection> {
    let bind = if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let mut endpoint = Endpoint::client(bind.parse()?)?;
    endpoint.set_default_client_config(tls::client_config(id, peer_fingerprint)?);
    endpoint.connect(addr, "quickdrop")?.await.context("connecting (is the peer running `qd recv`, and paired with this device?)")
}

/// Send one file over `conn`, calling `progress(done, total)` as bytes move.
pub async fn send_file(conn: &Connection, path: &Path, progress: impl Fn(u64, u64)) -> Result<()> {
    let name = path.file_name().and_then(|n| n.to_str()).context("file has no usable name")?.to_string();
    let mut file = File::open(path).await.with_context(|| format!("opening {}", path.display()))?;
    let size = file.metadata().await?.len();
    let mut buf = vec![0u8; CHUNK];

    let mut prefix = blake3::Hasher::new();
    hash_bytes(&mut file, &mut prefix, size.min(CHUNK as u64), &mut buf).await?;
    file.rewind().await?;

    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &Header { name, size, prefix_hash: prefix.finalize().to_hex().to_string() }).await?;
    let reply: Reply = read_msg(&mut rx).await?;
    ensure!(reply.accept, "peer rejected the file: {}", reply.reason.unwrap_or_default());
    ensure!(reply.offset <= size, "peer reported an offset past the end of the file");

    // The final checksum covers the bytes we skip on resume, so hash them locally.
    let mut hasher = blake3::Hasher::new();
    hash_bytes(&mut file, &mut hasher, reply.offset, &mut buf).await?;
    let mut done = reply.offset;
    progress(done, size);
    while done < size {
        let got = file.read(&mut buf).await?;
        ensure!(got > 0, "file shrank while sending");
        hasher.update(&buf[..got]);
        tx.write_all(&buf[..got]).await?;
        done += got as u64;
        progress(done, size);
    }
    tx.write_all(hasher.finalize().as_bytes()).await?;
    tx.finish()?;

    let mut verified = [0u8; 1];
    rx.read_exact(&mut verified).await.context("waiting for receiver confirmation")?;
    ensure!(verified[0] == 1, "receiver reported a checksum failure");
    Ok(())
}

// -------------------------------------------------------------- receiving

/// Receive files from paired peers into `out_dir`, until the endpoint closes.
///
/// `load` is called at startup and every 2 seconds after; when the peer list changes (say a
/// new line in a shared devices file) it applies to new connections with no restart.
pub async fn serve(
    id: &Identity,
    load: impl Fn() -> Result<Peers> + Send + 'static,
    bind: SocketAddr,
    out_dir: PathBuf,
    log: impl Fn(String) + Send + Sync + 'static,
) -> Result<()> {
    let trust: Trust = Arc::new(RwLock::new(load()?.trust_map()));
    let endpoint = Endpoint::server(tls::server_config(id, trust.clone())?, bind)?;
    tokio::fs::create_dir_all(&out_dir).await?;
    let log = Arc::new(log);
    log(format!("listening on {} -> {} ({} paired devices)", endpoint.local_addr()?, out_dir.display(), trust.read().unwrap().len()));

    let reload = tokio::spawn(reload_peers(load, trust.clone(), log.clone()));
    while let Some(incoming) = endpoint.accept().await {
        tokio::spawn(handle_connection(incoming, trust.clone(), out_dir.clone(), log.clone()));
    }
    reload.abort();
    Ok(())
}

/// Poll `load` and swap in the new trust map when it changes.
async fn reload_peers(load: impl Fn() -> Result<Peers>, trust: Trust, log: Arc<impl Fn(String)>) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tick.tick().await;
        // Keep the old list if the file is mid-write or briefly unreadable.
        let Ok(peers) = load() else { continue };
        let latest = peers.trust_map();
        if *trust.read().unwrap() != latest {
            log(format!("device list reloaded ({} paired devices)", latest.len()));
            *trust.write().unwrap() = latest;
        }
    }
}

async fn handle_connection(incoming: quinn::Incoming, trust: Trust, out_dir: PathBuf, log: Arc<impl Fn(String) + Send + Sync + 'static>) {
    let conn = match incoming.await {
        Ok(conn) => conn,
        Err(e) => return log(format!("rejected connection: {e}")),
    };
    let who = conn
        .peer_identity()
        .and_then(|i| i.downcast::<Vec<CertificateDer<'static>>>().ok())
        .and_then(|certs| trust.read().unwrap().get(&fingerprint_of(certs.first()?)).cloned())
        .unwrap_or_else(|| "unknown".into());
    log(format!("{who} connected"));
    while let Ok((tx, rx)) = conn.accept_bi().await {
        let (out_dir, log, who) = (out_dir.clone(), log.clone(), who.clone());
        tokio::spawn(async move {
            match receive_file(&out_dir, tx, rx).await {
                Ok(path) => log(format!("received {} from {who}", path.display())),
                Err(e) => log(format!("transfer from {who} failed: {e:#}")),
            }
        });
    }
}

async fn receive_file(out_dir: &Path, mut tx: SendStream, mut rx: RecvStream) -> Result<PathBuf> {
    let header: Header = read_msg(&mut rx).await?;
    let name = match sanitize(&header.name) {
        Ok(name) => name,
        Err(e) => {
            write_msg(&mut tx, &Reply { accept: false, offset: 0, reason: Some(e.to_string()) }).await?;
            return Err(e);
        }
    };
    ensure!(header.prefix_hash.len() >= 16 && header.prefix_hash.is_ascii(), "bad header");
    let part = out_dir.join(format!(".{name}.{}-{}.part", &header.prefix_hash[..16], header.size));

    // Resume from whatever a previous attempt of this exact file left behind.
    let have = tokio::fs::metadata(&part).await.map_or(0, |m| m.len());
    let offset = if have <= header.size { have } else { 0 };
    let mut file = tokio::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&part).await?;
    file.set_len(offset).await?;
    let mut buf = vec![0u8; CHUNK];
    let mut hasher = blake3::Hasher::new();
    hash_bytes(&mut file, &mut hasher, offset, &mut buf).await?;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    write_msg(&mut tx, &Reply { accept: true, offset, reason: None }).await?;

    let mut done = offset;
    while done < header.size {
        let want = buf.len().min((header.size - done) as usize);
        let got = rx.read(&mut buf[..want]).await?.context("sender closed the stream early")?;
        hasher.update(&buf[..got]);
        file.write_all(&buf[..got]).await?;
        done += got as u64;
    }
    file.flush().await?;
    drop(file);

    let mut expected = [0u8; 32];
    rx.read_exact(&mut expected).await.context("missing checksum")?;
    if hasher.finalize().as_bytes() != &expected {
        let _ = tokio::fs::remove_file(&part).await; // corrupt: never resume from it
        tx.write_all(&[0]).await?;
        bail!("checksum mismatch for {name}");
    }
    let dest = unique_path(out_dir, name);
    tokio::fs::rename(&part, &dest).await?;
    tx.write_all(&[1]).await?;
    tx.finish()?;
    let _ = tx.stopped().await; // let the sender read the confirmation before the stream drops
    Ok(dest)
}
