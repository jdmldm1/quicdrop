//! Wire protocol: one QUIC connection per peer, one bidirectional stream per file.
//!
//! ```text
//! sender   -> Header  (u32 BE length + JSON)
//! receiver -> Reply   (u32 BE length + JSON)  accept, and how many bytes it already has
//! sender   -> file bytes [offset..size], then a 32-byte BLAKE3 of the whole file
//! receiver -> 1 byte  (1 = checksum verified and file stored)
//! ```
//! Transfers resume: the receiver keeps the partial file under `.parts/`, named after the file's
//! path, size and a hash of its first MiB, so a retry of the same file continues from the saved offset.
//!
//! Protocol v2 (`quicdrop/2`) lets the header name be a relative path (`folder/sub/file`), which is
//! how directories are sent; v1 peers only ever see flat names. Files are sent on separate streams,
//! several at once ([`send_all`]).

use crate::{net, peers::Peers, tls, tls::Trust, Identity};
use anyhow::{bail, ensure, Context, Result};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{net::SocketAddr, path::{Path, PathBuf}, sync::{Arc, RwLock}, time::Duration};
use tokio::{fs::File, io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt}, sync::Semaphore, task::JoinSet};

const CHUNK: usize = 1 << 20;
const MAX_MSG: usize = 64 * 1024;
const MAX_DEPTH: usize = 64;

pub type Log = Arc<dyn Fn(String) + Send + Sync>;

#[derive(Serialize, Deserialize)]
struct Header {
    /// A file name (v1) or a `/`-separated relative path (v2).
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

pub(crate) async fn write_msg(tx: &mut SendStream, msg: &impl Serialize) -> Result<()> {
    let json = serde_json::to_vec(msg)?;
    tx.write_all(&[&(json.len() as u32).to_be_bytes()[..], &json].concat()).await?;
    Ok(())
}

pub(crate) async fn read_msg<T: DeserializeOwned>(rx: &mut RecvStream) -> Result<T> {
    read_msg_max(rx, MAX_MSG).await
}

pub(crate) async fn read_msg_max<T: DeserializeOwned>(rx: &mut RecvStream, max: usize) -> Result<T> {
    let mut len = [0u8; 4];
    rx.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    ensure!(len <= max, "oversized message");
    let mut json = vec![0u8; len];
    rx.read_exact(&mut json).await?;
    Ok(serde_json::from_slice(&json)?)
}

// ------------------------------------------------------------ untrusted names

/// One path component made safe to create on any OS: no separators, no characters Windows
/// forbids (`:` would also let `C:x` escape the folder or name an alternate data stream),
/// no trailing dots or spaces, no reserved device names (`CON`, `NUL`, ...).
fn clean_component(raw: &str) -> Result<String> {
    let mapped: String = raw.chars().map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') { '_' } else { c }).collect();
    let name = mapped.trim().trim_end_matches(['.', ' ']);
    ensure!(!name.is_empty() && !matches!(raw.trim(), "." | ".."), "invalid file name");
    ensure!(name.len() <= 255, "file name too long");
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
    Ok(if reserved { format!("_{name}") } else { name.to_string() })
}

/// Reduce an untrusted name to a plain file name: directories are dropped, odd characters replaced.
pub fn sanitize(name: &str) -> Result<String> {
    clean_component(name.rsplit(['/', '\\']).next().unwrap_or(""))
}

/// Split an untrusted relative path (`a/b/c.txt`) into safe components. Any `..` or empty
/// component, or an absolute path, is an error rather than silently repaired.
pub fn sanitize_path(rel: &str) -> Result<Vec<String>> {
    ensure!(!rel.starts_with('/') && !rel.starts_with('\\'), "absolute path");
    let parts: Vec<_> = rel.split('/').collect();
    ensure!(parts.len() <= MAX_DEPTH, "path too deep");
    parts.into_iter().map(clean_component).collect()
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

/// `host` or `host:port` -> socket address (default port if none given).
pub async fn resolve(addr: &str) -> Result<SocketAddr> {
    net::resolve(addr, crate::DEFAULT_PORT).await
}

/// Connect to a paired peer; fails unless it presents `peer_fingerprint`.
pub async fn connect(id: &Identity, peer_fingerprint: &str, addr: SocketAddr) -> Result<Connection> {
    connect_alpn(id, peer_fingerprint, addr, crate::ALPNS).await
}

/// Connect to a paired device, trying each of its addresses (or just `addr`, if given).
pub async fn connect_peer(id: &Identity, peer: &crate::Peer, addr: Option<&str>) -> Result<Connection> {
    connect_peer_alpn(id, peer, addr, crate::ALPNS).await
}

/// How long to wait for one address before also trying the next one.
const STAGGER: Duration = Duration::from_millis(400);

/// [`connect_peer`], offering only the given protocols.
///
/// A device that moves between networks (home wifi, a phone's hotspot, a tailnet) leaves old addresses
/// behind, and each of those takes a whole timeout to give up on. So the addresses are not tried one after
/// the other: the best one starts at once, the next a moment later, and so on, and whichever connects first
/// wins (the others are dropped). A good address is never slowed down; a dead one costs nothing.
pub async fn connect_peer_alpn(id: &Identity, peer: &crate::Peer, addr: Option<&str>, alpns: &[&[u8]]) -> Result<Connection> {
    let addrs: Vec<String> = match addr {
        Some(a) => vec![a.to_string()],
        None => peer.addresses_live(),
    };
    ensure!(!addrs.is_empty(), "no address known for this device; pass one explicitly");
    race_connect(addrs, STAGGER, |a| {
        let (id, fingerprint) = (id.clone(), peer.fingerprint.clone());
        let alpns: Vec<Vec<u8>> = alpns.iter().map(|p| p.to_vec()).collect();
        async move {
            let alpns: Vec<&[u8]> = alpns.iter().map(Vec::as_slice).collect();
            connect_alpn(&id, &fingerprint, net::resolve(&a, crate::DEFAULT_PORT).await?, &alpns).await
        }
    })
    .await
}

/// Start `attempt` for each address, `stagger` apart, and return the first success; if all fail (each is
/// given 8 seconds), the last error.
async fn race_connect<T, F, Fut>(addrs: Vec<String>, stagger: Duration, attempt: F) -> Result<T>
where
    T: Send + 'static,
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = Result<T>> + Send + 'static,
{
    let mut tasks = tokio::task::JoinSet::new();
    for (i, a) in addrs.into_iter().enumerate() {
        let run = attempt(a.clone());
        tasks.spawn(async move {
            tokio::time::sleep(stagger * i as u32).await;
            match tokio::time::timeout(Duration::from_secs(8), run).await {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(e.context(a)),
                Err(_) => Err(anyhow::anyhow!("{a}: timed out")),
            }
        });
    }
    let mut last = anyhow::anyhow!("no address");
    while let Some(done) = tasks.join_next().await {
        match done {
            Ok(Ok(v)) => return Ok(v), // dropping `tasks` stops the attempts still running
            Ok(Err(e)) => last = e,
            Err(e) => last = anyhow::anyhow!("connect attempt failed: {e}"),
        }
    }
    Err(last)
}

/// As [`connect`], offering only the given protocols.
pub async fn connect_alpn(id: &Identity, peer_fingerprint: &str, addr: SocketAddr, alpns: &[&[u8]]) -> Result<Connection> {
    let bind = if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let mut endpoint = Endpoint::client(bind.parse()?)?;
    endpoint.set_default_client_config(tls::client_config_alpn(id, peer_fingerprint, alpns)?);
    endpoint.connect(addr, "quickdrop")?.await.context("connecting (is the peer running `qd recv`, and paired with this device?)")
}

/// A file to send and the name it will have on the receiving side (a relative path for folders).
#[derive(Clone, Debug)]
pub struct Item {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
}

/// Turn the paths given on the command line into files to send. A directory is walked
/// recursively and keeps its own name as the top folder (`photos/2024/a.jpg`). Symlinks and
/// special files are skipped.
pub fn collect(paths: &[PathBuf]) -> Result<Vec<Item>> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<Item>) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?.collect::<std::io::Result<_>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = format!("{prefix}/{}", entry.file_name().to_str().context("file name is not valid UTF-8")?);
            let kind = entry.file_type()?;
            if kind.is_dir() {
                walk(&entry.path(), &name, out)?;
            } else if kind.is_file() {
                out.push(Item { path: entry.path(), name, size: entry.metadata()?.len() });
            }
        }
        Ok(())
    }

    let mut items = Vec::new();
    for path in paths {
        let meta = std::fs::metadata(path).with_context(|| format!("{}: cannot read", path.display()))?;
        let base = std::fs::canonicalize(path)?;
        let name = base.file_name().and_then(|n| n.to_str()).with_context(|| format!("{}: no usable name", path.display()))?.to_string();
        if meta.is_dir() {
            walk(&base, &name, &mut items)?;
        } else {
            items.push(Item { path: path.clone(), name, size: meta.len() });
        }
    }
    Ok(items)
}

/// Send one file over `conn` under `wire_name`, calling `progress(done, total)` as bytes move.
pub async fn send_file(conn: &Connection, path: &Path, wire_name: &str, progress: impl Fn(u64, u64)) -> Result<()> {
    let mut file = File::open(path).await.with_context(|| format!("opening {}", path.display()))?;
    let size = file.metadata().await?.len();
    let mut buf = vec![0u8; CHUNK];

    let mut prefix = blake3::Hasher::new();
    hash_bytes(&mut file, &mut prefix, size.min(CHUNK as u64), &mut buf).await?;
    file.rewind().await?;

    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &Header { name: wire_name.to_string(), size, prefix_hash: prefix.finalize().to_hex().to_string() }).await?;
    let reply: Reply = read_msg(&mut rx).await?;
    ensure!(reply.accept, "peer rejected {wire_name}: {}", reply.reason.unwrap_or_default());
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

/// Send every item, up to `parallel` files at a time over separate streams of `conn`.
/// `progress(index, done, total)` is called from several tasks at once. The first error
/// stops the rest.
pub async fn send_all(conn: &Connection, items: &[Item], parallel: usize, progress: impl Fn(usize, u64, u64) + Send + Sync + 'static) -> Result<()> {
    if tls::protocol_version(conn) < 2 {
        if let Some(item) = items.iter().find(|i| i.name.contains('/')) {
            bail!("{}: this peer runs an older QuicDrop that cannot receive folders; update it first", item.name);
        }
    }
    let (limit, progress) = (Arc::new(Semaphore::new(parallel.max(1))), Arc::new(progress));
    let mut tasks = JoinSet::new();
    for (index, item) in items.iter().cloned().enumerate() {
        let (conn, limit, progress) = (conn.clone(), limit.clone(), progress.clone());
        tasks.spawn(async move {
            let _slot = limit.acquire().await?;
            send_file(&conn, &item.path, &item.name, |done, total| progress(index, done, total)).await.with_context(|| item.name.clone())
        });
    }
    while let Some(done) = tasks.join_next().await {
        if let Err(e) = done.map_err(anyhow::Error::from).and_then(|r| r) {
            tasks.abort_all();
            return Err(e);
        }
    }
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
    crate::discover::start(&id.fingerprint, bind.port());
    let log: Log = Arc::new(log);
    let reload = tokio::spawn(reload_peers(load, trust.clone(), log.clone()));
    let served = run(endpoint, trust, out_dir, log).await;
    reload.abort();
    served
}

/// [`serve`], plus the device-list mesh: this device answers other devices' list exchanges and,
/// every 30 seconds, swaps lists with the devices it is paired with (see [`crate::mesh`]). The
/// device list is read from `dir`, so pairing or removing a device takes effect without a restart.
pub async fn serve_mesh(id: &Identity, dir: &Path, bind: SocketAddr, out_dir: PathBuf, log: impl Fn(String) + Send + Sync + 'static) -> Result<()> {
    let load = {
        let (dir, fp) = (dir.to_path_buf(), id.fingerprint.clone());
        move || Peers::load(&dir, &fp)
    };
    let trust: Trust = Arc::new(RwLock::new(load()?.trust_map()));
    // The receiver's own socket, so the relay keepalive can be sent from the very same port.
    let socket = std::net::UdpSocket::bind(bind).with_context(|| format!("cannot listen on {bind}"))?;
    let keep_socket = socket.try_clone()?;
    let endpoint = Endpoint::new(quinn::EndpointConfig::default(), Some(tls::server_config(id, trust.clone())?), socket, Arc::new(quinn::TokioRuntime))?;
    let log: Log = Arc::new(log);
    if crate::peers::discovery(dir)? {
        crate::discover::start(&id.fingerprint, endpoint.local_addr()?.port());
    } else {
        log("local-network discovery is off (settings.json)".into());
    }
    let relay = tokio::spawn({
        let (dir, fp, log) = (dir.to_path_buf(), id.fingerprint.clone(), log.clone());
        crate::relay::keepalive(dir, fp, keep_socket, move |m| log(m))
    });
    let reload = tokio::spawn(reload_peers(load, trust.clone(), log.clone()));
    let sync = tokio::spawn(crate::mesh::sync_loop(id.clone(), dir.to_path_buf(), log.clone()));
    let served = run_with(endpoint, trust, out_dir, log, Some(crate::mesh::Ctx { dir: dir.to_path_buf(), own: id.fingerprint.clone() })).await;
    reload.abort();
    sync.abort();
    relay.abort();
    served
}

/// The accept loop of [`serve`], on an endpoint you built (with a config from [`tls::server_config`]).
pub async fn run(endpoint: Endpoint, trust: Trust, out_dir: PathBuf, log: Log) -> Result<()> {
    run_with(endpoint, trust, out_dir, log, None).await
}

/// [`run`], also answering device-list exchanges if `mesh` is given.
pub(crate) async fn run_with(endpoint: Endpoint, trust: Trust, out_dir: PathBuf, log: Log, mesh: Option<crate::mesh::Ctx>) -> Result<()> {
    tokio::fs::create_dir_all(&out_dir).await?;
    log(format!("listening on {} -> {} ({} paired devices)", endpoint.local_addr()?, out_dir.display(), trust.read().unwrap().len()));
    while let Some(incoming) = endpoint.accept().await {
        tokio::spawn(handle_connection(incoming, trust.clone(), out_dir.clone(), log.clone(), mesh.clone()));
    }
    Ok(())
}

/// Poll `load` and swap in the new trust map when it changes.
async fn reload_peers(load: impl Fn() -> Result<Peers>, trust: Trust, log: Log) {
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

async fn handle_connection(incoming: quinn::Incoming, trust: Trust, out_dir: PathBuf, log: Log, mesh: Option<crate::mesh::Ctx>) {
    let conn = match incoming.await {
        Ok(conn) => conn,
        Err(e) => return log(format!("rejected connection: {e}")),
    };
    let who = tls::peer_fingerprint(&conn).and_then(|fp| trust.read().unwrap().get(&fp).cloned()).unwrap_or_else(|| "unknown".into());
    if crate::mesh::wants(&conn) {
        if let Some(ctx) = mesh {
            match crate::mesh::serve_conn(conn, &ctx).await {
                Ok(0) => {}
                Ok(n) => log(format!("device list: {n} update(s) from {who}")),
                Err(e) => log(format!("device list exchange with {who} failed: {e:#}")),
            }
        }
        return;
    }
    if tls::is_clip(&conn) {
        match crate::clip::serve_conn(conn).await {
            Ok(text) => log(crate::clip::log_line(&who, &text)),
            Err(e) => log(format!("clipboard from {who} failed: {e:#}")),
        }
        return;
    }
    if tls::is_app(&conn) {
        // Only a server running with a config folder (not a bare `serve`) has an app to offer.
        if let Some(ctx) = &mesh {
            match crate::app::serve_conn(conn, &ctx.dir).await {
                Ok(0) => {}
                Ok(version) => log(format!("sent app version {version} to {who}")),
                Err(e) => log(format!("app update for {who} failed: {e:#}")),
            }
        }
        return;
    }
    let v2 = tls::protocol_version(&conn) >= 2;
    log(format!("{who} connected (protocol v{})", if v2 { 2 } else { 1 }));
    while let Ok((tx, rx)) = conn.accept_bi().await {
        let (out_dir, log, who) = (out_dir.clone(), log.clone(), who.clone());
        tokio::spawn(async move {
            match receive_file(&out_dir, v2, tx, rx).await {
                Ok(path) => log(format!("received {} from {who}", path.display())),
                Err(e) => log(format!("transfer from {who} failed: {e:#}")),
            }
        });
    }
}

/// Where an incoming file goes, and what is already there from an earlier attempt.
#[derive(Debug)]
struct Target {
    dir: PathBuf,
    name: String,
    part: PathBuf,
    have: u64,
}

fn part_path(out_dir: &Path, rel: &str, prefix_hash: &str, size: u64) -> PathBuf {
    let key = blake3::hash(format!("{rel}\0{prefix_hash}\0{size}").as_bytes()).to_hex();
    out_dir.join(".parts").join(format!("{}.part", &key[..32]))
}

/// Validate an untrusted header and decide where the file will live. Any error is sent to the
/// sender as the rejection reason.
async fn prepare(out_dir: &Path, v2: bool, header: &Header) -> Result<Target> {
    ensure!(header.prefix_hash.len() == 64 && header.prefix_hash.bytes().all(|b| b.is_ascii_hexdigit()), "bad header");
    let mut parts = if v2 { sanitize_path(&header.name)? } else { vec![sanitize(&header.name)?] };
    let name = parts.pop().context("empty path")?;
    let rel = parts.iter().chain([&name]).cloned().collect::<Vec<_>>().join("/");
    let dir = parts.iter().fold(out_dir.to_path_buf(), |dir, part| dir.join(part));
    let part = part_path(out_dir, &rel, &header.prefix_hash, header.size);
    let have = tokio::fs::metadata(&part).await.map_or(0, |m| m.len());
    let have = if have <= header.size { have } else { 0 };
    net::ensure_space(out_dir, header.size - have)?;
    Ok(Target { dir, name, part, have })
}

async fn receive_file(out_dir: &Path, v2: bool, mut tx: SendStream, mut rx: RecvStream) -> Result<PathBuf> {
    let header: Header = read_msg(&mut rx).await?;
    let target = match prepare(out_dir, v2, &header).await {
        Ok(target) => target,
        Err(e) => {
            write_msg(&mut tx, &Reply { accept: false, offset: 0, reason: Some(e.to_string()) }).await?;
            let _ = tx.finish();
            let _ = tx.stopped().await; // let the sender read the reason before the stream drops
            return Err(e);
        }
    };
    let Target { dir, name, part, have: offset } = target;

    // Resume from whatever a previous attempt of this exact file left behind.
    tokio::fs::create_dir_all(part.parent().context("part file has a folder")?).await?;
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
        let _ = tx.finish();
        let _ = tx.stopped().await;
        bail!("checksum mismatch for {name}");
    }
    tokio::fs::create_dir_all(&dir).await?;
    let dest = unique_path(&dir, &name);
    tokio::fs::rename(&part, &dest).await?;
    tx.write_all(&[1]).await?;
    tx.finish()?;
    let _ = tx.stopped().await; // let the sender read the confirmation before the stream drops
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_first_address_to_answer_wins_and_a_dead_one_costs_nothing() {
        let started = std::time::Instant::now();
        let got = race_connect(vec!["dead".into(), "alive".into()], Duration::from_millis(50), |a| async move {
            if a == "dead" {
                tokio::time::sleep(Duration::from_secs(60)).await; // never answers within the test
                Ok(a)
            } else {
                Ok(a)
            }
        })
        .await
        .unwrap();
        assert_eq!(got, "alive");
        assert!(started.elapsed() < Duration::from_secs(2), "waited for the dead address");

        let err = race_connect::<String, _, _>(vec!["a".into(), "b".into()], Duration::from_millis(1), |a| async move { Err(anyhow::anyhow!("no route to {a}")) })
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("no route"), "{err:#}");
    }
    use std::sync::{atomic::{AtomicU64, Ordering}, Mutex};

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8).collect()
    }

    /// A receiver on a loopback port that trusts one client.
    struct Rig {
        server: Identity,
        client: Identity,
        addr: SocketAddr,
        out: tempfile::TempDir,
        _ids: [tempfile::TempDir; 2],
    }

    async fn rig() -> Rig {
        let (a, b, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (server, client) = (Identity::load_or_create(a.path()).unwrap(), Identity::load_or_create(b.path()).unwrap());
        let trust: Trust = Arc::new(RwLock::new([(client.fingerprint.clone(), "client".to_string())].into()));
        let endpoint = Endpoint::server(tls::server_config(&server, trust.clone()).unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = endpoint.local_addr().unwrap();
        tokio::spawn(run(endpoint, trust, out.path().to_path_buf(), Arc::new(|_: String| {})));
        Rig { server, client, addr, out, _ids: [a, b] }
    }

    impl Rig {
        async fn connect(&self) -> Connection {
            connect(&self.client, &self.server.fingerprint, self.addr).await.unwrap()
        }
    }

    fn write_src(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    fn prefix_hash(bytes: &[u8]) -> String {
        blake3::hash(&bytes[..bytes.len().min(CHUNK)]).to_hex().to_string()
    }

    #[test]
    fn sanitize_drops_directories() {
        assert_eq!(sanitize("a/b/c.txt").unwrap(), "c.txt");
        assert_eq!(sanitize("..\\..\\win.ini").unwrap(), "win.ini");
        assert_eq!(sanitize("plain.txt").unwrap(), "plain.txt");
    }

    #[test]
    fn sanitize_rejects_nothing_names() {
        for bad in ["", ".", "..", "a/..", "  ", "..."] {
            assert!(sanitize(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn sanitize_defuses_windows_tricks() {
        assert_eq!(sanitize("C:evil.txt").unwrap(), "C_evil.txt"); // drive-relative path
        assert_eq!(sanitize("notes.txt:hidden").unwrap(), "notes.txt_hidden"); // alternate data stream
        assert_eq!(sanitize("con.txt").unwrap(), "_con.txt");
        assert_eq!(sanitize("NUL").unwrap(), "_NUL");
        assert_eq!(sanitize("lpt1").unwrap(), "_lpt1");
        assert_eq!(sanitize("com10.txt").unwrap(), "com10.txt");
        assert_eq!(sanitize("trailing. . ").unwrap(), "trailing");
        assert_eq!(sanitize("a\0b").unwrap(), "a_b");
        assert!(sanitize(&"x".repeat(300)).is_err());
    }

    #[test]
    fn sanitize_path_keeps_structure_and_refuses_escapes() {
        assert_eq!(sanitize_path("a/b/c.txt").unwrap(), ["a", "b", "c.txt"]);
        for bad in ["../x", "a/../x", "/etc/passwd", "\\x", "a//b", "a/./b", "", "a/"] {
            assert!(sanitize_path(bad).is_err(), "{bad:?} should be rejected");
        }
        assert_eq!(sanitize_path("a\\b/c").unwrap(), ["a_b", "c"]);
        assert!(sanitize_path(&vec!["d"; 100].join("/")).is_err());
    }

    #[test]
    fn unique_path_numbers_collisions() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(unique_path(dir.path(), "a.txt"), dir.path().join("a.txt"));
        std::fs::write(dir.path().join("a.txt"), "").unwrap();
        assert_eq!(unique_path(dir.path(), "a.txt"), dir.path().join("a (1).txt"));
        std::fs::write(dir.path().join("a (1).txt"), "").unwrap();
        assert_eq!(unique_path(dir.path(), "a.txt"), dir.path().join("a (2).txt"));
        std::fs::write(dir.path().join("noext"), "").unwrap();
        assert_eq!(unique_path(dir.path(), "noext"), dir.path().join("noext (1)"));
    }

    #[test]
    fn collect_walks_folders_and_names_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("sub/b.txt"), "bb").unwrap();
        std::fs::write(root.join("sub/deep/c.txt"), "ccc").unwrap();
        let single = dir.path().join("one.bin");
        std::fs::write(&single, "x").unwrap();
        let items = collect(&[root, single]).unwrap();
        let names: Vec<_> = items.iter().map(|i| (i.name.as_str(), i.size)).collect();
        assert_eq!(names, [("proj/a.txt", 1), ("proj/sub/b.txt", 2), ("proj/sub/deep/c.txt", 3), ("one.bin", 1)]);
        assert!(collect(&[dir.path().join("missing")]).is_err());
    }

    #[tokio::test]
    async fn sends_a_file_and_verifies_it() {
        let rig = rig().await;
        let bytes = data(3 * CHUNK + 123);
        let (_src, path) = write_src("hello.bin", &bytes);
        let conn = rig.connect().await;
        assert_eq!(tls::protocol_version(&conn), 2);
        send_file(&conn, &path, "hello.bin", |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(rig.out.path().join("hello.bin")).unwrap(), bytes);
        // Sending it again never overwrites.
        send_file(&conn, &path, "hello.bin", |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(rig.out.path().join("hello (1).bin")).unwrap(), bytes);
    }

    #[tokio::test]
    async fn sends_an_empty_file() {
        let rig = rig().await;
        let (_src, path) = write_src("empty", b"");
        send_file(&rig.connect().await, &path, "empty", |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(rig.out.path().join("empty")).unwrap(), b"");
    }

    #[tokio::test]
    async fn resumes_from_a_partial_file() {
        let rig = rig().await;
        let bytes = data(3 * CHUNK + 123);
        let (_src, path) = write_src("big.bin", &bytes);
        let part = part_path(rig.out.path(), "big.bin", &prefix_hash(&bytes), bytes.len() as u64);
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(&part, &bytes[..CHUNK + 5]).unwrap();

        let first = Mutex::new(None);
        send_file(&rig.connect().await, &path, "big.bin", |done, _| {
            first.lock().unwrap().get_or_insert(done);
        })
        .await
        .unwrap();
        assert_eq!(*first.lock().unwrap(), Some(CHUNK as u64 + 5), "should continue from the saved offset");
        assert_eq!(std::fs::read(rig.out.path().join("big.bin")).unwrap(), bytes);
        assert!(!part.exists());
    }

    #[tokio::test]
    async fn a_corrupt_partial_fails_once_then_is_discarded() {
        let rig = rig().await;
        let bytes = data(2 * CHUNK + 7);
        let (_src, path) = write_src("c.bin", &bytes);
        let part = part_path(rig.out.path(), "c.bin", &prefix_hash(&bytes), bytes.len() as u64);
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(&part, vec![0xAAu8; 1000]).unwrap(); // not what the file starts with

        let conn = rig.connect().await;
        let err = send_file(&conn, &path, "c.bin", |_, _| {}).await.unwrap_err();
        assert!(format!("{err:#}").contains("checksum"), "{err:#}");
        assert!(!rig.out.path().join("c.bin").exists(), "a bad file must never appear");
        assert!(!part.exists(), "the bad partial must be deleted");

        send_file(&conn, &path, "c.bin", |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(rig.out.path().join("c.bin")).unwrap(), bytes);
    }

    #[tokio::test]
    async fn refuses_names_that_escape_the_folder() {
        let rig = rig().await;
        let (_src, path) = write_src("x.txt", b"payload");
        let conn = rig.connect().await;
        for evil in ["../escape.txt", "a/../../escape.txt", "/abs.txt"] {
            assert!(send_file(&conn, &path, evil, |_, _| {}).await.is_err(), "{evil} should be refused");
        }
        let outside = rig.out.path().parent().unwrap();
        assert!(!outside.join("escape.txt").exists() && !outside.join("abs.txt").exists());
        // Windows-only tricks are defused to plain names rather than refused.
        send_file(&conn, &path, "C:drive.txt", |_, _| {}).await.unwrap();
        assert!(rig.out.path().join("C_drive.txt").exists());
    }

    #[tokio::test]
    async fn sends_folders_in_parallel() {
        let rig = rig().await;
        let src = tempfile::tempdir().unwrap();
        let root = src.path().join("proj");
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        let files = [("a.txt", data(10)), ("sub/b.bin", data(2 * CHUNK + 1)), ("sub/deep/c.bin", data(CHUNK)), ("sub/deep/empty", vec![])];
        for (name, bytes) in &files {
            std::fs::write(root.join(name), bytes).unwrap();
        }
        let items = collect(&[root]).unwrap();
        assert_eq!(items.len(), 4);

        let total = Arc::new(AtomicU64::new(0));
        let seen = total.clone();
        send_all(&rig.connect().await, &items, 3, move |_, done, _| {
            seen.fetch_max(done, Ordering::Relaxed);
        })
        .await
        .unwrap();
        assert!(total.load(Ordering::Relaxed) >= 2 * CHUNK as u64);
        for (name, bytes) in &files {
            assert_eq!(&std::fs::read(rig.out.path().join("proj").join(name)).unwrap(), bytes, "{name}");
        }
    }

    #[tokio::test]
    async fn an_unpaired_device_cannot_send() {
        let rig = rig().await;
        let stranger_dir = tempfile::tempdir().unwrap();
        let stranger = Identity::load_or_create(stranger_dir.path()).unwrap();
        let (_src, path) = write_src("x.txt", b"hi");
        let attempt = async {
            let conn = connect(&stranger, &rig.server.fingerprint, rig.addr).await?;
            send_file(&conn, &path, "x.txt", |_, _| {}).await
        };
        assert!(attempt.await.is_err());
        assert!(!rig.out.path().join("x.txt").exists());
    }

    #[tokio::test]
    async fn refuses_a_server_that_is_not_the_pinned_one() {
        let rig = rig().await;
        let wrong = "0".repeat(64);
        assert!(connect(&rig.client, &wrong, rig.addr).await.is_err());
    }

    #[tokio::test]
    async fn old_v1_peers_still_work_but_cannot_send_folders() {
        let rig = rig().await;
        let conn = connect_alpn(&rig.client, &rig.server.fingerprint, rig.addr, &[crate::ALPN_V1]).await.unwrap();
        assert_eq!(tls::protocol_version(&conn), 1);

        let (_src, path) = write_src("legacy.txt", b"old but fine");
        send_file(&conn, &path, "legacy.txt", |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(rig.out.path().join("legacy.txt")).unwrap(), b"old but fine");

        // A v1 receiver flattens paths, so a v2 sender refuses to send a folder to it.
        let nested = [Item { path: path.clone(), name: "dir/legacy.txt".into(), size: 12 }];
        let err = send_all(&conn, &nested, 1, |_, _, _| {}).await.unwrap_err();
        assert!(err.to_string().contains("older QuicDrop"), "{err}");
        // And if a v1 client sends a path anyway, the receiver flattens it (the old behaviour).
        send_file(&conn, &path, "x/y/flat.txt", |_, _| {}).await.unwrap();
        assert!(rig.out.path().join("flat.txt").exists());
    }

    #[tokio::test]
    async fn refuses_a_file_that_cannot_fit() {
        let rig = rig().await;
        let target = prepare(rig.out.path(), true, &Header { name: "huge".into(), size: u64::MAX / 2, prefix_hash: "0".repeat(64) }).await;
        assert!(target.unwrap_err().to_string().contains("free disk space"));
    }
}
