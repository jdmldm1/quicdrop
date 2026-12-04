mod web;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use quickdrop_core::{identity, peers, transfer, Identity, Peers, DEFAULT_PORT};
use std::{net::SocketAddr, path::{Path, PathBuf}, process::Command, time::Instant};

#[derive(Parser)]
#[command(name = "quickdrop", about = "Fast device-to-device file transfer over QUIC")]
struct Cli {
    /// Config directory (default: the platform config dir / quickdrop)
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show this device's fingerprint (what other devices need to pair with you)
    Id,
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
        /// Where received files go (default: ~/quickdrop/received)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Also serve an upload web page here, e.g. 100.64.0.1:4456 (use your Tailscale address)
        #[arg(long)]
        http: Option<SocketAddr>,
    },
    /// Send files to a paired device
    Send {
        peer: String,
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Override the saved address (host or host:port)
        #[arg(long)]
        addr: Option<String>,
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
        Cmd::Peer(cmd) => peer(cmd, &dir, &id)?,
        Cmd::Devices(cmd) => devices(cmd, &dir, &id)?,
        Cmd::Sync => sync(&dir, &id)?,
        Cmd::Recv { port, bind, out, http } => recv(&dir, &id, &format!("{bind}:{port}"), out, http).await?,
        Cmd::Send { peer, files, addr } => send(&dir, &id, &peer, &files, addr).await?,
    }
    Ok(())
}

/// "a, b, c" for everyone currently paired.
fn paired(dir: &Path, id: &Identity) -> Result<String> {
    let names: Vec<_> = Peers::load(dir, &id.fingerprint)?.all().iter().map(|p| p.0.to_string()).collect();
    Ok(if names.is_empty() { "(nobody yet)".into() } else { names.join(", ") })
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
            None => println!("(none; use `quickdrop devices set <devices.txt>`)"),
        },
        DevicesCmd::Unset => peers::set_devices_file(dir, None)?,
    }
    Ok(())
}

fn sync(dir: &Path, id: &Identity) -> Result<()> {
    let file = peers::devices_file(dir)?.context("no devices file; run `quickdrop devices set <devices.txt>` first")?;
    let repo = file.parent().context("devices file has no directory")?;
    let pull = Command::new("git").arg("-C").arg(repo).args(["pull", "--ff-only"]).output().context("running git")?;
    print!("{}", String::from_utf8_lossy(&pull.stdout));
    if !pull.status.success() {
        bail!("git pull failed: {}", String::from_utf8_lossy(&pull.stderr).trim());
    }
    println!("paired with: {}", paired(dir, id)?);
    Ok(())
}

async fn recv(dir: &Path, id: &Identity, addr: &str, out: Option<PathBuf>, http: Option<SocketAddr>) -> Result<()> {
    if Peers::load(dir, &id.fingerprint)?.all().is_empty() {
        bail!("no paired devices; run `quickdrop devices set devices.txt` or `quickdrop peer add`");
    }
    let out = match out {
        Some(out) => out,
        None => dirs::home_dir().context("no home directory; pass --out")?.join("quickdrop/received"),
    };
    let load = {
        let (dir, fingerprint) = (dir.to_path_buf(), id.fingerprint.clone());
        move || Peers::load(&dir, &fingerprint)
    };
    let web = async {
        match http {
            Some(addr) => web::serve(addr, out.clone(), |msg| println!("{msg}")).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        served = transfer::serve(id, load, addr.parse().context("bad --bind/--port")?, out.clone(), |msg| println!("{msg}")) => served,
        served = web => served,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

/// `host` or `host:port` -> socket address (default port if none given).
async fn resolve(addr: &str) -> Result<SocketAddr> {
    let has_port = addr.rsplit_once(':').is_some_and(|(_, port)| port.parse::<u16>().is_ok());
    let target = if has_port { addr.to_string() } else { format!("{addr}:{DEFAULT_PORT}") };
    let found = tokio::net::lookup_host(&target).await?.next();
    found.with_context(|| format!("cannot resolve {target}"))
}

async fn send(dir: &Path, id: &Identity, peer: &str, files: &[PathBuf], addr: Option<String>) -> Result<()> {
    let peers = Peers::load(dir, &id.fingerprint)?;
    let peer = peers.get(peer).with_context(|| format!("unknown peer {peer}; pair first"))?;
    let addr = addr.or_else(|| peer.addr.clone()).context("no address; pass --addr or save one with `peer add --addr`")?;
    let conn = transfer::connect(id, &peer.fingerprint, resolve(&addr).await?).await?;

    for file in files {
        let name = file.display();
        let started = Instant::now();
        transfer::send_file(&conn, file, |done, total| {
            eprint!("\r{name}: {:>5.1}%  {:>8.1} MiB", done as f64 * 100.0 / total.max(1) as f64, done as f64 / 1048576.0);
        })
        .await?;
        let mib = std::fs::metadata(file)?.len() as f64 / 1048576.0;
        let secs = started.elapsed().as_secs_f64().max(0.001);
        eprintln!("\r{name}: done, {mib:.1} MiB in {secs:.1}s ({:.1} MiB/s)        ", mib / secs);
    }
    conn.close(0u32.into(), b"done");
    Ok(())
}
