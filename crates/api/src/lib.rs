//! The surface a UI calls: plain structs and functions, no QUIC or TLS types.
//!
//! This is the seam for the Flutter front end (through `flutter_rust_bridge`) and for Android:
//! everything takes an explicit config directory (Android has no home directory to guess),
//! progress comes through callbacks, and nothing prints or reads the terminal.

use anyhow::{ensure, Context, Result};
use quicdrop_core::{connect::connect_peer, identity, pair, server, transfer, Identity, Peer, Peers, ALPNS, PAIR_PORT};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

/// A paired device.
#[derive(Clone, Debug, PartialEq)]
pub struct PeerInfo {
    pub name: String,
    pub fingerprint: String,
    pub addr: Option<String>,
}

/// Overall progress of one `send`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    pub sent: u64,
    pub total: u64,
    pub files: usize,
}

/// This device: its identity and its config directory.
#[derive(Clone)]
pub struct Node {
    dir: PathBuf,
    id: Identity,
}

/// A running receiver. Dropping it or calling [`Receiver::stop`] stops listening.
pub struct Receiver {
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Receiver {
    pub fn stop(&self) {
        self.task.abort();
    }

    pub fn is_running(&self) -> bool {
        !self.task.is_finished()
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Node {
    /// Open (creating on first use) the identity stored in `config_dir`.
    pub fn open(config_dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = config_dir.into();
        let id = Identity::load_or_create(&dir)?;
        Ok(Self { dir, id })
    }

    /// Open the identity in the platform's default config directory (desktop only).
    pub fn open_default() -> Result<Self> {
        Self::open(identity::default_dir()?)
    }

    pub fn fingerprint(&self) -> &str {
        &self.id.fingerprint
    }

    pub fn config_dir(&self) -> &Path {
        &self.dir
    }

    fn load_peers(&self) -> Result<Peers> {
        Peers::load(&self.dir, &self.id.fingerprint)
    }

    pub fn peers(&self) -> Result<Vec<PeerInfo>> {
        let info = |(name, p): (&str, &Peer)| PeerInfo {
            name: name.into(),
            fingerprint: p.fingerprint.clone(),
            addr: p.addr.clone(),
        };
        Ok(self.load_peers()?.all().into_iter().map(info).collect())
    }

    /// The device that was just paired.
    fn newly_paired(&self, fingerprint: &str) -> Result<PeerInfo> {
        self.peers()?.into_iter().find(|p| p.fingerprint == fingerprint).context("paired device vanished")
    }

    /// Pair with a device by hand (a pairing code is easier; see [`Node::pairing_code`]).
    pub fn add_peer(&self, name: &str, fingerprint: &str, addr: Option<String>) -> Result<()> {
        let mut peers = self.load_peers()?;
        peers.add(name, fingerprint, addr)?;
        peers.save()
    }

    pub fn remove_peer(&self, name: &str) -> Result<bool> {
        let mut peers = self.load_peers()?;
        let removed = peers.remove(name);
        peers.save()?;
        Ok(removed)
    }

    // ---------------------------------------------------------- pairing

    /// A fresh one-time pairing code (`quicdrop://pair?...`) for this device, to show as a QR code.
    /// `addr` is how the other device reaches this one (its Tailscale address).
    pub fn pairing_code(&self, name: &str, addr: &str) -> Result<String> {
        Ok(pair::Offer::new(name, &self.id.fingerprint, addr)?.uri())
    }

    /// Wait for the device that scans `code` to pair. Resolves to the new device.
    pub async fn wait_for_pairing(&self, code: &str, wait: Duration) -> Result<PeerInfo> {
        let offer = pair::Offer::parse(code)?;
        ensure!(offer.fingerprint == self.id.fingerprint, "that code was made by another device");
        let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PAIR_PORT);
        let joined = pair::host(&self.id, &self.dir, bind, &offer, wait).await?;
        self.newly_paired(&joined.fingerprint)
    }

    /// Pair with the device that made `code` (scanned or pasted). Resolves to that device.
    pub async fn pair_with(&self, code: &str, own_name: &str) -> Result<PeerInfo> {
        let offer = pair::Offer::parse(code)?;
        pair::join(&self.id, &self.dir, &offer, own_name).await?;
        self.newly_paired(&offer.fingerprint)
    }

    // ---------------------------------------------------- send & receive

    /// Listen for files from paired devices. The device list is re-read while running.
    pub fn start_receiver(
        &self,
        out_dir: PathBuf,
        bind: SocketAddr,
        log: impl Fn(String) + Send + Sync + 'static,
    ) -> Receiver {
        let (id, dir) = (self.id.clone(), self.dir.clone());
        Receiver { task: tokio::spawn(async move { server::serve(&id, &dir, bind, out_dir, log).await }) }
    }

    /// Send files and folders to a paired device, several at a time. `addr` overrides the saved address.
    /// `on_progress` is called often from several tasks; it is throttled to about 10 calls a second.
    pub async fn send(
        &self,
        peer: &str,
        paths: &[PathBuf],
        addr: Option<&str>,
        parallel: usize,
        on_progress: impl Fn(Progress) + Send + Sync + 'static,
    ) -> Result<Progress> {
        let peers = self.load_peers()?;
        let peer = peers.require(peer)?;
        let items = transfer::collect(paths)?;
        ensure!(!items.is_empty(), "nothing to send");
        let conn = connect_peer(&self.id, peer, addr, ALPNS).await?;

        let files = items.len();
        let total = items.iter().map(|i| i.size).sum();
        // Bytes sent so far, per file.
        let done: Arc<[AtomicU64]> = items.iter().map(|_| AtomicU64::new(0)).collect();
        let sent = done.clone();
        let tally = move || Progress { sent: sent.iter().map(|d| d.load(Ordering::Relaxed)).sum(), total, files };

        let (started, last) = (Instant::now(), AtomicU64::new(0));
        let current = tally.clone();
        let report = move |index: usize, bytes: u64, _| {
            done[index].store(bytes, Ordering::Relaxed);
            let ms = started.elapsed().as_millis() as u64;
            if ms.saturating_sub(last.load(Ordering::Relaxed)) >= 100 {
                last.store(ms, Ordering::Relaxed);
                on_progress(current());
            }
        };
        transfer::send_all(&conn, &items, parallel, report).await?;
        conn.close(0u32.into(), b"done");
        Ok(tally())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node() -> (tempfile::TempDir, Node) {
        let dir = tempfile::tempdir().unwrap();
        let node = Node::open(dir.path()).unwrap();
        (dir, node)
    }

    #[tokio::test]
    async fn a_whole_session_through_the_api() {
        let ((_da, a), (_db, b), out) = (node(), node(), tempfile::tempdir().unwrap());

        // Pair b with a through a pairing code, as a phone scanning a QR code would.
        let code = a.pairing_code("alpha", "127.0.0.1").unwrap();
        let waiting = {
            let (a, code) = (a.clone(), code.clone());
            tokio::spawn(async move { a.wait_for_pairing(&code, Duration::from_secs(20)).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let on_b = b.pair_with(&code, "beta").await.unwrap();
        assert_eq!((on_b.name.as_str(), on_b.fingerprint.as_str()), ("alpha", a.fingerprint()));
        let on_a = waiting.await.unwrap().unwrap();
        assert_eq!(on_a.fingerprint, b.fingerprint());
        assert_eq!(a.peers().unwrap().len(), 1);

        // a receives, b sends a folder.
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let free_port = std::net::UdpSocket::bind(bind).unwrap().local_addr().unwrap().port();
        let receiver = a.start_receiver(out.path().to_path_buf(), SocketAddr::new(bind.ip(), free_port), |_| {});
        tokio::time::sleep(Duration::from_millis(300)).await;
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("docs/sub")).unwrap();
        std::fs::write(src.path().join("docs/one.txt"), "one").unwrap();
        std::fs::write(src.path().join("docs/sub/two.txt"), vec![7u8; 3_000_000]).unwrap();

        let last = Arc::new(std::sync::Mutex::new(None));
        let seen = last.clone();
        let result = b
            .send("alpha", &[src.path().join("docs")], Some(&format!("127.0.0.1:{free_port}")), 2, move |p| {
                *seen.lock().unwrap() = Some(p)
            })
            .await
            .unwrap();
        assert_eq!(result, Progress { sent: 3_000_003, total: 3_000_003, files: 2 });
        assert_eq!(std::fs::read_to_string(out.path().join("docs/one.txt")).unwrap(), "one");
        assert_eq!(std::fs::metadata(out.path().join("docs/sub/two.txt")).unwrap().len(), 3_000_000);

        assert!(receiver.is_running());
        receiver.stop();
    }

    #[tokio::test]
    async fn errors_are_plain_messages() {
        let (_d, n) = node();
        let err = n.send("nobody", &[PathBuf::from("x")], None, 1, |_| {}).await.unwrap_err();
        assert!(err.to_string().contains("unknown device"), "{err}");
        assert!(n.pair_with("not a code", "me").await.is_err());
        let other = n.pairing_code("x", "127.0.0.1").unwrap();
        let (_d2, n2) = node();
        assert!(
            n2.wait_for_pairing(&other, Duration::from_secs(1)).await.is_err(),
            "a code only works on the device that made it"
        );
        assert!(!n.remove_peer("ghost").unwrap());
    }
}
