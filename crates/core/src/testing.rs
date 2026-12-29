use crate::{server, Identity, Peer, Peers};
use std::{net::SocketAddr, path::Path, time::Duration};
use tokio::task::JoinHandle;

pub struct Device {
    pub id: Identity,
    dir: tempfile::TempDir,
}

pub fn device() -> Device {
    let dir = tempfile::tempdir().unwrap();
    Device { id: Identity::load_or_create(dir.path()).unwrap(), dir }
}

pub fn free_addr() -> SocketAddr {
    std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

impl Device {
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn peers(&self) -> Peers {
        Peers::load(self.path(), &self.id.fingerprint).unwrap()
    }

    pub fn trust(&self, name: &str, other: &Device, addr: Option<String>) {
        let mut peers = self.peers();
        peers.add(name, &other.id.fingerprint, addr).unwrap();
        peers.save().unwrap();
    }

    pub fn as_peer(&self, addr: impl ToString) -> Peer {
        Peer { fingerprint: self.id.fingerprint.clone(), addr: Some(addr.to_string()), alt: vec![] }
    }

    pub async fn serve(&self, addr: SocketAddr, log: impl Fn(String) + Send + Sync + 'static) -> JoinHandle<()> {
        let (id, dir) = (self.id.clone(), self.path().to_path_buf());
        let task =
            tokio::spawn(async move { server::serve(&id, &dir, addr, dir.join("received"), log).await.unwrap() });
        tokio::time::sleep(Duration::from_millis(400)).await;
        task
    }
}

pub async fn eventually<T>(mut check: impl FnMut() -> Option<T>) -> Option<T> {
    for _ in 0..120 {
        if let Some(found) = check() {
            return Some(found);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}
