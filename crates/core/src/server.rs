//! The receiver: accepts connections from paired devices and hands each to the protocol it asked for.
//! While it runs it also keeps the device list in sync, this device findable, and its relay informed.

use crate::{app, clip, discover, mesh, peers, relay, tls, tls::Trust, transfer, Identity, Peers};
use crate::{ALPN_APP, ALPN_CLIP, ALPN_MESH};
use anyhow::{Context, Result};
use quinn::{Connection, Endpoint, EndpointConfig, Incoming, TokioRuntime};
use std::{
    net::{SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::task::JoinSet;

pub type Log = Arc<dyn Fn(String) + Send + Sync>;

/// What every connection handler needs.
pub(crate) struct Ctx {
    /// This device's config folder.
    pub dir: PathBuf,
    /// This device's fingerprint.
    pub own: String,
    /// Where received files go.
    pub out: PathBuf,
    pub trust: Trust,
    pub log: Log,
}

/// Receive from paired devices into `out` until the endpoint closes. The device list in `dir` is re-read
/// while running, so pairing or removing a device takes effect without a restart.
pub async fn serve(
    id: &Identity,
    dir: &Path,
    bind: SocketAddr,
    out: PathBuf,
    log: impl Fn(String) + Send + Sync + 'static,
) -> Result<()> {
    let own = id.fingerprint.clone();
    let trust: Trust = Arc::new(RwLock::new(Peers::load(dir, &own)?.trust_map()));
    let log: Log = Arc::new(log);

    let socket = UdpSocket::bind(bind).with_context(|| format!("cannot listen on {bind}"))?;
    // The relay keepalive must leave from the receiver's own port, so it shares the socket.
    let relay_socket = socket.try_clone()?;
    let config = tls::server_config(id, trust.clone())?;
    let endpoint = Endpoint::new(EndpointConfig::default(), Some(config), socket, Arc::new(TokioRuntime))?;

    if peers::discovery(dir)? {
        discover::start(&own, endpoint.local_addr()?.port());
    } else {
        log("local-network discovery is off (settings.json)".into());
    }
    let ctx = Arc::new(Ctx { dir: dir.to_path_buf(), own, out, trust, log });

    let mut background = JoinSet::new(); // stopped when this function ends or is cancelled
    background.spawn(relay::keepalive(ctx.clone(), relay_socket));
    background.spawn(reload_peers(ctx.clone()));
    background.spawn(mesh::sync_loop(id.clone(), ctx.clone()));
    accept(endpoint, ctx).await
}

/// The accept loop of [`serve`].
pub(crate) async fn accept(endpoint: Endpoint, ctx: Arc<Ctx>) -> Result<()> {
    tokio::fs::create_dir_all(&ctx.out).await?;
    let paired = ctx.trust.read().unwrap().len();
    (ctx.log)(format!("listening on {} -> {} ({paired} paired devices)", endpoint.local_addr()?, ctx.out.display()));
    while let Some(incoming) = endpoint.accept().await {
        tokio::spawn(handle(incoming, ctx.clone()));
    }
    Ok(())
}

/// Every 2 seconds, apply changes to the device list to new connections.
async fn reload_peers(ctx: Arc<Ctx>) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tick.tick().await;
        // Keep the old list if the file is mid-write or briefly unreadable.
        let Ok(peers) = Peers::load(&ctx.dir, &ctx.own) else { continue };
        let latest = peers.trust_map();
        if *ctx.trust.read().unwrap() != latest {
            (ctx.log)(format!("device list reloaded ({} paired devices)", latest.len()));
            *ctx.trust.write().unwrap() = latest;
        }
    }
}

async fn handle(incoming: Incoming, ctx: Arc<Ctx>) {
    let log = &ctx.log;
    let conn = match incoming.await {
        Ok(conn) => conn,
        Err(e) => return log(format!("rejected connection: {e}")),
    };
    let known = tls::peer_fingerprint(&conn).and_then(|fp| ctx.trust.read().unwrap().get(&fp).cloned());
    let who = known.unwrap_or_else(|| "unknown".into());

    match tls::protocol(&conn).as_deref() {
        Some(ALPN_MESH) => match mesh::serve_conn(conn, &ctx.dir, &ctx.own).await {
            Ok(0) => {}
            Ok(n) => log(format!("device list: {n} update(s) from {who}")),
            Err(e) => log(format!("device list exchange with {who} failed: {e:#}")),
        },
        Some(ALPN_CLIP) => match clip::serve_conn(conn).await {
            Ok(text) => log(clip::log_line(&who, &text)),
            Err(e) => log(format!("clipboard from {who} failed: {e:#}")),
        },
        Some(ALPN_APP) => match app::serve_conn(conn, &ctx.dir).await {
            Ok(None) => {}
            Ok(Some(version)) => log(format!("sent app version {version} to {who}")),
            Err(e) => log(format!("app update for {who} failed: {e:#}")),
        },
        _ => receive_files(conn, who, &ctx).await,
    }
}

/// One stream per file, several at once.
async fn receive_files(conn: Connection, who: String, ctx: &Arc<Ctx>) {
    let version = tls::protocol_version(&conn);
    (ctx.log)(format!("{who} connected (protocol v{version})"));
    while let Ok((tx, rx)) = conn.accept_bi().await {
        let (ctx, who) = (ctx.clone(), who.clone());
        tokio::spawn(async move {
            (ctx.log)(match transfer::receive_file(&ctx.out, version, tx, rx).await {
                Ok(path) => format!("received {} from {who}", path.display()),
                Err(e) => format!("transfer from {who} failed: {e:#}"),
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{device, free_addr};

    #[tokio::test]
    async fn stopping_the_receiver_frees_its_port_for_the_next_one() {
        let (hub, addr) = (device(), free_addr());
        let server = hub.serve(addr, |_| {}).await;
        assert!(UdpSocket::bind(addr).is_err(), "the receiver holds the port");
        server.abort();
        tokio::time::sleep(Duration::from_millis(400)).await;
        UdpSocket::bind(addr).expect("the port is free again");
    }
}
