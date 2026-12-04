mod web;

use anyhow::{bail, ensure, Context, Result};
use clap::{Parser, Subcommand};
use quicdrop_core::{identity, net, pair, peers, syncstate, transfer, Identity, Peers, DEFAULT_HTTP_PORT, DEFAULT_PORT, PAIR_PORT};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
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
    /// Show this device, who it is paired with, and whether the device-list sync is healthy
    Status,
    /// Pair with another device: with no argument, show a QR code and wait; with a code, join it
    Pair {
        /// The `quicdrop://pair?...` link shown by `qd pair` on the other device
        code: Option<String>,
        /// Address to put in the code (default: this device's Tailscale address)
        #[arg(long)]
        addr: Option<String>,
        /// How long to wait for the other device
        #[arg(long, default_value_t = 5)]
        minutes: u64,
    },
    /// Manage hand-added devices
    #[command(subcommand)]
    Peer(PeerCmd),
    /// Use a shared devices.txt: every device listed in it is paired automatically
    #[command(subcommand)]
    Devices(DevicesCmd),
    /// `git pull` the repo holding the devices file, to pick up new devices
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
        /// Also serve an upload web page here, e.g. 100.64.0.1:4456 (use your Tailscale address).
        /// Repeat to listen on more than one address (for example the Kubernetes bridge, for an SSO gateway)
        #[arg(long)]
        http: Vec<SocketAddr>,
        /// Let anyone on the network upload to the web page without the token from `qd link`
        #[arg(long, requires = "http")]
        no_web_token: bool,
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
    },
    /// Show the web upload link (with its secret) as a QR code, to open on a phone
    Link {
        /// Host or address the link should use (default: this device's Tailscale address)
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
    },
}

#[derive(Subcommand)]
enum PeerCmd {
    /// Pair with a device by name and fingerprint, optionally with its address
    Add { name: String, fingerprint: String, #[arg(long)] addr: Option<String> },
    List,
    Rm { name: String },
}

#[derive(Subcommand)]
enum DevicesCmd {
    /// Use this devices file (re-read live, so edits apply without re-running anything)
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
        Cmd::Sync => sync(&dir, &id)?,
        Cmd::Recv { port, bind, out, http, no_web_token, trust_proxy, sso_group, max_upload_mib } => {
            let opts = web::Options { token: if no_web_token { None } else { Some(net::web_token(&dir)?) }, max_upload: max_upload_mib << 20, sso: trust_proxy.map(|from| web::Sso { from, group: sso_group }) };
            recv(&dir, &id, &format!("{bind}:{port}"), out, http, opts).await?
        }
        Cmd::Link { host } => link(&dir, host)?,
        Cmd::Send { peer, files, addr, parallel } => send(&dir, &peer, &files, addr, parallel).await?,
    }
    Ok(())
}

/// "a, b, c" for everyone currently paired.
fn paired(dir: &Path, id: &Identity) -> Result<String> {
    let names: Vec<_> = Peers::load(dir, &id.fingerprint)?.all().iter().map(|p| p.0.to_string()).collect();
    Ok(if names.is_empty() { "(nobody yet)".into() } else { names.join(", ") })
}

/// This device's Tailscale IPv4 address, if the `tailscale` command is available.
fn tailscale_ip() -> Option<String> {
    let out = Command::new("tailscale").args(["ip", "-4"]).output().ok()?;
    let ip = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().to_string();
    ip.parse::<Ipv4Addr>().ok().map(|_| ip)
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
    match peers::devices_file(dir)? {
        Some(file) => {
            println!("devices file {}", file.display());
            println!("device sync  {}", syncstate::describe(&syncstate::read(dir), syncstate::now()));
        }
        None => println!("devices file (none; `qd devices set <devices.txt>` shares one list between devices)"),
    }
    let peers = Peers::load(dir, &id.fingerprint)?;
    if peers.all().is_empty() {
        println!("paired with  (nobody yet; try `qd pair`)");
    } else {
        println!("paired with");
    }
    for (name, p, shared) in peers.all() {
        println!("  {name:<14} {:<22} {}  {}", p.addr.as_deref().unwrap_or("-"), &p.fingerprint[..12], if shared { "devices file" } else { "paired directly" });
    }
    Ok(())
}

async fn pair_cmd(dir: &Path, id: &Identity, code: Option<String>, addr: Option<String>, minutes: u64) -> Result<()> {
    if let Some(code) = code {
        let offer = pair::Offer::parse(&code)?;
        let name = pair::join(id, dir, &offer, &net::device_name()).await?;
        println!("paired with {name}. Both devices now trust each other: `qd send {name} <files>`");
        return Ok(());
    }
    let addr = addr.or_else(tailscale_ip).context("cannot find this device's Tailscale address; pass --addr <ip or name>")?;
    let offer = pair::Offer::new(&net::device_name(), &id.fingerprint, &addr)?;
    print_qr(&offer.uri());
    println!("On the other device run:\n\n    qd pair '{}'\n", offer.uri());
    println!("Waiting up to {minutes} min for it (UDP {PAIR_PORT}). This code works once.");
    let joined = pair::host(id, dir, SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PAIR_PORT), &offer, Duration::from_secs(minutes * 60)).await?;
    println!("paired with {} ({}…). Both devices now trust each other: `qd send {} <files>`", joined.name, &joined.fingerprint[..12], joined.name);
    Ok(())
}

fn link(dir: &Path, host: Option<String>) -> Result<()> {
    let token = net::web_token(dir)?;
    let host = host.or_else(tailscale_ip).context("cannot find this device's Tailscale address; pass --host <ip or name>")?;
    let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host };
    let url = format!("http://{host}:{DEFAULT_HTTP_PORT}/#t={token}");
    print_qr(&url);
    println!("{url}\n\nAnyone with this link can upload here; it is the page's password. It is only reachable on your tailnet.");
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
            for (name, p, shared) in peers.all() {
                println!("{name}\t{}\t{}\t{}", p.addr.as_deref().unwrap_or("-"), p.fingerprint, if shared { "devices file" } else { "manual" });
            }
        }
        PeerCmd::Rm { name } => {
            if !peers.remove(&name) {
                bail!("no hand-added peer {name} (devices-file entries are removed by editing that file)");
            }
            peers.save()?;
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

/// Pull the devices repo, report who was added or removed, and remember how it went.
fn sync(dir: &Path, id: &Identity) -> Result<()> {
    let result = pull_devices(dir, id);
    let error = result.as_ref().err().map(|e| format!("{e:#}"));
    if let Err(e) = syncstate::record(dir, error.as_deref()) {
        eprintln!("(could not save the sync status: {e})");
    }
    result
}

fn pull_devices(dir: &Path, id: &Identity) -> Result<()> {
    let file = peers::devices_file(dir)?.context("no devices file; run `qd devices set <devices.txt>` first")?;
    let repo = file.parent().context("devices file has no directory")?;
    let before = Peers::load(dir, &id.fingerprint).ok().map(|p| p.trust_map());
    // GIT_TERMINAL_PROMPT=0: a scheduled run must fail, not hang, if git wants a password.
    let pull = Command::new("git").arg("-C").arg(repo).args(["pull", "--ff-only"]).env("GIT_TERMINAL_PROMPT", "0").output().context("running git")?;
    print!("{}", String::from_utf8_lossy(&pull.stdout));
    ensure!(pull.status.success(), "git pull failed: {}", String::from_utf8_lossy(&pull.stderr).trim());

    // Anything the pull changed is now trusted to send files here, so say so loudly.
    let after = Peers::load(dir, &id.fingerprint)?.trust_map();
    if let Some(before) = before {
        for (fp, name) in after.iter().filter(|(fp, _)| !before.contains_key(*fp)) {
            println!("+ now trusting {name} ({}…)", &fp[..12]);
        }
        for (fp, name) in before.iter().filter(|(fp, _)| !after.contains_key(*fp)) {
            println!("- no longer trusting {name} ({}…)", &fp[..12]);
        }
    }
    println!("paired with: {}", paired(dir, id)?);
    Ok(())
}

async fn recv(dir: &Path, id: &Identity, addr: &str, out: Option<PathBuf>, http: Vec<SocketAddr>, opts: web::Options) -> Result<()> {
    if Peers::load(dir, &id.fingerprint)?.all().is_empty() {
        bail!("no paired devices; run `qd pair`, `qd devices set devices.txt` or `qd peer add`");
    }
    let out = match out {
        Some(out) => out,
        None => dirs::home_dir().context("no home directory; pass --out")?.join("quicdrop/received"),
    };
    let load = {
        let (dir, fingerprint) = (dir.to_path_buf(), id.fingerprint.clone());
        move || Peers::load(&dir, &fingerprint)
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
    tokio::select! {
        served = transfer::serve(id, load, addr.parse().context("bad --bind/--port")?, out.clone(), |msg| println!("{msg}")) => served,
        served = web => served,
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
