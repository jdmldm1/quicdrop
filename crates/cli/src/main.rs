mod args;
mod clipboard;
mod http;
mod outbox;
mod receive;
mod sendto;
mod share;
mod ui;
mod web;

use anyhow::{bail, Context, Result};
use args::{Cli, Cmd, DevicesCmd, PeerCmd, RelayCmd, SendtoAction};
use clap::Parser;
use quicdrop_core::{
    identity, mesh, net, pair, peers, relay, syncstate, Identity, Peers, DEFAULT_HTTP_PORT, PAIR_PORT,
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MIB: f64 = 1048576.0;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let cli = Cli::parse();
    let dir = &cli.config_dir.map_or_else(identity::default_dir, Ok)?;
    let id = &Identity::load_or_create(dir)?;

    match cli.cmd {
        Cmd::Id => println!("{}", id.fingerprint),
        Cmd::Status => status(dir, id)?,
        Cmd::Pair { code: Some(code), .. } => join(dir, id, &code).await?,
        Cmd::Pair { code: None, addr, minutes } => wait_for_pairing(dir, id, addr, minutes).await?,
        Cmd::Peer(cmd) => peer(cmd, dir, id)?,
        Cmd::Devices(cmd) => devices(cmd, dir, id)?,
        Cmd::Sync => sync(dir, id).await?,
        Cmd::Recv(args) => receive::run(dir, id, args).await?,
        Cmd::Link { host } => link(dir, host)?,
        Cmd::Send { peer, files, addr, parallel, pause } => {
            let result = send(dir, &peer, &files, addr, parallel).await;
            if pause {
                pause_window(result.is_ok());
            }
            result?
        }
        Cmd::Clip { peer, text } => clipboard::push(dir, id, &peer, text).await?,
        Cmd::Clipd { to } => clipboard::daemon(dir, id, to).await?,
        Cmd::Share { file, host, port, minutes, times, pause } => {
            let result = share(file, host, port, minutes, times).await;
            if pause && result.is_err() {
                pause_window(false);
            }
            result?
        }
        Cmd::Ui { out, port, no_open } => {
            let out = out.map_or_else(receive::default_out, Ok)?;
            ui::run(dir.clone(), id.clone(), out, port, !no_open).await?
        }
        Cmd::Relay(cmd) => relay(cmd, dir).await?,
        Cmd::Sendto { action: SendtoAction::Install } => {
            println!("Send to entries for {} device(s)", sendto::install(dir, id)?)
        }
        Cmd::Sendto { action: SendtoAction::Remove } => sendto::remove()?,
    }
    Ok(())
}

// ---------------------------------------------------------------- helpers

/// "a, b, c" for everyone currently paired.
fn paired(dir: &Path, id: &Identity) -> Result<String> {
    let peers = Peers::load(dir, &id.fingerprint)?;
    let names: Vec<_> = peers.all().into_iter().map(|(name, _)| name).collect();
    Ok(if names.is_empty() { "(nobody yet)".into() } else { names.join(", ") })
}

/// The address other devices should use for this one: Tailscale if present, else the LAN address.
fn default_host() -> Option<String> {
    net::local_addrs().into_iter().next()
}

/// Print `text` as a QR code the terminal can show (inverted, for the usual dark terminal).
fn print_qr(text: &str) {
    use qrcode::{render::unicode::Dense1x2, QrCode};
    match QrCode::new(text.as_bytes()) {
        Ok(code) => {
            let mut image = code.render::<Dense1x2>();
            println!("{}", image.dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).quiet_zone(true).build());
        }
        Err(e) => eprintln!("(cannot draw a QR code: {e})"),
    }
}

/// For the "Send to" menu: keep the console window long enough to read the result.
fn pause_window(ok: bool) {
    if ok {
        std::thread::sleep(Duration::from_secs(3));
    } else {
        eprintln!("\nPress Enter to close.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

// ---------------------------------------------------------------- pairing and devices

fn status(dir: &Path, id: &Identity) -> Result<()> {
    println!("device       {}", net::device_name());
    println!("fingerprint  {}", id.fingerprint);
    println!("config       {}", dir.display());
    println!("addresses    {}", net::local_addrs().join(", "));
    println!("device sync  {}", syncstate::describe(&syncstate::read(dir), syncstate::now()));
    if let Some(file) = peers::devices_file(dir)? {
        println!("devices file {} (imported into the shared list)", file.display());
    }
    let peers = Peers::load(dir, &id.fingerprint)?;
    if peers.all().is_empty() {
        println!("paired with  (nobody yet; try `qd pair`)");
    } else {
        println!("paired with");
    }
    for (name, p) in peers.all() {
        println!("  {name:<14} {:<22} {}", p.addresses().join(","), &p.fingerprint[..12]);
    }
    Ok(())
}

/// `qd pair <code>`: pair with the device that showed the code.
async fn join(dir: &Path, id: &Identity, code: &str) -> Result<()> {
    let offer = pair::Offer::parse(code)?;
    let name = pair::join(id, dir, &offer, &net::device_name()).await?;
    println!("paired with {name}. Both devices now trust each other: `qd send {name} <files>`");
    share_list(dir, id).await;
    Ok(())
}

/// `qd pair`: show a code and wait for another device to use it.
async fn wait_for_pairing(dir: &Path, id: &Identity, addr: Option<String>, minutes: u64) -> Result<()> {
    let addr =
        addr.or_else(default_host).context("cannot find this device's network address; pass --addr <ip or name>")?;
    let offer = pair::Offer::new(&net::device_name(), &id.fingerprint, &addr)?;
    print_qr(&offer.uri());
    println!("On the other device run:\n\n    qd pair '{}'\n", offer.uri());
    println!("Waiting up to {minutes} min for it (UDP {PAIR_PORT}). This code works once.");
    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PAIR_PORT);
    let pair::Joined { name, fingerprint } =
        pair::host(id, dir, bind, &offer, Duration::from_secs(minutes * 60)).await?;
    println!(
        "paired with {name} ({}…). Both devices now trust each other: `qd send {name} <files>`",
        &fingerprint[..12]
    );
    share_list(dir, id).await;
    Ok(())
}

/// Right after pairing, swap device lists so the new device learns the rest of the mesh at once
/// (and the mesh learns about it as the other devices' next sync reaches this one).
async fn share_list(dir: &Path, id: &Identity) {
    match mesh::sync_once(id, dir, &|line| println!("{line}")).await {
        Ok(round) => println!(
            "device list shared with {} of {} paired device(s); it reaches the others within about 30 seconds",
            round.reached, round.total
        ),
        Err(e) => println!("(could not share the device list yet: {e:#}; a running `qd recv` will retry)"),
    }
}

fn peer(cmd: PeerCmd, dir: &Path, id: &Identity) -> Result<()> {
    let mut peers = Peers::load(dir, &id.fingerprint)?;
    match cmd {
        PeerCmd::Add { name, fingerprint, addr } => {
            peers.add(&name, &fingerprint, addr)?;
            peers.save()?;
            println!("paired with {name}");
        }
        PeerCmd::List => {
            for (name, p) in peers.all() {
                println!("{name}\t{}\t{}", p.addresses().join(","), p.fingerprint);
            }
        }
        PeerCmd::Rm { name } => {
            if !peers.remove(&name) {
                bail!("no paired device named {name}");
            }
            peers.save()?;
            println!("removed {name}; the removal reaches the other devices at their next sync");
        }
    }
    Ok(())
}

fn devices(cmd: DevicesCmd, dir: &Path, id: &Identity) -> Result<()> {
    match cmd {
        DevicesCmd::Set { file } => {
            peers::set_devices_file(dir, Some(file))?;
            println!("paired with: {}", paired(dir, id)?);
        }
        DevicesCmd::Show => match peers::devices_file(dir)? {
            Some(file) => println!("{}", file.display()),
            None => println!("(none; use `qd devices set <devices.txt>`)"),
        },
        DevicesCmd::Unset => peers::set_devices_file(dir, None)?,
    }
    Ok(())
}

/// One device-list sync round, now.
async fn sync(dir: &Path, id: &Identity) -> Result<()> {
    let before = Peers::load(dir, &id.fingerprint)?.trust_map();
    let round = mesh::sync_once(id, dir, &|line| println!("{line}")).await?;
    let after = Peers::load(dir, &id.fingerprint)?.trust_map();
    // Anything gained is now trusted to send files here, so say so loudly.
    for (fp, name) in after.iter().filter(|(fp, _)| !before.contains_key(*fp)) {
        println!("+ now trusting {name} ({}…)", &fp[..12]);
    }
    for (fp, name) in before.iter().filter(|(fp, _)| !after.contains_key(*fp)) {
        println!("- no longer trusting {name} ({}…)", &fp[..12]);
    }
    println!("reached {} of {} paired device(s); paired with: {}", round.reached, round.total, paired(dir, id)?);
    Ok(())
}

// ---------------------------------------------------------------- sending and links

async fn send(dir: &Path, peer: &str, files: &[PathBuf], addr: Option<String>, parallel: usize) -> Result<()> {
    let node = quicdrop_api::Node::open(dir)?;
    let started = Instant::now();
    let done = node
        .send(peer, files, addr.as_deref(), parallel, |p| {
            let (sent, total) = (p.sent as f64, p.total as f64);
            let percent = sent * 100.0 / total.max(1.0);
            eprint!("\r{} file(s): {percent:>5.1}%  {:>8.1} / {:.1} MiB   ", p.files, sent / MIB, total / MIB);
        })
        .await?;
    let (mib, secs) = (done.total as f64 / MIB, started.elapsed().as_secs_f64().max(0.001));
    eprintln!("\r{} file(s) sent: {mib:.1} MiB in {secs:.1}s ({:.1} MiB/s)            ", done.files, mib / secs);
    Ok(())
}

/// The upload page's address, with its secret.
fn link(dir: &Path, host: Option<String>) -> Result<()> {
    let token = net::web_token(dir)?;
    let host =
        host.or_else(default_host).context("cannot find this device's network address; pass --host <ip or name>")?;
    let url = format!("http://{}:{DEFAULT_HTTP_PORT}/#t={token}", http::url_host(&host));
    print_qr(&url);
    println!("{url}\n\nAnyone with this link can upload here; it is the page's password. Open it only on a network you trust.");
    Ok(())
}

/// A one-off download link for `file`.
async fn share(file: PathBuf, host: Option<String>, port: u16, minutes: u64, times: i64) -> Result<()> {
    let share = share::Share::new(file, times)?;
    let host = host
        .or_else(net::lan_ip)
        .or_else(net::tailscale_ip)
        .context("cannot find this device's network address; pass --host <ip or name>")?;
    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    let url = share.url(&host, port);
    share::run(share, bind, minutes, || {
        print_qr(&url);
        println!(
            "{url}\n\nAnyone on this network with that link can download the file {times} time(s) \
             in the next {minutes} minutes (Ctrl+C stops it sooner)."
        );
    })
    .await
}

// ---------------------------------------------------------------- relay

async fn relay(cmd: RelayCmd, dir: &Path) -> Result<()> {
    match cmd {
        RelayCmd::Serve { bind, secret, ports } => serve_relay(bind, secret, &ports).await?,
        RelayCmd::Use { server, secret } => {
            relay::save(dir, Some(&relay::Config { server: server.clone(), secret }))?;
            println!("using relay {server}. A running `qd recv` registers within about 20 seconds; check with `qd relay status`.");
        }
        RelayCmd::Off => {
            relay::save(dir, None)?;
            println!("not using a relay any more (restart `qd recv` to stop its keepalive)");
        }
        RelayCmd::Status => match relay::load(dir) {
            None => println!("no relay configured"),
            Some(config) => {
                let addr = relay::advertised(dir);
                println!("relay {}", config.server);
                println!("reachable at {}", addr.as_deref().unwrap_or("(not registered yet: is `qd recv` running?)"));
            }
        },
    }
    Ok(())
}

async fn serve_relay(bind: SocketAddr, secret: Option<String>, ports: &str) -> Result<()> {
    let (first, last) = ports.split_once('-').context("--ports must look like 20000-20099")?;
    let first: u16 = first.trim().parse().context("bad first port")?;
    let last: u16 = last.trim().parse().context("bad last port")?;
    let control = bind.port();
    let secret = match secret {
        Some(secret) => secret,
        None => {
            let secret = net::random_hex(16)?;
            println!("new relay secret (give it to every device with `qd relay use <host>:{control} --secret ...`):");
            println!("\n    {secret}\n");
            secret
        }
    };
    println!("open UDP {control} and {first}-{last} in the firewall / port-forward them to this machine");
    relay::serve(bind, secret, first..last.saturating_add(1), |line| println!("{line}")).await
}
