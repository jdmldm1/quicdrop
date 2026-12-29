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

use crate::{names, net, tls, wire};
use anyhow::{bail, ensure, Context, Result};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use std::{
    io::SeekFrom,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::Semaphore,
    task::JoinSet,
};

const CHUNK: usize = 1 << 20;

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
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .collect::<std::io::Result<_>>()?;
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
        let name = base
            .file_name()
            .and_then(|n| n.to_str())
            .with_context(|| format!("{}: no usable name", path.display()))?
            .to_string();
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
    let prefix_hash = prefix.finalize().to_hex().to_string();
    wire::write_msg(&mut tx, &Header { name: wire_name.to_string(), size, prefix_hash }).await?;
    let reply: Reply = wire::read_msg(&mut rx).await?;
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
pub async fn send_all(
    conn: &Connection,
    items: &[Item],
    parallel: usize,
    progress: impl Fn(usize, u64, u64) + Send + Sync + 'static,
) -> Result<()> {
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
            send_file(&conn, &item.path, &item.name, |done, total| progress(index, done, total))
                .await
                .with_context(|| item.name.clone())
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
async fn prepare(out_dir: &Path, version: u8, header: &Header) -> Result<Target> {
    ensure!(header.prefix_hash.len() == 64 && header.prefix_hash.bytes().all(|b| b.is_ascii_hexdigit()), "bad header");
    let mut parts =
        if version >= 2 { names::sanitize_path(&header.name)? } else { vec![names::sanitize(&header.name)?] };
    let name = parts.pop().context("empty path")?;
    let rel = parts.iter().chain([&name]).cloned().collect::<Vec<_>>().join("/");
    let dir = parts.iter().fold(out_dir.to_path_buf(), |dir, part| dir.join(part));
    let part = part_path(out_dir, &rel, &header.prefix_hash, header.size);
    let have = fs::metadata(&part).await.map_or(0, |m| m.len());
    let have = if have <= header.size { have } else { 0 };
    net::ensure_space(out_dir, header.size - have)?;
    Ok(Target { dir, name, part, have })
}

/// Receive one file over its own stream, sent with file protocol `version`. Returns where it was stored.
pub(crate) async fn receive_file(
    out_dir: &Path,
    version: u8,
    mut tx: SendStream,
    mut rx: RecvStream,
) -> Result<PathBuf> {
    let header: Header = wire::read_msg(&mut rx).await?;
    let Target { dir, name, part, have: offset } = match prepare(out_dir, version, &header).await {
        Ok(target) => target,
        Err(e) => {
            wire::write_msg(&mut tx, &Reply { accept: false, offset: 0, reason: Some(e.to_string()) }).await?;
            let _ = wire::finish(&mut tx).await;
            return Err(e);
        }
    };

    // Resume from whatever a previous attempt of this exact file left behind.
    fs::create_dir_all(part.parent().context("part file has a folder")?).await?;
    let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&part).await?;
    file.set_len(offset).await?;
    let mut buf = vec![0u8; CHUNK];
    let mut hasher = blake3::Hasher::new();
    hash_bytes(&mut file, &mut hasher, offset, &mut buf).await?;
    file.seek(SeekFrom::Start(offset)).await?;
    wire::write_msg(&mut tx, &Reply { accept: true, offset, reason: None }).await?;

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
        let _ = fs::remove_file(&part).await; // corrupt: never resume from it
        tx.write_all(&[0]).await?;
        let _ = wire::finish(&mut tx).await;
        bail!("checksum mismatch for {name}");
    }
    fs::create_dir_all(&dir).await?;
    let dest = names::unique_path(&dir, &name);
    fs::rename(&part, &dest).await?;
    tx.write_all(&[1]).await?;
    wire::finish(&mut tx).await?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        connect::connect,
        server::{self, Ctx},
        testing::{device, Device},
        tls::Trust,
        ALPNS, ALPN_V1,
    };
    use quinn::Endpoint;
    use std::{
        net::SocketAddr,
        sync::{
            atomic::{AtomicU64, Ordering},
            Mutex, RwLock,
        },
    };

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i.wrapping_mul(31) ^ (i >> 8)) as u8).collect()
    }

    /// A receiver on a loopback port that trusts one client.
    struct Rig {
        server: Device,
        client: Device,
        addr: SocketAddr,
        out: tempfile::TempDir,
    }

    async fn rig() -> Rig {
        let (server, client, out) = (device(), device(), tempfile::tempdir().unwrap());
        let trust: Trust = Arc::new(RwLock::new([(client.id.fingerprint.clone(), "client".to_string())].into()));
        let config = tls::server_config(&server.id, trust.clone()).unwrap();
        let endpoint = Endpoint::server(config, "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = endpoint.local_addr().unwrap();
        let ctx = Ctx {
            dir: server.path().to_path_buf(),
            own: server.id.fingerprint.clone(),
            out: out.path().to_path_buf(),
            trust,
            log: Arc::new(|_| {}),
        };
        tokio::spawn(server::accept(endpoint, Arc::new(ctx)));
        Rig { server, client, addr, out }
    }

    impl Rig {
        async fn connect(&self) -> Connection {
            connect(&self.client.id, &self.server.id.fingerprint, self.addr, ALPNS).await.unwrap()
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
        let files = [
            ("a.txt", data(10)),
            ("sub/b.bin", data(2 * CHUNK + 1)),
            ("sub/deep/c.bin", data(CHUNK)),
            ("sub/deep/empty", vec![]),
        ];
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
        let stranger = device();
        let (_src, path) = write_src("x.txt", b"hi");
        let attempt = async {
            let conn = connect(&stranger.id, &rig.server.id.fingerprint, rig.addr, ALPNS).await?;
            send_file(&conn, &path, "x.txt", |_, _| {}).await
        };
        assert!(attempt.await.is_err());
        assert!(!rig.out.path().join("x.txt").exists());
    }

    #[tokio::test]
    async fn refuses_a_server_that_is_not_the_pinned_one() {
        let rig = rig().await;
        let wrong = "0".repeat(64);
        assert!(connect(&rig.client.id, &wrong, rig.addr, ALPNS).await.is_err());
    }

    #[tokio::test]
    async fn old_v1_peers_still_work_but_cannot_send_folders() {
        let rig = rig().await;
        let conn = connect(&rig.client.id, &rig.server.id.fingerprint, rig.addr, &[ALPN_V1]).await.unwrap();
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
        let huge = Header { name: "huge".into(), size: u64::MAX / 2, prefix_hash: "0".repeat(64) };
        let target = prepare(rig.out.path(), 2, &huge).await;
        assert!(target.unwrap_err().to_string().contains("free disk space"));
    }
}
