use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use quickdrop_core::{identity, peers, transfer, Identity, Peers, DEFAULT_PORT};
use std::{net::SocketAddr, path::PathBuf};

#[derive(Parser)]
#[command(name = "quickdrop", about = "Fast device-to-device file transfer over QUIC")]
struct Cli {
    /// Config directory (default: platform config dir / quickdrop)
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show this device's fingerprint (give it to the other device to pair)
    Id,
    /// Manage paired devices
    #[command(subcommand)]
    Peer(PeerCmd),
    /// Use a shared devices.txt: every device listed in it is paired automatically
    #[command(subcommand)]
    Devices(DevicesCmd),
    /// `git pull` the repo holding the devices file, so new devices are picked up
    Sync,
    /// Listen for incoming files from paired devices
    Recv {
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Where received files go (default: ~/quickdrop/received)
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value = "0.0.0.0")]
        bind: String,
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
enum DevicesCmd {
    /// Set the devices file (kept live: edits are picked up without re-importing)
    Set { file: PathBuf },
    /// Show the configured devices file
    Show,
    /// Stop using a devices file
    Unset,
}

#[derive(Subcommand)]
enum PeerCmd {
    /// Pair with a device: name, its fingerprint, and optionally its address
    Add { name: String, fingerprint: String, #[arg(long)] addr: Option<String> },
    List,
    Rm { name: String },
}

async fn resolve(addr: &str) -> Result<SocketAddr> {
    let target = if addr.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { addr.to_string() } else { format!("{addr}:{DEFAULT_PORT}") };
    let found = tokio::net::lookup_host(&target).await?.next();
    found.with_context(|| format!("cannot resolve {target}"))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let cli = Cli::parse();
    let dir = match cli.config_dir {
        Some(d) => d,
        None => identity::default_dir()?,
    };
    let id = Identity::load_or_create(&dir)?;
    let mut peers = Peers::load(&dir, &id.fingerprint)?;

    match cli.cmd {
        Cmd::Id => println!("{}", id.fingerprint),
        Cmd::Peer(PeerCmd::Add { name, fingerprint, addr }) => {
            peers.add(&name, &fingerprint, addr)?;
            peers.save()?;
            println!("paired with {name}");
        }
        Cmd::Devices(DevicesCmd::Set { file }) => {
            peers::set_devices_file(&dir, Some(file))?;
            let loaded = Peers::load(&dir, &id.fingerprint)?;
            let names: Vec<_> = loaded.all().iter().filter(|x| x.2).map(|x| x.0.to_string()).collect();
            println!("using {}; paired with: {}", peers::devices_file(&dir)?.unwrap().display(), if names.is_empty() { "(nobody else listed yet)".into() } else { names.join(", ") });
        }
        Cmd::Devices(DevicesCmd::Show) => match peers::devices_file(&dir)? {
            Some(f) => println!("{}", f.display()),
            None => println!("(none; use `quickdrop devices set <devices.txt>`)"),
        },
        Cmd::Devices(DevicesCmd::Unset) => {
            peers::set_devices_file(&dir, None)?;
            println!("devices file cleared");
        }
        Cmd::Sync => {
            let file = peers::devices_file(&dir)?.context("no devices file; run `quickdrop devices set <devices.txt>` first")?;
            let repo = file.parent().context("devices file has no directory")?;
            let out = std::process::Command::new("git").arg("-C").arg(repo).args(["pull", "--ff-only"]).output().context("running git")?;
            print!("{}", String::from_utf8_lossy(&out.stdout));
            if !out.status.success() {
                bail!("git pull failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            let now = Peers::load(&dir, &id.fingerprint)?;
            println!("paired with: {}", now.all().iter().map(|x| x.0).collect::<Vec<_>>().join(", "));
        }
        Cmd::Peer(PeerCmd::List) => {
            for (n, p, shared) in peers.all() {
                println!("{n}\t{}\t{}\t{}", p.addr.as_deref().unwrap_or("-"), p.fingerprint, if shared { "devices file" } else { "manual" });
            }
        }
        Cmd::Peer(PeerCmd::Rm { name }) => {
            if !peers.remove(&name) {
                bail!("no such manual peer: {name} (entries from the devices file are removed by editing that file)");
            }
            peers.save()?;
        }
        Cmd::Recv { port, out, bind } => {
            if peers.is_empty() {
                bail!("no paired devices; run `quickdrop devices set devices.txt` or `quickdrop peer add`");
            }
            let out = match out {
                Some(o) => o,
                None => dirs::home_dir().context("no home directory; pass --out")?.join("quickdrop").join("received"),
            };
            let addr: SocketAddr = format!("{bind}:{port}").parse().context("bad --bind/--port")?;
            tokio::select! {
                r = transfer::serve(&id, { let (d, f) = (dir.clone(), id.fingerprint.clone()); move || Peers::load(&d, &f) }, addr, out, |m| println!("{m}")) => r?,
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        Cmd::Send { peer, files, addr } => {
            let p = peers.get(&peer).with_context(|| format!("unknown peer {peer}; pair first"))?;
            let target = addr.or_else(|| p.addr.clone()).context("no address; pass --addr or set one with `peer add --addr`")?;
            let conn = transfer::connect(&id, &p.fingerprint, resolve(&target).await?).await?;
            for f in files {
                let start = std::time::Instant::now();
                let name = f.display().to_string();
                transfer::send_file(&conn, &f, |done, total| {
                    eprint!("\r{name}: {:>5.1}%  {:>8.1} MiB", done as f64 * 100.0 / total.max(1) as f64, done as f64 / 1048576.0);
                })
                .await?;
                let secs = start.elapsed().as_secs_f64().max(0.001);
                let mib = std::fs::metadata(&f)?.len() as f64 / 1048576.0;
                eprintln!("\r{name}: done, {mib:.1} MiB in {secs:.1}s ({:.1} MiB/s)        ", mib / secs);
            }
            conn.close(0u32.into(), b"done");
        }
    }
    Ok(())
}
