mod clipboard;
mod outbox;
mod sendto;
mod share;
mod ui;
mod web;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use quicdrop_core::{identity, net, pair, peers, syncstate, transfer, Identity, Peers, DEFAULT_HTTP_PORT, DEFAULT_PORT, PAIR_PORT};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(name = "qd", about = "QuicDrop: fast device-to-device file transfer over QUIC", version)]
struct Cli {
    /// Config directory (default: the platform config dir / quicdrop)
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show this device's fingerprint (what other devices need to pair with you)
    Id,
    /// Show this device, who it is paired with, and whether the device list is syncing
    Status,
    /// Pair with another device: with no argument, show a QR code and wait; with a code, join it
    Pair {
        /// The `quicdrop://pair?...` link shown by `qd pair` on the other device
        code: Option<String>,
        /// Address to put in the code (default: this device's Tailscale address, else its LAN address)
        #[arg(long)]
        addr: Option<String>,
        /// How long to wait for the other device
        #[arg(long, default_value_t = 5)]
        minutes: u64,
    },
    /// Manage paired devices (changes spread to every other device)
    #[command(subcommand)]
    Peer(PeerCmd),
    /// Import devices from a devices.txt (optional: devices are normally shared by the mesh itself)
    #[command(subcommand)]
    Devices(DevicesCmd),
    /// Swap device lists with the other devices now (a running `qd recv` also does this every 30 seconds)
    Sync,
    /// Listen for files from paired devices
    Recv {
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        #[arg(long, default_value = "0.0.0.0")]
        bind: String,
        /// Where received files go (default: ~/quicdrop/received)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Also serve an upload web page here, e.g. 100.64.0.1:4456 (your Tailscale address) or 192.168.1.20:4456.
        /// Repeat to listen on more than one address (for example the Kubernetes bridge, for an SSO gateway)
        #[arg(long)]
        http: Vec<SocketAddr>,
        /// Let anyone on the network upload to the web page without the token from `qd link`
        #[arg(long, requires = "http")]
        no_web_token: bool,
        /// Require the token even from Tailscale addresses (by default a device on your tailnet may upload without it)
        #[arg(long, requires = "http")]
        no_trust_tailscale: bool,
        /// Trust a signed-in user passed by a reverse proxy (X-Forwarded-User/-Groups), but only from this
        /// network, e.g. the Kubernetes pod range 10.244.0.0/16 for the Keycloak gateway
        #[arg(long, requires = "http")]
        trust_proxy: Option<net::Cidr>,
        /// With --trust-proxy: the Keycloak group the user must be in (e.g. admins)
        #[arg(long, requires = "trust_proxy")]
        sso_group: Option<String>,
        /// Largest single file the web page accepts, in MiB
        #[arg(long, default_value_t = 20480, requires = "http")]
        max_upload_mib: u64,
        /// Send whatever is moved into <outbox>/<device>/ to that device (default folder: ~/quicdrop/outbox)
        #[arg(long)]
        outbox: Option<PathBuf>,
        /// Do not watch an outbox folder
        #[arg(long, conflicts_with = "outbox")]
        no_outbox: bool,
    },
    /// Show the web upload link (with its secret) as a QR code, to open on a phone
    Link {
        /// Host or address the link should use (default: this device's Tailscale address, else its LAN address)
        #[arg(long)]
        host: Option<String>,
    },
    /// Send files or whole folders to a paired device
    Send {
        peer: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Override the saved address (host or host:port)
        #[arg(long)]
        addr: Option<String>,
        /// How many files to send at the same time
        #[arg(long, default_value_t = 4)]
        parallel: usize,
        /// Keep the window open after sending (for the "Send to" menu): a few seconds on success, until Enter on failure
        #[arg(long)]
        pause: bool,
    },
    /// Send text (the clipboard, or what you type) to a paired device's clipboard
    Clip {
        peer: String,
        /// The text to send (default: what is on the clipboard now)
        text: Vec<String>,
    },
    /// Keep this desktop session's clipboard in step with other devices (run it in your own session)
    Clipd {
        /// Also send everything you copy to these devices (comma separated). Off by default: clipboards hold passwords.
        #[arg(long, value_delimiter = ',')]
        to: Vec<String>,
    },
    /// Make a one-off download link for a file, for a device that is not paired
    Share {
        file: PathBuf,
        /// Host or address the link should use (default: this device's LAN address, else its Tailscale address:
        /// whoever you share with is not paired, so they are far more likely to be on the same network than on your tailnet)
        #[arg(long)]
        host: Option<String>,
        #[arg(long, default_value_t = 4458)]
        port: u16,
        /// How long the link works
        #[arg(long, default_value_t = 30)]
        minutes: u64,
        /// How many downloads it allows
        #[arg(long, default_value_t = 1)]
        times: i64,
        /// Keep the window open if sharing fails (for the "Send to" menu), until Enter
        #[arg(long)]
        pause: bool,
    },
    /// Open a small window for sending by drag and drop (and for sending text)
    Ui {
        /// Where received files are (default: ~/quicdrop/received, the same as `qd recv`)
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value_t = 4459)]
        port: u16,
        /// Only print the address; do not open a window
        #[arg(long)]
        no_open: bool,
    },
    /// Reach devices on other networks through a relay (no Tailscale needed): run one, or use one
    #[command(subcommand)]
    Relay(RelayCmd),
    /// Add or remove "Send to" menu entries for your paired devices (right-click a file)
    Sendto {
        #[arg(value_enum, default_value = "install")]
        action: SendtoAction,
    },
}

#[derive(Subcommand)]
enum RelayCmd {
    /// Run a relay on a machine both sides can reach (a server with a public address, or a router port-forward)
    Serve {
        /// Control port, UDP
        #[arg(long, default_value = "0.0.0.0:4460")]
        bind: SocketAddr,
        /// Shared secret every device must know (default: the QD_RELAY_SECRET variable, else a new one is made and shown)
        #[arg(long, env = "QD_RELAY_SECRET")]
        secret: Option<String>,
        /// Public UDP ports handed out to devices, FROM-TO (open them all in the firewall)
        #[arg(long, default_value = "20000-20099")]
        ports: String,
    },
    /// Make this device reachable through a relay
    Use {
        /// host:port of the relay's control port
        server: String,
        #[arg(long, env = "QD_RELAY_SECRET")]
        secret: String,
    },
    /// Stop using a relay
    Off,
    /// Show whether this device uses a relay and the address others reach it on
    Status,
}

#[derive(Clone, clap::ValueEnum)]
enum SendtoAction {
    Install,
    Remove,
}

#[derive(Subcommand)]
enum PeerCmd {
    /// Pair with a device by name and fingerprint, optionally with its address
    Add { name: String, fingerprint: String, #[arg(long)] addr: Option<String> },
    List,
    /// Remove a device here and on every other device
    Rm { name: String },
}

#[derive(Subcommand)]
enum DevicesCmd {
    /// Import this devices file now, and again whenever it gains entries (it never removes devices)
    Set { file: PathBuf },
    Show,
    Unset,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let cli = Cli::parse();
    let dir = cli.config_dir.map_or_else(identity::default_dir, Ok)?;
    let id = Identity::load_or_create(&dir)?;

    match cli.cmd {
        Cmd::Id => println!("{}", id.fingerprint),
        Cmd::Status => status(&dir, &id)?,
        Cmd::Pair { code, addr, minutes } => pair_cmd(&dir, &id, code, addr, minutes).await?,
        Cmd::Peer(cmd) => peer(cmd, &dir, &id)?,
        Cmd::Devices(cmd) => devices(cmd, &dir, &id)?,
        Cmd::Sync => sync(&dir, &id).await?,
        Cmd::Recv { port, bind, out, http, no_web_token, no_trust_tailscale, trust_proxy, sso_group, max_upload_mib, outbox, no_outbox } => {
            let opts = web::Options { token: if no_web_token { None } else { Some(net::web_token(&dir)?) }, tailnet: !no_trust_tailscale, max_upload: max_upload_mib << 20, sso: trust_proxy.map(|from| web::Sso { from, group: sso_group }), apk: Some(dir.join("apk").join("quicdrop.apk")) };
            let outbox = if no_outbox { None } else { outbox.or_else(outbox::default_root) };
            recv(&dir, &id, &format!("{bind}:{port}"), out, http, opts, outbox).await?
        }
        Cmd::Link { host } => link(&dir, host)?,
        Cmd::Send { peer, files, addr, parallel, pause } => {
            let result = send(&dir, &peer, &files, addr, parallel).await;
            if pause {
                pause_window(result.is_ok());
            }
            result?
        }
        Cmd::Clip { peer, text } => clipboard::push(&dir, &id, &peer, text).await?,
        Cmd::Clipd { to } => clipboard::daemon(&dir, &id, to).await?,
        Cmd::Share { file, host, port, minutes, times, pause } => {
            let result = share_cmd(file, host, port, minutes, times).await;
            if pause && result.is_err() {
                pause_window(false);
            }
            result?
        }
        Cmd::Ui { out, port, no_open } => ui::run(dir.clone(), id.clone(), out.or_else(default_out).context("no home directory; pass --out")?, port, !no_open).await?,
        Cmd::Relay(cmd) => relay_cmd(cmd, &dir).await?,
        Cmd::Sendto { action } => match action {
            SendtoAction::Install => println!("Send to entries for {} device(s)", sendto::install(&dir, &id)?),
            SendtoAction::Remove => sendto::remove(&dir, &id)?,
        },
    }
    Ok(())
}

/// Where `qd recv` puts what it receives unless told otherwise.
fn default_out() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join("quicdrop/received"))
}

/// "a, b, c" for everyone currently paired.
fn paired(dir: &Path, id: &Identity) -> Result<String> {
    let names: Vec<_> = Peers::load(dir, &id.fingerprint)?.all().iter().map(|p| p.0.to_string()).collect();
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
        Ok(code) => println!("{}", code.render::<Dense1x2>().dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).quiet_zone(true).build()),
        Err(e) => eprintln!("(cannot draw a QR code: {e})"),
    }
}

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

async fn pair_cmd(dir: &Path, id: &Identity, code: Option<String>, addr: Option<String>, minutes: u64) -> Result<()> {
    if let Some(code) = code {
        let offer = pair::Offer::parse(&code)?;
        let name = pair::join(id, dir, &offer, &net::device_name()).await?;
        println!("paired with {name}. Both devices now trust each other: `qd send {name} <files>`");
        share_list(dir, id).await;
        return Ok(());
    }
    let addr = addr.or_else(default_host).context("cannot find this device's network address; pass --addr <ip or name>")?;
    let offer = pair::Offer::new(&net::device_name(), &id.fingerprint, &addr)?;
    print_qr(&offer.uri());
    println!("On the other device run:\n\n    qd pair '{}'\n", offer.uri());
    println!("Waiting up to {minutes} min for it (UDP {PAIR_PORT}). This code works once.");
    let joined = pair::host(id, dir, SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PAIR_PORT), &offer, Duration::from_secs(minutes * 60)).await?;
    println!("paired with {} ({}…). Both devices now trust each other: `qd send {} <files>`", joined.name, &joined.fingerprint[..12], joined.name);
    share_list(dir, id).await;
    Ok(())
}

/// Right after pairing, swap device lists so the new device learns the rest of the mesh at once
/// (and the mesh learns about it as the other devices' next sync reaches this one).
async fn share_list(dir: &Path, id: &Identity) {
    let log: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|msg| println!("{msg}"));
    match quicdrop_core::mesh::sync_once(id, dir, &log).await {
        Ok(round) => println!("device list shared with {} of {} paired device(s); it reaches the others within about 30 seconds", round.reached, round.total),
        Err(e) => println!("(could not share the device list yet: {e:#}; a running `qd recv` will retry)"),
    }
}

fn link(dir: &Path, host: Option<String>) -> Result<()> {
    let token = net::web_token(dir)?;
    let host = host.or_else(default_host).context("cannot find this device's network address; pass --host <ip or name>")?;
    let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host };
    let url = format!("http://{host}:{DEFAULT_HTTP_PORT}/#t={token}");
    print_qr(&url);
    println!("{url}\n\nAnyone with this link can upload here; it is the page's password. Open it only on a network you trust.");
    Ok(())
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
    let log: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|msg| println!("{msg}"));
    let round = quicdrop_core::mesh::sync_once(id, dir, &log).await?;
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

async fn recv(dir: &Path, id: &Identity, addr: &str, out: Option<PathBuf>, http: Vec<SocketAddr>, opts: web::Options, outbox: Option<PathBuf>) -> Result<()> {
    if Peers::load(dir, &id.fingerprint)?.all().is_empty() {
        bail!("no paired devices; run `qd pair`, `qd devices set devices.txt` or `qd peer add`");
    }
    let out = match out {
        Some(out) => out,
        None => default_out().context("no home directory; pass --out")?,
    };
    let web = async {
        let mut pages = tokio::task::JoinSet::new();
        for addr in http {
            pages.spawn(web::serve(addr, out.clone(), opts.clone(), |msg| println!("{msg}")));
        }
        match pages.join_next().await {
            Some(done) => done?,
            None => std::future::pending().await,
        }
    };
    // Text pushed by other devices goes to the inbox that `qd clipd` (in your desktop session) applies.
    let inbox_dir = dir.to_path_buf();
    let log = move |msg: String| match quicdrop_core::clip::parse_log(&msg) {
        Some((who, text)) => match clipboard::deliver(&inbox_dir, &who, &text) {
            Ok(()) => println!("clipboard from {who} ({} characters)", text.chars().count()),
            Err(e) => println!("clipboard from {who} could not be saved: {e:#}"),
        },
        None => println!("{msg}"),
    };
    let drop_folders = async {
        match outbox {
            Some(root) => {
                println!("outbox: move files into {}/<device>/ to send them", root.display());
                outbox::watch(dir.to_path_buf(), id.clone(), root, |msg| println!("{msg}")).await
            }
            None => std::future::pending().await,
        }
    };
    // Keep the right-click "Send to" entries in step with the device list (a no-op where unsupported).
    let menus = async {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            let _ = sendto::install(dir, id);
        }
    };
    tokio::select! {
        served = transfer::serve_mesh(id, dir, addr.parse().context("bad --bind/--port")?, out.clone(), log) => served,
        served = web => served,
        _ = drop_folders => Ok(()),
        _ = menus => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

async fn send(dir: &Path, peer: &str, files: &[PathBuf], addr: Option<String>, parallel: usize) -> Result<()> {
    let node = quicdrop_api::Node::open(dir)?;
    let started = Instant::now();
    let done = node
        .send(peer, files, addr.as_deref(), parallel, |p| {
            eprint!("\r{} file(s): {:>5.1}%  {:>8.1} / {:.1} MiB   ", p.files, p.sent as f64 * 100.0 / p.total.max(1) as f64, p.sent as f64 / 1048576.0, p.total as f64 / 1048576.0);
        })
        .await?;
    let (mib, secs) = (done.total as f64 / 1048576.0, started.elapsed().as_secs_f64().max(0.001));
    eprintln!("\r{} file(s) sent: {mib:.1} MiB in {secs:.1}s ({:.1} MiB/s)            ", done.files, mib / secs);
    Ok(())
}

async fn share_cmd(file: PathBuf, host: Option<String>, port: u16, minutes: u64, times: i64) -> Result<()> {
    let share = share::Share::new(file, times)?;
    let host = host.or_else(|| net::lan_ip().or_else(net::tailscale_ip)).context("cannot find this device's network address; pass --host <ip or name>")?;
    let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    let url = share.url(&host, port);
    share::run(share, bind, minutes, |_| {
        print_qr(&url);
        println!("{url}\n\nAnyone on this network with that link can download the file {times} time(s) in the next {minutes} minutes (Ctrl+C stops it sooner).");
    })
    .await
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

async fn relay_cmd(cmd: RelayCmd, dir: &Path) -> Result<()> {
    use quicdrop_core::relay;
    match cmd {
        RelayCmd::Serve { bind, secret, ports } => {
            let (from, to) = ports.split_once('-').context("--ports must look like 20000-20099")?;
            let range = from.trim().parse::<u16>().context("bad first port")?..to.trim().parse::<u16>().context("bad last port")?.saturating_add(1);
            let secret = match secret {
                Some(s) => s,
                None => {
                    let s = net::random_hex(16)?;
                    println!("new relay secret (give it to every device with `qd relay use <host>:{} --secret ...`):

    {s}
", bind.port());
                    s
                }
            };
            println!("open UDP {} and {}-{} in the firewall / port-forward them to this machine", bind.port(), range.start, range.end - 1);
            relay::serve(bind, secret, range, |m| println!("{m}")).await
        }
        RelayCmd::Use { server, secret } => {
            relay::save(dir, Some(&relay::Config { server: server.clone(), secret }))?;
            println!("using relay {server}. A running `qd recv` registers within about 20 seconds; check with `qd relay status`.");
            Ok(())
        }
        RelayCmd::Off => {
            relay::save(dir, None)?;
            println!("not using a relay any more (restart `qd recv` to stop its keepalive)");
            Ok(())
        }
        RelayCmd::Status => {
            match relay::load(dir) {
                None => println!("no relay configured"),
                Some(c) => println!("relay {}
reachable at {}", c.server, relay::advertised(dir).unwrap_or_else(|| "(not registered yet: is `qd recv` running?)".into())),
            }
            Ok(())
        }
    }
}
