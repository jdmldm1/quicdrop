//! Connecting to a paired device, over whichever of its addresses answers first.

use crate::{net, tls, Identity, Peer, DEFAULT_PORT};
use anyhow::{anyhow, ensure, Context, Result};
use quinn::{Connection, Endpoint};
use std::{future::Future, net::SocketAddr, time::Duration};
use tokio::{task::JoinSet, time::timeout};

/// Protocols to offer, such as [`crate::ALPNS`].
pub type Alpns = &'static [&'static [u8]];

/// How long to wait for one address before also trying the next one.
const STAGGER: Duration = Duration::from_millis(400);
/// How long one address gets to answer.
const ATTEMPT: Duration = Duration::from_secs(8);

/// Open a connection to `addr`; fails unless it presents `fingerprint`.
pub(crate) async fn dial(id: &Identity, fingerprint: &str, addr: SocketAddr, alpns: Alpns) -> Result<Connection> {
    let bind = if addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let mut endpoint = Endpoint::client(bind.parse()?)?;
    endpoint.set_default_client_config(tls::client_config(id, fingerprint, alpns)?);
    Ok(endpoint.connect(addr, "quickdrop")?.await?)
}

/// [`dial`] a paired device's receiver.
pub async fn connect(id: &Identity, fingerprint: &str, addr: SocketAddr, alpns: Alpns) -> Result<Connection> {
    dial(id, fingerprint, addr, alpns)
        .await
        .context("connecting (is the peer running `qd recv`, and paired with this device?)")
}

/// Connect to a paired device, trying each of its addresses (or just `addr`, if given).
///
/// A device that moves between networks (home wifi, a phone's hotspot, a tailnet) leaves old addresses
/// behind, and each of those takes a whole timeout to give up on. So the addresses are not tried one after
/// the other: the best one starts at once, the next a moment later, and so on, and whichever connects first
/// wins (the others are dropped). A good address is never slowed down; a dead one costs nothing.
pub async fn connect_peer(id: &Identity, peer: &Peer, addr: Option<&str>, alpns: Alpns) -> Result<Connection> {
    let addrs = addr.map_or_else(|| peer.addresses_live(), |a| vec![a.to_string()]);
    ensure!(!addrs.is_empty(), "no address known for this device; pass one explicitly");
    race(addrs, STAGGER, |addr| {
        let (id, fingerprint) = (id.clone(), peer.fingerprint.clone());
        async move { connect(&id, &fingerprint, net::resolve(&addr, DEFAULT_PORT).await?, alpns).await }
    })
    .await
}

/// Start `attempt` for each address, `stagger` apart, and return the first success; if all fail, the last error.
async fn race<T, F, Fut>(addrs: Vec<String>, stagger: Duration, attempt: F) -> Result<T>
where
    T: Send + 'static,
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<T>> + Send + 'static,
{
    let mut tasks = JoinSet::new();
    for (i, addr) in addrs.into_iter().enumerate() {
        let run = attempt(addr.clone());
        tasks.spawn(async move {
            tokio::time::sleep(stagger * i as u32).await;
            match timeout(ATTEMPT, run).await {
                Ok(result) => result.context(addr),
                Err(_) => Err(anyhow!("{addr}: timed out")),
            }
        });
    }
    let mut last = anyhow!("no address");
    while let Some(done) = tasks.join_next().await {
        match done {
            Ok(Ok(v)) => return Ok(v), // dropping `tasks` stops the attempts still running
            Ok(Err(e)) => last = e,
            Err(e) => last = anyhow!("connect attempt failed: {e}"),
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_first_address_to_answer_wins_and_a_dead_one_costs_nothing() {
        let started = std::time::Instant::now();
        let got = race(vec!["dead".into(), "alive".into()], Duration::from_millis(50), |a| async move {
            if a == "dead" {
                tokio::time::sleep(Duration::from_secs(60)).await; // never answers within the test
            }
            Ok(a)
        })
        .await
        .unwrap();
        assert_eq!(got, "alive");
        assert!(started.elapsed() < Duration::from_secs(2), "waited for the dead address");

        let unreachable = |a| async move { Err::<String, _>(anyhow!("no route to {a}")) };
        let err = race(vec!["a".into(), "b".into()], Duration::from_millis(1), unreachable).await.unwrap_err();
        assert!(format!("{err:#}").contains("no route"), "{err:#}");
    }
}
