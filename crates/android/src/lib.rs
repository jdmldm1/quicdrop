//! JNI bridge for the Android app. Kotlin side: `app.quicdrop.Native`.
//!
//! Every call that can fail returns a string: empty on success, the error message otherwise.
//! Calls that produce data (`init`, `peers`, `drainLog`) return it directly.

use anyhow::{Context, Result};
use jni::{objects::{JClass, JString}, sys::{jint, jstring}, JNIEnv};
use quicdrop_core::{peers, transfer, Identity, Peers};
use std::{collections::VecDeque, path::{Path, PathBuf}, sync::{Mutex, OnceLock}};
use tokio::{runtime::Runtime, task::JoinHandle};

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime"))
}

static LOG: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static RECEIVER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn log(msg: String) {
    let mut lines = LOG.lock().unwrap();
    if lines.len() >= 200 {
        lines.pop_front();
    }
    lines.push_back(msg);
}

fn text(env: &mut JNIEnv, s: &JString) -> String {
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
    let dir = PathBuf::from(text(&mut env, &dir));
    let fingerprint = Identity::load_or_create(&dir).map(|id| id.fingerprint).unwrap_or_else(|e| format!("error: {e:#}"));
    reply(&mut env, &fingerprint)
}

/// One line per paired device: `name<TAB>address<TAB>fingerprint<TAB>shared` (shared = 1 for devices.txt entries).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_peers(mut env: JNIEnv, _: JClass, dir: JString) -> jstring {
    let dir = PathBuf::from(text(&mut env, &dir));
    let lines = load(&dir).map(|(_, peers)| {
        peers
            .all()
            .iter()
            .map(|(n, p, shared)| format!("{n}\t{}\t{}\t{}", p.addr.as_deref().unwrap_or(""), p.fingerprint, *shared as u8))
            .collect::<Vec<_>>()
            .join("\n")
    });
    reply(&mut env, &lines.unwrap_or_default())
}

#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_addPeer(
    mut env: JNIEnv, _: JClass, dir: JString, name: JString, fingerprint: JString, addr: JString,
) -> jstring {
    let (dir, name, fp, addr) = (PathBuf::from(text(&mut env, &dir)), text(&mut env, &name), text(&mut env, &fingerprint), text(&mut env, &addr));
    let result = (|| {
        let (_, mut peers) = load(&dir)?;
        peers.add(name.trim(), &fp, Some(addr.trim().to_string()).filter(|a| !a.is_empty()))?;
        peers.save()
    })();
    outcome(&mut env, result)
}

#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_removePeer(mut env: JNIEnv, _: JClass, dir: JString, name: JString) -> jstring {
    let (dir, name) = (PathBuf::from(text(&mut env, &dir)), text(&mut env, &name));
    let result = (|| {
        let (_, mut peers) = load(&dir)?;
        anyhow::ensure!(peers.remove(&name), "{name} comes from devices.txt; edit that file instead");
        peers.save()
    })();
    outcome(&mut env, result)
}

/// Point at a devices.txt (empty path to stop using one).
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_setDevicesFile(mut env: JNIEnv, _: JClass, dir: JString, file: JString) -> jstring {
    let (dir, file) = (PathBuf::from(text(&mut env, &dir)), text(&mut env, &file));
    let result = peers::set_devices_file(&dir, Some(PathBuf::from(file)).filter(|f| !f.as_os_str().is_empty()));
    outcome(&mut env, result)
}

/// Start (or restart) the receiver on UDP `port`, saving into `out`.
#[no_mangle]
pub extern "system" fn Java_app_quicdrop_Native_startReceiver(
    mut env: JNIEnv, _: JClass, dir: JString, out: JString, port: jint,
) -> jstring {
    let (dir, out) = (PathBuf::from(text(&mut env, &dir)), PathBuf::from(text(&mut env, &out)));
    let result = (|| {
        let id = Identity::load_or_create(&dir)?;
        let bind = format!("0.0.0.0:{port}").parse().context("bad port")?;
        let load_peers = {
            let (dir, fp) = (dir.clone(), id.fingerprint.clone());
            move || Peers::load(&dir, &fp)
        };
        let mut slot = RECEIVER.lock().unwrap();
        if let Some(old) = slot.take() {
            old.abort();
        }
        *slot = Some(runtime().spawn(async move {
            if let Err(e) = transfer::serve(&id, load_peers, bind, out, log).await {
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
    let (dir, peer, file) = (PathBuf::from(text(&mut env, &dir)), text(&mut env, &peer), PathBuf::from(text(&mut env, &file)));
    let result = runtime().block_on(async {
        let (id, peers) = load(&dir)?;
        let peer = peers.get(&peer).with_context(|| format!("unknown device {peer}"))?;
        let addr = peer.addr.clone().context("no address saved for that device")?;
        let conn = transfer::connect(&id, &peer.fingerprint, transfer::resolve(&addr).await?).await?;
        let items = transfer::collect(std::slice::from_ref(&file))?;
        let sent = transfer::send_all(&conn, &items, 1, |_, _, _| {}).await;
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

