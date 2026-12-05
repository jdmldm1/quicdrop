//! JNI bridge for the Android app. Kotlin side: `app.quicdrop.Native`.
//!
//! Every call that can fail returns a string: empty on success, the error message otherwise.
//! Calls that produce data (`init`, `peers`, `drainLog`) return it directly.

use anyhow::{Context, Result};
use jni::{objects::{JClass, JString}, sys::{jint, jstring}, JNIEnv};
use quicdrop_core::{app, clip, mesh, net, pair, peers, relay, transfer, Identity, Peers};
use std::{collections::VecDeque, path::{Path, PathBuf}, sync::{Mutex, OnceLock}};
use tokio::{runtime::Runtime, task::JoinHandle};

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime"))
}

static LOG: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// Bytes sent and size of the file being sent (read by `progress`).
static SENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SIZE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static RECEIVER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn log(msg: String) {
    let mut lines = LOG.lock().unwrap();
    if lines.len() >= 200 {
        lines.pop_front();
    }
    lines.push_back(msg);
}

fn text_of(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(Into::into).unwrap_or_default()
}

/// Return `s` to Java (an empty string on the rare failure to allocate one).
fn reply(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s).map_or(std::ptr::null_mut(), |j| j.into_raw())
}

fn outcome(env: &mut JNIEnv, result: Result<()>) -> jstring {
    reply(env, &result.err().map(|e| format!("{e:#}")).unwrap_or_default())
}

fn load(dir: &Path) -> Result<(Identity, Peers)> {
    let id = Identity::load_or_create(dir)?;
    let peers = Peers::load(dir, &id.fingerprint)?;
    Ok((id, peers))
}

/// Create the identity on first run; returns this device's fingerprint.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_init(mut env: JNIEnv, _: JClass, dir: JString) -> jstring {
    let dir = PathBuf::from(text_of(&mut env, &dir));
    let fingerprint = Identity::load_or_create(&dir).map(|id| id.fingerprint).unwrap_or_else(|e| format!("error: {e:#}"));
    reply(&mut env, &fingerprint)
}

/// One line per paired device: `name<TAB>address<TAB>fingerprint<TAB>0` (the last field is always 0 now;
/// every device can be removed, and removals spread to the other devices).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_peers(mut env: JNIEnv, _: JClass, dir: JString) -> jstring {
    let dir = PathBuf::from(text_of(&mut env, &dir));
    let lines = load(&dir).map(|(_, peers)| {
        peers
            .all()
            .iter()
            .map(|(n, p)| format!("{n}\t{}\t{}\t0", p.addr.as_deref().unwrap_or(""), p.fingerprint))
            .collect::<Vec<_>>()
            .join("\n")
    });
    reply(&mut env, &lines.unwrap_or_default())
}

#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_addPeer(
    mut env: JNIEnv, _: JClass, dir: JString, name: JString, fingerprint: JString, addr: JString,
) -> jstring {
    let (dir, name, fp, addr) = (PathBuf::from(text_of(&mut env, &dir)), text_of(&mut env, &name), text_of(&mut env, &fingerprint), text_of(&mut env, &addr));
    let result = (|| {
        let (_, mut peers) = load(&dir)?;
        peers.add(name.trim(), &fp, Some(addr.trim().to_string()).filter(|a| !a.is_empty()))?;
        peers.save()
    })();
    outcome(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_removePeer(mut env: JNIEnv, _: JClass, dir: JString, name: JString) -> jstring {
    let (dir, name) = (PathBuf::from(text_of(&mut env, &dir)), text_of(&mut env, &name));
    let result = (|| {
        let (_, mut peers) = load(&dir)?;
        anyhow::ensure!(peers.remove(&name), "no device named {name}");
        peers.save()
    })();
    outcome(&mut env, result)
}

/// Point at a devices.txt (empty path to stop using one).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_setDevicesFile(mut env: JNIEnv, _: JClass, dir: JString, file: JString) -> jstring {
    let (dir, file) = (PathBuf::from(text_of(&mut env, &dir)), text_of(&mut env, &file));
    let result = peers::set_devices_file(&dir, Some(PathBuf::from(file)).filter(|f| !f.as_os_str().is_empty()));
    outcome(&mut env, result)
}

/// Start (or restart) the receiver on UDP `port`, saving into `out`.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_startReceiver(
    mut env: JNIEnv, _: JClass, dir: JString, out: JString, port: jint,
) -> jstring {
    let (dir, out) = (PathBuf::from(text_of(&mut env, &dir)), PathBuf::from(text_of(&mut env, &out)));
    let result = (|| {
        let id = Identity::load_or_create(&dir)?;
        let bind = format!("0.0.0.0:{port}").parse().context("bad port")?;
        let mut slot = RECEIVER.lock().unwrap();
        if let Some(old) = slot.take() {
            old.abort();
        }
        *slot = Some(runtime().spawn(async move {
            if let Err(e) = transfer::serve_mesh(&id, &dir, bind, out, log).await {
                log(format!("receiver stopped: {e:#}"));
            }
        }));
        Ok(())
    })();
    outcome(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_stopReceiver(_: JNIEnv, _: JClass) {
    if let Some(task) = RECEIVER.lock().unwrap().take() {
        task.abort();
    }
}

/// Send one file (blocking: call from a background thread).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_send(
    mut env: JNIEnv, _: JClass, dir: JString, peer: JString, file: JString,
) -> jstring {
    let (dir, peer, file) = (PathBuf::from(text_of(&mut env, &dir)), text_of(&mut env, &peer), PathBuf::from(text_of(&mut env, &file)));
    let result = runtime().block_on(async {
        let (id, peers) = load(&dir)?;
        let peer = peers.get(&peer).with_context(|| format!("unknown device {peer}"))?;
        let conn = transfer::connect_peer(&id, peer, None).await?;
        let items = transfer::collect(std::slice::from_ref(&file))?;
        let sent = transfer::send_all(&conn, &items, 1, |_, done, total| {
            SENT.store(done, std::sync::atomic::Ordering::Relaxed);
            SIZE.store(total, std::sync::atomic::Ordering::Relaxed);
        })
        .await;
        conn.close(0u32.into(), b"done");
        sent
    });
    outcome(&mut env, result)
}

/// Everything the receiver has logged since the last call.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_drainLog(mut env: JNIEnv, _: JClass) -> jstring {
    let lines: Vec<String> = LOG.lock().unwrap().drain(..).collect();
    reply(&mut env, &lines.join("\n"))
}


/// Name this device is known by on the others (Android has no useful host name).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_setName(mut env: JNIEnv, _: JClass, name: JString) {
    net::set_device_name(&text_of(&mut env, &name));
}

/// Where other devices can reach this one right now (comma separated).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_addresses(mut env: JNIEnv, _: JClass) -> jstring {
    reply(&mut env, &net::local_addrs().join(","))
}

/// Pair with the device that showed `link` (the text of its QR code). Blocking.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_pairJoin(mut env: JNIEnv, _: JClass, dir: JString, link: JString) -> jstring {
    let (dir, link) = (PathBuf::from(text_of(&mut env, &dir)), text_of(&mut env, &link));
    let result = runtime().block_on(async {
        let id = Identity::load_or_create(&dir)?;
        let offer = pair::Offer::parse(&link)?;
        let name = pair::join(&id, &dir, &offer, &net::device_name()).await?;
        // Share the device list right away; the receiver does it every 30 s anyway.
        let _ = mesh::sync_once(&id, &dir, &(std::sync::Arc::new(log) as transfer::Log)).await;
        log(format!("paired with {name}"));
        Ok(())
    });
    outcome(&mut env, result)
}

/// The pairing wait in progress: its task and its outcome (see `pairPoll`).
type Pairing = (JoinHandle<()>, std::sync::Arc<Mutex<String>>);
static PAIRING: Mutex<Option<Pairing>> = Mutex::new(None);

/// Start waiting (5 minutes) for another device to pair. Returns the `quicdrop://pair?...` link to show as
/// a QR code, or `error: ...`. Poll [`pairPoll`] for the outcome.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_pairStart(mut env: JNIEnv, _: JClass, dir: JString) -> jstring {
    let dir = PathBuf::from(text_of(&mut env, &dir));
    let started = (|| -> Result<String> {
        let id = Identity::load_or_create(&dir)?;
        let addr = net::local_addrs().into_iter().next().context("no network address: connect to Wi-Fi or Tailscale first")?;
        let offer = pair::Offer::new(&net::device_name(), &id.fingerprint, &addr)?;
        let link = offer.uri();
        let outcome = std::sync::Arc::new(Mutex::new(String::new()));
        let slot = outcome.clone();
        let task = runtime().spawn(async move {
            let bind = format!("0.0.0.0:{}", quicdrop_core::PAIR_PORT).parse().unwrap();
            let result = pair::host(&id, &dir, bind, &offer, std::time::Duration::from_secs(300)).await;
            *slot.lock().unwrap() = match result {
                Ok(joined) => format!("ok:{}", joined.name),
                Err(e) => format!("err:{e:#}"),
            };
        });
        if let Some((old, _)) = PAIRING.lock().unwrap().replace((task, outcome)) {
            old.abort();
        }
        Ok(link)
    })();
    reply(&mut env, &started.unwrap_or_else(|e| format!("error: {e:#}")))
}

/// "" while waiting, `ok:<name>` once a device paired, `err:<why>` if it failed or timed out.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_pairPoll(mut env: JNIEnv, _: JClass) -> jstring {
    let state = PAIRING.lock().unwrap().as_ref().map(|(_, o)| o.lock().unwrap().clone()).unwrap_or_default();
    reply(&mut env, &state)
}

#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_pairCancel(_: JNIEnv, _: JClass) {
    if let Some((task, _)) = PAIRING.lock().unwrap().take() {
        task.abort();
    }
}

/// Swap device lists with the paired devices now (blocking); returns a one-line summary.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_syncNow(mut env: JNIEnv, _: JClass, dir: JString) -> jstring {
    let dir = PathBuf::from(text_of(&mut env, &dir));
    let summary = runtime().block_on(async {
        let id = Identity::load_or_create(&dir)?;
        let round = mesh::sync_once(&id, &dir, &(std::sync::Arc::new(log) as transfer::Log)).await?;
        anyhow::Ok(format!("reached {} of {} device(s)", round.reached, round.total))
    });
    reply(&mut env, &summary.unwrap_or_else(|e| format!("error: {e:#}")))
}

/// Push text to a device's clipboard (blocking).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_sendClip(mut env: JNIEnv, _: JClass, dir: JString, peer: JString, text: JString) -> jstring {
    let (dir, peer, text) = (PathBuf::from(text_of(&mut env, &dir)), text_of(&mut env, &peer), text_of(&mut env, &text));
    let result = runtime().block_on(async {
        let (id, peers) = load(&dir)?;
        let peer = peers.get(&peer).with_context(|| format!("unknown device {peer}"))?;
        clip::push(&id, peer, &text).await
    });
    outcome(&mut env, result)
}

/// Ask a paired device for an app newer than `have`, saving it to `out` (blocking). Returns `updated <version>`,
/// `none` (nothing newer there) or `error: <message>`.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_fetchApp(mut env: JNIEnv, _: JClass, dir: JString, peer: JString, have: jni::sys::jlong, out: JString) -> jstring {
    let (dir, peer, out) = (PathBuf::from(text_of(&mut env, &dir)), text_of(&mut env, &peer), PathBuf::from(text_of(&mut env, &out)));
    let result = runtime().block_on(async {
        let (id, peers) = load(&dir)?;
        let peer = peers.get(&peer).with_context(|| format!("unknown device {peer}"))?;
        app::fetch(&id, peer, have.max(0) as u64, &out).await
    });
    let text = match result {
        Ok(Some(version)) => format!("updated {version}"),
        Ok(None) => "none".to_string(),
        Err(e) => format!("error: {e:#}"),
    };
    reply(&mut env, &text)
}

/// Use a relay (`server` is host:port) or stop using one (empty `server`).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_setRelay(mut env: JNIEnv, _: JClass, dir: JString, server: JString, secret: JString) -> jstring {
    let (dir, server, secret) = (PathBuf::from(text_of(&mut env, &dir)), text_of(&mut env, &server), text_of(&mut env, &secret));
    let config = relay::Config { server: server.trim().to_string(), secret: secret.trim().to_string() };
    let result = relay::save(&dir, Some(&config).filter(|c| !c.server.is_empty()));
    outcome(&mut env, result)
}

/// Tab-separated server, secret and reachable address of the configured relay, or "".
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_relayInfo(mut env: JNIEnv, _: JClass, dir: JString) -> jstring {
    let dir = PathBuf::from(text_of(&mut env, &dir));
    let info = relay::load(&dir).map(|c| format!("{}	{}	{}", c.server, c.secret, relay::advertised(&dir).unwrap_or_default())).unwrap_or_default();
    reply(&mut env, &info)
}

/// "sent<TAB>total" bytes of the file being sent right now.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_progress(mut env: JNIEnv, _: JClass) -> jstring {
    use std::sync::atomic::Ordering::Relaxed;
    reply(&mut env, &format!("{}	{}", SENT.load(Relaxed), SIZE.load(Relaxed)))
}
