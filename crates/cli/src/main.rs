use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use quickdrop_core::{identity, transfer, Identity, Peers, DEFAULT_PORT};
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
    /// Listen for incoming files from paired devices
    Recv {
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        #[arg(long, default_value = ".")]
        out: PathBuf,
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
enum PeerCmd {
    /// Pair with a device: name, its fingerprint, and optionally its address
    Add { name: String, fingerprint: String, #[arg(long)] addr: Option<String> },
    /// Pair with every device in a devices.txt file (skips this device)
    Import { file: PathBuf },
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
    let mut peers = Peers::load(&dir)?;

    match cli.cmd {
        Cmd::Id => println!("{}", id.fingerprint),
        Cmd::Peer(PeerCmd::Add { name, fingerprint, addr }) => {
            peers.add(&name, &fingerprint, addr)?;
            peers.save()?;
            println!("paired with {name}");
        }
        Cmd::Peer(PeerCmd::Import { file }) => {
            let text = std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
            let added = peers.import(&text, &id.fingerprint)?;
            peers.save()?;
            println!("paired with: {}", if added.is_empty() { "(nobody new)".into() } else { added.join(", ") });
        }
        Cmd::Peer(PeerCmd::List) => {
            for (n, p) in &peers.peers {
                println!("{n}\t{}\t{}", p.addr.as_deref().unwrap_or("-"), p.fingerprint);
            }
        }
        Cmd::Peer(PeerCmd::Rm { name }) => {
            if peers.peers.remove(&name).is_none() {
                bail!("no such peer: {name}");
            }
            peers.save()?;
        }
        Cmd::Recv { port, out, bind } => {
            if peers.peers.is_empty() {
                bail!("no paired devices; run `quickdrop peer add` first");
            }
            let addr: SocketAddr = format!("{bind}:{port}").parse().context("bad --bind/--port")?;
            tokio::select! {
                r = transfer::serve(&id, &peers, addr, out, |m| println!("{m}")) => r?,
                _ = tokio::signal::ctrl_c() => {}
            }
        }
        Cmd::Send { peer, files, addr } => {
            let p = peers.peers.get(&peer).with_context(|| format!("unknown peer {peer}; pair first"))?;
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
