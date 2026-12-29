//! The `qd` command line: every command and option.

use clap::{Args, Parser, Subcommand};
use quicdrop_core::{net, DEFAULT_PORT};
use std::{net::SocketAddr, path::PathBuf};

const SHARE_PORT: u16 = 4458;
const UI_PORT: u16 = 4459;

#[derive(Parser)]
#[command(name = "qd", about = "QuicDrop: fast device-to-device file transfer over QUIC", version)]
pub struct Cli {
    /// Config directory (default: the platform config dir / quicdrop)
    #[arg(long, global = true)]
    pub config_dir: Option<PathBuf>,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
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
    Recv(RecvArgs),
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
        #[arg(long, default_value_t = SHARE_PORT)]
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
        #[arg(long, default_value_t = UI_PORT)]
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

#[derive(Args)]
pub struct RecvArgs {
    #[arg(long, default_value_t = DEFAULT_PORT)]
    pub port: u16,
    #[arg(long, default_value = "0.0.0.0")]
    pub bind: String,
    /// Where received files go (default: ~/quicdrop/received)
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Also serve an upload web page here, e.g. 100.64.0.1:4456 (your Tailscale address) or 192.168.1.20:4456.
    /// Repeat to listen on more than one address (for example the Kubernetes bridge, for an SSO gateway)
    #[arg(long)]
    pub http: Vec<SocketAddr>,
    /// Let anyone on the network upload to the web page without the token from `qd link`
    #[arg(long, requires = "http")]
    pub no_web_token: bool,
    /// Require the token even from Tailscale addresses (by default a device on your tailnet may upload without it)
    #[arg(long, requires = "http")]
    pub no_trust_tailscale: bool,
    /// Trust a signed-in user passed by a reverse proxy (X-Forwarded-User/-Groups), but only from this
    /// network, e.g. the Kubernetes pod range 10.244.0.0/16 for the Keycloak gateway
    #[arg(long, requires = "http")]
    pub trust_proxy: Option<net::Cidr>,
    /// With --trust-proxy: the Keycloak group the user must be in (e.g. admins)
    #[arg(long, requires = "trust_proxy")]
    pub sso_group: Option<String>,
    /// Largest single file the web page accepts, in MiB
    #[arg(long, default_value_t = 20480, requires = "http")]
    pub max_upload_mib: u64,
    /// Send whatever is moved into <outbox>/<device>/ to that device (default folder: ~/quicdrop/outbox)
    #[arg(long)]
    pub outbox: Option<PathBuf>,
    /// Do not watch an outbox folder
    #[arg(long, conflicts_with = "outbox")]
    pub no_outbox: bool,
}

#[derive(Subcommand)]
pub enum RelayCmd {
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
pub enum SendtoAction {
    Install,
    Remove,
}

#[derive(Subcommand)]
pub enum PeerCmd {
    /// Pair with a device by name and fingerprint, optionally with its address
    Add {
        name: String,
        fingerprint: String,
        #[arg(long)]
        addr: Option<String>,
    },
    List,
    /// Remove a device here and on every other device
    Rm {
        name: String,
    },
}

#[derive(Subcommand)]
pub enum DevicesCmd {
    /// Import this devices file now, and again whenever it gains entries (it never removes devices)
    Set {
        file: PathBuf,
    },
    Show,
    Unset,
}
