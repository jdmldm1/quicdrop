//! Pairing two devices without copying fingerprints by hand.
//!
//! Device A runs `qd pair`, which shows a QR code (and a `quicdrop://pair?...` link) holding its
//! name, address, certificate fingerprint and a one-time secret. Device B scans or pastes it:
//!
//! * B connects to A and checks A's certificate against the **fingerprint in the code**, so B
//!   knows it is really talking to A (the code travels by eye or by a channel you trust);
//! * B proves it saw the code by sending the **one-time secret**, and A, which saw B's
//!   certificate in the handshake, stores B's fingerprint;
//! * B stores A's fingerprint from the code. Both sides now trust each other.
//!
//! The secret works once, A gives up after 5 wrong tries or a timeout, and nothing is trusted
//! until the secret matches.

use crate::{
    connect::dial,
    identity::is_fingerprint,
    net, tls,
    wire::{finish, read_msg, write_msg},
    Identity, Peers, ALPN_PAIR, PAIR_PORT,
};
use anyhow::{bail, ensure, Context, Result};
use quinn::Endpoint;
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::Path, time::Duration};
use tokio::time::timeout;

const SCHEME: &str = "quicdrop://pair?";
const MAX_WRONG: u32 = 5;

/// What the pairing code carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub name: String,
    pub fingerprint: String,
    /// Host (IP or MagicDNS name) to reach this device on; no port.
    pub addr: String,
    pub secret: String,
}

fn plain(s: &str, extra: &[char], max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
}

impl Offer {
    pub fn new(name: &str, fingerprint: &str, addr: &str) -> Result<Self> {
        let offer = Self {
            name: net::plain_name(name),
            fingerprint: fingerprint.into(),
            addr: addr.into(),
            secret: net::random_hex(8)?,
        };
        offer.check()?;
        Ok(offer)
    }

    fn check(&self) -> Result<()> {
        ensure!(plain(&self.name, &['-', '_'], 32), "bad device name in the code");
        ensure!(is_fingerprint(&self.fingerprint), "bad fingerprint in the code");
        ensure!(plain(&self.addr, &['.', '-', '_', ':'], 255), "bad address in the code");
        ensure!(plain(&self.secret, &[], 64) && self.secret.len() >= 16, "bad secret in the code");
        Ok(())
    }

    pub fn uri(&self) -> String {
        format!("{SCHEME}n={}&f={}&a={}&s={}", self.name, self.fingerprint, self.addr, self.secret)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let query = text.trim().strip_prefix(SCHEME);
        let query = query.context("not a QuicDrop pairing code (expected quicdrop://pair?...)")?;
        let (mut name, mut fingerprint, mut addr, mut secret) = (None, None, None, None);
        for pair in query.split('&') {
            match pair.split_once('=') {
                Some(("n", v)) => name = Some(v),
                Some(("f", v)) => fingerprint = Some(v.to_lowercase()),
                Some(("a", v)) => addr = Some(v),
                Some(("s", v)) => secret = Some(v),
                _ => {}
            }
        }
        let offer = Self {
            name: name.context("code has no name")?.into(),
            fingerprint: fingerprint.context("code has no fingerprint")?,
            addr: addr.context("code has no address")?.into(),
            secret: secret.context("code has no secret")?.into(),
        };
        offer.check()?;
        Ok(offer)
    }
}

/// `name`, or `name-2`, `name-3`... if another device already has it.
fn unique_name(peers: &Peers, name: &str, fingerprint: &str) -> String {
    if let Some(existing) = peers.name_of(fingerprint) {
        return existing.to_string();
    }
    let base = net::plain_name(name);
    let numbered = (2..).map(|n| format!("{base}-{n}"));
    let mut candidates = std::iter::once(base.clone()).chain(numbered);
    candidates.find(|n| peers.get(n).is_none()).expect("endless iterator")
}

/// Trust a device from now on. Returns the name it is stored under.
fn store(dir: &Path, id: &Identity, name: &str, fingerprint: &str, addr: Option<String>) -> Result<String> {
    let mut peers = Peers::load(dir, &id.fingerprint)?;
    let name = unique_name(&peers, name, fingerprint);
    peers.add(&name, fingerprint, addr)?;
    peers.save()?;
    Ok(name)
}

#[derive(Serialize, Deserialize)]
struct JoinRequest {
    secret: String,
    name: String,
}

#[derive(Serialize, Deserialize)]
struct JoinReply {
    ok: bool,
}

/// A device that just paired with us.
#[derive(Debug)]
pub struct Joined {
    /// The name it is stored under.
    pub name: String,
    pub fingerprint: String,
}

/// Wait up to `wait` for one device to pair, using the secret in `offer`.
pub async fn host(id: &Identity, dir: &Path, bind: SocketAddr, offer: &Offer, wait: Duration) -> Result<Joined> {
    let endpoint = Endpoint::server(tls::pair_server_config(id)?, bind)
        .with_context(|| format!("cannot listen on {bind} (is another `qd pair` running?)"))?;
    host_on(endpoint, id, dir, offer, wait).await
}

/// [`host`] on an endpoint you made.
async fn host_on(endpoint: Endpoint, id: &Identity, dir: &Path, offer: &Offer, wait: Duration) -> Result<Joined> {
    let accept = async {
        let mut wrong = 0;
        while let Some(incoming) = endpoint.accept().await {
            // A failed handshake (a port scan, an unrelated client) neither pairs nor counts as a guess.
            match timeout(Duration::from_secs(10), serve_one(incoming, id, dir, &offer.secret)).await {
                Ok(Ok(Some(joined))) => return Ok(joined),
                Ok(Ok(None)) => {
                    wrong += 1;
                    ensure!(wrong < MAX_WRONG, "too many wrong codes; pairing stopped");
                }
                _ => {}
            }
        }
        bail!("pairing endpoint closed")
    };
    let joined = timeout(wait, accept).await.context("timed out waiting for the other device")??;
    endpoint.close(0u32.into(), b"paired");
    Ok(joined)
}

/// `Some` if this client knew the secret and is now paired; `None` for a wrong secret.
async fn serve_one(incoming: quinn::Incoming, id: &Identity, dir: &Path, secret: &str) -> Result<Option<Joined>> {
    let conn = incoming.await?;
    let fingerprint = tls::peer_fingerprint(&conn).context("client sent no certificate")?;
    let (mut tx, mut rx) = conn.accept_bi().await?;
    let request: JoinRequest = read_msg(&mut rx).await?;
    let joined = if net::secret_eq(&request.secret, secret) {
        let addr = conn.remote_address().ip().to_string();
        let name = store(dir, id, &request.name, &fingerprint, Some(addr))?;
        Some(Joined { name, fingerprint })
    } else {
        None
    };
    write_msg(&mut tx, &JoinReply { ok: joined.is_some() }).await?;
    finish(&mut tx).await?;
    Ok(joined)
}

/// Pair with the device that made `offer`. Returns the name it is stored under.
pub async fn join(id: &Identity, dir: &Path, offer: &Offer, own_name: &str) -> Result<String> {
    let addr = net::resolve(&offer.addr, PAIR_PORT).await?;
    join_at(id, dir, addr, offer, own_name).await
}

/// [`join`] to an explicit socket address.
async fn join_at(id: &Identity, dir: &Path, addr: SocketAddr, offer: &Offer, own_name: &str) -> Result<String> {
    let conn = dial(id, &offer.fingerprint, addr, &[ALPN_PAIR]).await.with_context(|| {
        format!("cannot reach {} (is `qd pair` still running there, and is this the right code?)", offer.name)
    })?;
    let (mut tx, mut rx) = conn.open_bi().await?;
    write_msg(&mut tx, &JoinRequest { secret: offer.secret.clone(), name: own_name.to_string() }).await?;
    tx.finish()?;
    let reply: JoinReply = read_msg(&mut rx).await.context("no answer; was the code already used or expired?")?;
    ensure!(reply.ok, "{} refused the code (wrong, already used or expired)", offer.name);
    conn.close(0u32.into(), b"paired");
    store(dir, id, &offer.name, &offer.fingerprint, Some(offer.addr.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{device, Device};

    const FP: &str = "4318d27cbef3fbcde7f372b712ec80d5b7abd9c490d24714ce0a02c3db788d84";

    #[test]
    fn code_round_trips() {
        let offer = Offer::new("My Laptop!", FP, "100.64.0.9").unwrap();
        assert_eq!(offer.name, "my-laptop-");
        let again = Offer::parse(&offer.uri()).unwrap();
        assert_eq!(again, offer);
        assert_eq!(Offer::parse(&format!("  {}\n", offer.uri())).unwrap(), offer);
    }

    #[test]
    fn bad_codes_are_refused() {
        for bad in [
            "https://example.com",
            "quicdrop://pair?",
            "quicdrop://pair?n=a&f=zz&a=h&s=0123456789abcdef",
            &format!("quicdrop://pair?n=a&f={FP}&a=host&s=short"),
            &format!("quicdrop://pair?n=a&f={FP}&a=ho/st&s=0123456789abcdef"),
            &format!("quicdrop://pair?n=a b&f={FP}&a=host&s=0123456789abcdef"),
            &format!("quicdrop://pair?f={FP}&a=host&s=0123456789abcdef"),
        ] {
            assert!(Offer::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_stay_unique() {
        let mut peers = device().peers();
        peers.add("laptop", FP, None).unwrap();
        let other = "a".repeat(64);
        assert_eq!(unique_name(&peers, "laptop", &other), "laptop-2");
        assert_eq!(unique_name(&peers, "laptop", FP), "laptop", "re-pairing the same device keeps its name");
        assert_eq!(unique_name(&peers, "phone", &other), "phone");
    }

    async fn start_host(a: &Device, offer: &Offer) -> (SocketAddr, tokio::task::JoinHandle<Result<Joined>>) {
        let endpoint =
            Endpoint::server(tls::pair_server_config(&a.id).unwrap(), "127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = endpoint.local_addr().unwrap();
        let (id, path, offer) = (a.id.clone(), a.path().to_path_buf(), offer.clone());
        let wait = Duration::from_secs(20);
        (addr, tokio::spawn(async move { host_on(endpoint, &id, &path, &offer, wait).await }))
    }

    #[tokio::test]
    async fn two_devices_pair_with_a_code() {
        let (a, b) = (device(), device());
        let offer = Offer::new("alpha", &a.id.fingerprint, "127.0.0.1").unwrap();
        let (addr, host) = start_host(&a, &offer).await;

        let stored = join_at(&b.id, b.path(), addr, &Offer::parse(&offer.uri()).unwrap(), "beta").await.unwrap();
        assert_eq!(stored, "alpha");
        let joined = host.await.unwrap().unwrap();
        assert_eq!((joined.name.as_str(), joined.fingerprint.as_str()), ("beta", b.id.fingerprint.as_str()));

        let on_a = a.peers();
        let on_b = b.peers();
        assert_eq!(on_a.get("beta").unwrap().fingerprint, b.id.fingerprint);
        assert_eq!(on_a.get("beta").unwrap().addr.as_deref(), Some("127.0.0.1"));
        assert_eq!(on_b.get("alpha").unwrap().fingerprint, a.id.fingerprint);
    }

    #[tokio::test]
    async fn a_wrong_secret_pairs_nobody() {
        let (a, b) = (device(), device());
        let offer = Offer::new("alpha", &a.id.fingerprint, "127.0.0.1").unwrap();
        let (addr, host) = start_host(&a, &offer).await;

        let wrong = Offer { secret: "f".repeat(16), ..offer.clone() };
        let err = join_at(&b.id, b.path(), addr, &wrong, "beta").await.unwrap_err();
        assert!(err.to_string().contains("refused"), "{err}");
        assert!(a.peers().all().is_empty(), "nothing may be trusted yet");
        assert!(b.peers().all().is_empty());

        // The right code still works afterwards, once.
        join_at(&b.id, b.path(), addr, &offer, "beta").await.unwrap();
        host.await.unwrap().unwrap();
        let again = join_at(&b.id, b.path(), addr, &offer, "beta").await;
        assert!(again.is_err(), "the code is single-use");
    }

    #[tokio::test]
    async fn the_host_must_match_the_fingerprint_in_the_code() {
        let (a, b, impostor) = (device(), device(), device());
        let real = Offer::new("alpha", &a.id.fingerprint, "127.0.0.1").unwrap();
        // The code names `impostor`'s fingerprint, but `a` is the one listening.
        let (addr, _host) = start_host(&a, &real).await;
        let forged = Offer::new("alpha", &impostor.id.fingerprint, "127.0.0.1").unwrap();
        assert!(join_at(&b.id, b.path(), addr, &forged, "beta").await.is_err());
        assert!(b.peers().all().is_empty());
    }

    #[tokio::test]
    async fn the_host_gives_up_after_too_many_wrong_codes() {
        let (a, b) = (device(), device());
        let offer = Offer::new("alpha", &a.id.fingerprint, "127.0.0.1").unwrap();
        let (addr, host) = start_host(&a, &offer).await;
        let wrong = Offer { secret: "f".repeat(16), ..offer.clone() };
        for _ in 0..MAX_WRONG {
            let _ = join_at(&b.id, b.path(), addr, &wrong, "beta").await;
        }
        let err = host.await.unwrap().unwrap_err();
        assert!(err.to_string().contains("too many"), "{err}");
    }
}
