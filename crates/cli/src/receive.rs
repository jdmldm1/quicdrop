//! `qd recv`: the receiver, plus everything that runs beside it (upload page, drop folders, "Send to" menus).

use crate::{args::RecvArgs, clipboard, outbox, sendto, web};
use anyhow::{bail, Context, Result};
use quicdrop_core::{clip, net, server, Identity, Peers};
use std::{
    future::pending,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::task::JoinSet;

/// Where received files go unless told otherwise.
pub fn default_out() -> Result<PathBuf> {
    let home = dirs::home_dir().context("no home directory; pass --out")?;
    Ok(home.join("quicdrop/received"))
}

pub async fn run(dir: &Path, id: &Identity, args: RecvArgs) -> Result<()> {
    if Peers::load(dir, &id.fingerprint)?.all().is_empty() {
        bail!("no paired devices; run `qd pair`, `qd devices set devices.txt` or `qd peer add`");
    }
    let bind = format!("{}:{}", args.bind, args.port).parse().context("bad --bind/--port")?;
    let options = web_options(dir, &args)?;
    let out = args.out.map_or_else(default_out, Ok)?;
    let outbox = if args.no_outbox { None } else { args.outbox.or_else(outbox::default_root) };

    let inbox = dir.to_path_buf();
    tokio::select! {
        served = server::serve(id, dir, bind, out.clone(), move |line| report(&inbox, line)) => served,
        served = upload_pages(args.http, out, options) => served,
        _ = drop_folders(dir, id, outbox) => Ok(()),
        _ = send_to_menus(dir, id) => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

fn web_options(dir: &Path, args: &RecvArgs) -> Result<web::Options> {
    Ok(web::Options {
        token: if args.no_web_token { None } else { Some(net::web_token(dir)?) },
        tailnet: !args.no_trust_tailscale,
        max_upload: args.max_upload_mib << 20,
        sso: args.trust_proxy.map(|from| web::Sso { from, group: args.sso_group.clone() }),
        apk: Some(dir.join("apk").join("quicdrop.apk")),
    })
}

/// Print what the receiver logs. Text pushed by other devices goes to the inbox that `qd clipd` (in your
/// desktop session) applies.
fn report(dir: &Path, line: String) {
    match clip::parse_log(&line) {
        None => println!("{line}"),
        Some((who, text)) => match clipboard::deliver(dir, &who, &text) {
            Ok(()) => println!("clipboard from {who} ({} characters)", text.chars().count()),
            Err(e) => println!("clipboard from {who} could not be saved: {e:#}"),
        },
    }
}

/// Serve the upload page on every address in `binds`, until one of them fails.
async fn upload_pages(binds: Vec<SocketAddr>, out: PathBuf, options: web::Options) -> Result<()> {
    let mut pages = JoinSet::new();
    for addr in binds {
        pages.spawn(web::serve(addr, out.clone(), options.clone(), |line| println!("{line}")));
    }
    match pages.join_next().await {
        Some(done) => done?,
        None => pending().await,
    }
}

async fn drop_folders(dir: &Path, id: &Identity, root: Option<PathBuf>) {
    let Some(root) = root else { return pending().await };
    println!("outbox: move files into {}/<device>/ to send them", root.display());
    outbox::watch(dir, id, &root, |line| println!("{line}")).await
}

/// Keep the right-click "Send to" entries in step with the device list (a no-op where unsupported).
async fn send_to_menus(dir: &Path, id: &Identity) {
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    loop {
        tick.tick().await;
        let _ = sendto::install(dir, id);
    }
}
