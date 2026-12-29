//! What is found is only a hint about where to try: every connection is still pinned to the paired device's
//! certificate, so a spoofed announcement cannot impersonate anyone.

use crate::{identity::is_fingerprint, DEFAULT_PORT};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

const SERVICE: &str = "_quicdrop._udp.local.";

struct Sighting {
    fingerprint: String,
    /// Its mDNS instance name, which is all a goodbye message carries.
    instance: String,
    addrs: Vec<String>,
}

static LIVE: Mutex<Vec<Sighting>> = Mutex::new(Vec::new());
static DAEMON: OnceLock<Option<ServiceDaemon>> = OnceLock::new();

pub fn live(fingerprint: &str) -> Vec<String> {
    let live = LIVE.lock().unwrap();
    live.iter().find(|s| s.fingerprint == fingerprint).map(|s| s.addrs.clone()).unwrap_or_default()
}

fn remember(fingerprint: String, instance: String, addrs: Vec<String>) {
    let mut live = LIVE.lock().unwrap();
    live.retain(|s| s.fingerprint != fingerprint && s.instance != instance);
    if !addrs.is_empty() {
        live.push(Sighting { fingerprint, instance, addrs });
    }
}

fn forget(instance: &str) {
    LIVE.lock().unwrap().retain(|s| s.instance != instance);
}

/// Never fails the receiver: it does nothing where multicast is unavailable.
pub fn start(own_fingerprint: &str, port: u16) {
    DAEMON.get_or_init(|| match launch(own_fingerprint, port) {
        Ok(daemon) => Some(daemon),
        Err(e) => {
            tracing::warn!("local-network discovery is off: {e}");
            None
        }
    });
}

fn launch(own: &str, port: u16) -> Result<ServiceDaemon, mdns_sd::Error> {
    let daemon = ServiceDaemon::new()?;
    let instance = &own[..own.len().min(32)];
    let host = format!("qd-{}.local.", &own[..own.len().min(12)]);
    let props = HashMap::from([("fp".to_string(), own.to_string())]);
    // No fixed address: the daemon keeps it in step with the machine's interfaces.
    let info = ServiceInfo::new(SERVICE, instance, &host, "", port, props)?.enable_addr_auto();
    daemon.register(info)?;
    let events = daemon.browse(SERVICE)?;
    let own = own.to_string();
    let listen = move || {
        while let Ok(event) = events.recv() {
            match event {
                ServiceEvent::ServiceResolved(info) => note(&info, &own),
                ServiceEvent::ServiceRemoved(_, instance) => forget(&instance),
                _ => {}
            }
        }
    };
    let _ = std::thread::Builder::new().name("quicdrop-discover".into()).spawn(listen);
    Ok(daemon)
}

fn note(info: &ServiceInfo, own: &str) {
    let Some(fingerprint) = info.get_property_val_str("fp").map(str::to_lowercase) else { return };
    if fingerprint == own || !is_fingerprint(&fingerprint) {
        return;
    }
    let port = info.get_port();
    let mut addrs: Vec<String> = info
        .get_addresses_v4()
        .into_iter()
        .map(|ip| if port == DEFAULT_PORT { ip.to_string() } else { format!("{ip}:{port}") })
        .collect();
    addrs.sort();
    remember(fingerprint, info.get_fullname().to_string(), addrs);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_seen_replaces_older_sightings_and_can_be_forgotten() {
        let fp = "ab".repeat(32);
        remember(fp.clone(), "x._quicdrop._udp.local.".into(), vec!["10.0.0.5".into()]);
        assert_eq!(live(&fp), vec!["10.0.0.5"]);
        remember(fp.clone(), "x._quicdrop._udp.local.".into(), vec!["10.0.0.9".into()]);
        assert_eq!(live(&fp), vec!["10.0.0.9"]);
        forget("x._quicdrop._udp.local.");
        assert!(live(&fp).is_empty());
    }
}
