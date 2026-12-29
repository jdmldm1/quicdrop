//! A relay for devices that cannot reach each other directly (different networks, no Tailscale).
//!
//! The relay only forwards UDP packets; QuicDrop's encryption and certificate pinning run end to end
//! between the two devices, so the relay sees nothing but ciphertext and cannot impersonate anyone.
//!
//! How it works. A device that has a relay configured (`relay.json`: server and shared secret)
//! asks the relay for a public UDP port of its own (`ALLOC`), then keeps telling the relay where it
//! currently is (`KEEP`, sent from the very socket the receiver listens on, so the NAT mapping is the
//! right one). It announces `relay-host:port` as one more address in the device list, which every
//! other device tries after the direct ones. Packets arriving on that port are passed to the device;
//! its replies go back to whoever last sent to the port (one peer at a time per device).
//!
//! The shared secret only stops strangers from using your relay; it is not what protects the traffic.

use crate::{identity::is_fingerprint, net, server::Ctx, RELAY_PORT};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::SocketAddr,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, time::timeout};

const MAGIC: &str = "QDR1";
/// Forget the peer that last sent to an allocated port after this long without traffic.
const IDLE: Duration = Duration::from_secs(120);
const MAX_ALLOCATIONS: usize = 256;

/// Where this device's relay is, if it uses one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Config {
    /// `host:port` of the relay's control port.
    pub server: String,
    pub secret: String,
}

fn config_path(dir: &Path) -> PathBuf {
    dir.join("relay.json")
}

pub fn load(dir: &Path) -> Option<Config> {
    serde_json::from_slice(&std::fs::read(config_path(dir)).ok()?).ok()
}

pub fn save(dir: &Path, config: Option<&Config>) -> Result<()> {
    let path = config_path(dir);
    match config {
        Some(c) => {
            let printable = c.secret.chars().all(|ch| ch.is_ascii_graphic());
            ensure!(c.secret.len() >= 8 && printable, "the relay secret must be at least 8 printable characters");
            ensure!(c.server.contains(':'), "the relay address must be host:port");
            std::fs::write(&path, serde_json::to_vec(c)?)?;
        }
        None => {
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(state_path(dir));
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct State {
    /// `host:port` that other devices use to reach this one through the relay.
    addr: String,
}

fn state_path(dir: &Path) -> PathBuf {
    dir.join("relay-state.json")
}

/// The address other devices can use to reach this one through the relay, once it has been allocated.
pub fn advertised(dir: &Path) -> Option<String> {
    load(dir)?;
    let state: State = serde_json::from_slice(&std::fs::read(state_path(dir)).ok()?).ok()?;
    Some(state.addr)
}

// ------------------------------------------------------------------ the device side

/// Ask the relay for this device's port. Uses a throwaway socket: the answer must not land on the QUIC socket.
async fn allocate(config: &Config, fingerprint: &str) -> Result<String> {
    let server = net::resolve(&config.server, RELAY_PORT).await?;
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.send_to(format!("{MAGIC} ALLOC {} {fingerprint}", config.secret).as_bytes(), server).await?;
    let mut buf = [0u8; 256];
    let (n, _) =
        timeout(Duration::from_secs(4), socket.recv_from(&mut buf)).await.context("the relay did not answer")??;
    let reply = String::from_utf8_lossy(&buf[..n]);
    let port = reply.strip_prefix(&format!("{MAGIC} PORT ")).and_then(|p| p.trim().parse::<u16>().ok());
    let port = port.with_context(|| format!("the relay refused: {reply}"))?;
    let host = config.server.rsplit_once(':').map_or(config.server.as_str(), |(h, _)| h);
    Ok(format!("{host}:{port}"))
}

/// Keep this device registered with its relay for as long as the receiver runs. `socket` is a clone of
/// the receiver's own UDP socket, so the relay learns the right outside address.
pub(crate) async fn keepalive(ctx: Arc<Ctx>, socket: std::net::UdpSocket) {
    let mut tick = tokio::time::interval(Duration::from_secs(20));
    let mut last_addr = String::new();
    loop {
        tick.tick().await;
        let Some(config) = load(&ctx.dir) else {
            last_addr.clear();
            continue;
        };
        let addr = match allocate(&config, &ctx.own).await {
            Ok(addr) => addr,
            Err(e) => {
                (ctx.log)(format!("relay: {e:#}"));
                continue;
            }
        };
        if addr != last_addr {
            let state = serde_json::to_vec(&State { addr: addr.clone() }).unwrap_or_default();
            let _ = std::fs::write(state_path(&ctx.dir), state);
            (ctx.log)(format!("relay: reachable through {addr}"));
            last_addr = addr;
        }
        if let Ok(server) = net::resolve(&config.server, RELAY_PORT).await {
            let _ = socket.send_to(format!("{MAGIC} KEEP {} {}", config.secret, ctx.own).as_bytes(), server);
        }
    }
}

// ------------------------------------------------------------------ the relay itself

/// Where a device is right now (as seen from outside its NAT), once it has said so.
type Owner = Arc<Mutex<Option<SocketAddr>>>;

struct Allocation {
    port: u16,
    owner: Owner,
}

/// Run a relay: control messages on `bind`, one public UDP port per device from `ports`.
pub async fn serve(bind: SocketAddr, secret: String, ports: Range<u16>, log: impl Fn(String)) -> Result<()> {
    let control = UdpSocket::bind(bind).await.with_context(|| format!("cannot listen on {bind}"))?;
    let last = ports.end.saturating_sub(1);
    log(format!("relay listening on {}; public ports {}-{last}", control.local_addr()?, ports.start));
    let mut allocations: HashMap<String, Allocation> = HashMap::new();
    let mut buf = [0u8; 512];
    loop {
        let (n, from) = control.recv_from(&mut buf).await?;
        let text = String::from_utf8_lossy(&buf[..n]);
        let parts: Vec<&str> = text.split_whitespace().collect();
        let [magic, verb, given, fp] = parts[..] else { continue };
        if magic != MAGIC || !net::secret_eq(given, &secret) || !is_fingerprint(fp) {
            continue;
        }
        match verb {
            "ALLOC" => {
                let port = match allocations.get(fp) {
                    Some(a) => a.port,
                    None => match open_port(&ports, fp, allocations.len()).await {
                        Ok((socket, port)) => {
                            let owner = Owner::default();
                            tokio::spawn(forward(socket, owner.clone()));
                            allocations.insert(fp.to_string(), Allocation { port, owner });
                            log(format!("relay: {}… got port {port}", &fp[..12]));
                            port
                        }
                        Err(e) => {
                            log(format!("relay: cannot allocate for {}…: {e:#}", &fp[..12]));
                            continue;
                        }
                    },
                };
                let _ = control.send_to(format!("{MAGIC} PORT {port}").as_bytes(), from).await;
            }
            "KEEP" => {
                if let Some(a) = allocations.get(fp) {
                    *a.owner.lock().unwrap() = Some(from);
                }
            }
            _ => {}
        }
    }
}

/// Bind a free public port for the device with fingerprint `fp`; `taken` ports are in use already.
async fn open_port(ports: &Range<u16>, fp: &str, taken: usize) -> Result<(UdpSocket, u16)> {
    ensure!(taken < MAX_ALLOCATIONS, "the relay is full");
    let span = ports.len();
    ensure!(span > 0, "no public ports configured");
    // Start at a spot derived from the fingerprint so a device tends to get the same port back after a restart.
    let start = fp.bytes().take(8).fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize)) % span;
    for i in 0..span {
        let port = ports.start + ((start + i) % span) as u16;
        if let Ok(socket) = UdpSocket::bind(("0.0.0.0", port)).await {
            return Ok((socket, port));
        }
    }
    bail!("no free public port")
}

/// Pass packets between the device that owns this port and whoever is talking to it.
async fn forward(socket: UdpSocket, owner: Owner) {
    let mut client: Option<(SocketAddr, Instant)> = None;
    let mut buf = vec![0u8; 2048];
    loop {
        let Ok((n, from)) = socket.recv_from(&mut buf).await else { return };
        let device = *owner.lock().unwrap();
        if Some(from) == device {
            if let Some((peer, seen)) = client {
                if seen.elapsed() < IDLE {
                    let _ = socket.send_to(&buf[..n], peer).await;
                }
            }
        } else if let Some(device) = device {
            client = Some((from, Instant::now()));
            let _ = socket.send_to(&buf[..n], device).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        clip,
        testing::{device, eventually, free_addr},
    };

    #[tokio::test]
    async fn a_device_behind_the_relay_is_reachable_through_its_public_port() {
        // The relay.
        let control = free_addr();
        let ports = 47100..47140;
        let relay = tokio::spawn(serve(control, "s3cret-s3cret".into(), ports, |_| {}));
        tokio::time::sleep(Duration::from_millis(200)).await;

        // The device, configured to use it, receiving normally.
        let (dev, friend) = (device(), device());
        save(dev.path(), Some(&Config { server: control.to_string(), secret: "s3cret-s3cret".into() })).unwrap();
        dev.trust("friend", &friend, None);
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = lines.clone();
        let server = dev.serve(free_addr(), move |line| sink.lock().unwrap().push(line)).await;

        // It gets a public port and announces it.
        let addr = eventually(|| advertised(dev.path())).await.expect("the device announced its relay address");
        assert!(addr.starts_with("127.0.0.1:471"), "{addr}");
        tokio::time::sleep(Duration::from_millis(300)).await; // the first KEEP

        // Someone who can only reach the relay's port reaches the device, end to end.
        clip::push(&friend.id, &dev.as_peer(addr), "through the relay").await.unwrap();
        let text = eventually(|| lines.lock().unwrap().iter().find_map(|l| clip::parse_log(l))).await;
        assert!(
            text.is_some_and(|(_, t)| t == "through the relay"),
            "the device received the text that came through the relay"
        );

        // Nobody without the secret can use the relay.
        let intruder = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        intruder.send_to(format!("{MAGIC} ALLOC wrong-secret {}", "c".repeat(64)).as_bytes(), control).await.unwrap();
        let mut buf = [0u8; 64];
        assert!(timeout(Duration::from_millis(400), intruder.recv_from(&mut buf)).await.is_err());
        server.abort();
        relay.abort();
    }
}
