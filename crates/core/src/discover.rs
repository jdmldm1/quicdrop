//! Finding paired devices on the local network by themselves (mDNS / DNS-SD), so a device's address
//! never has to be typed or kept up to date on a LAN, an office network or a phone's hotspot.
//!
//! Each running receiver advertises `_quicdrop._udp` with its fingerprint; each also browses for the
//! others. What is found is only a *hint about where to try*: every connection is still pinned to the
//! paired device's certificate fingerprint, so a spoofed announcement cannot impersonate anyone.

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

const SERVICE: &str = "_quicdrop._udp.local.";

/// fingerprint -> (instance name, addresses) of devices seen on the network right now.
static LIVE: Mutex<Vec<(String, String, Vec<String>)>> = Mutex::new(Vec::new());
static DAEMON: OnceLock<Option<ServiceDaemon>> = OnceLock::new();

/// Addresses (`ip` or `ip:port`) where the device with this fingerprint was last seen, newest knowledge first.
pub fn live(fingerprint: &str) -> Vec<String> {
    LIVE.lock().unwrap().iter().find(|(f, _, _)| f == fingerprint).map(|(_, _, a)| a.clone()).unwrap_or_default()
}

fn remember(fingerprint: String, instance: String, addrs: Vec<String>) {
    let mut live = LIVE.lock().unwrap();
    live.retain(|(f, i, _)| *f != fingerprint && *i != instance);
    if !addrs.is_empty() {
        live.push((fingerprint, instance, addrs));
    }
}

fn forget(instance: &str) {
    LIVE.lock().unwrap().retain(|(_, i, _)| i != instance);
}

/// Advertise this device and start listening for the others. Safe to call more than once; it does
/// nothing (and never fails the receiver) where multicast is unavailable.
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
    let props: HashMap<String, String> = HashMap::from([("fp".to_string(), own.to_string())]);
    // No fixed address: the daemon keeps it in step with the machine's interfaces.
    let info = ServiceInfo::new(SERVICE, instance, &host, "", port, props)?.enable_addr_auto();
    daemon.register(info)?;
    let events = daemon.browse(SERVICE)?;
    let own = own.to_string();
    std::thread::Builder::new()
        .name("quicdrop-discover".into())
        .spawn(move || {
            while let Ok(event) = events.recv() {
                match event {
                    ServiceEvent::ServiceResolved(info) => {
                        let Some(fp) = info.get_property_val_str("fp").map(str::to_lowercase) else { continue };
                        if fp == own || fp.len() != 64 || !fp.bytes().all(|b| b.is_ascii_hexdigit()) {
                            continue;
                        }
                        let port = info.get_port();
                        let mut addrs: Vec<String> = info
                            .get_addresses_v4()
                            .into_iter()
                            .map(|ip| if port == crate::DEFAULT_PORT { ip.to_string() } else { format!("{ip}:{port}") })
                            .collect();
                        addrs.sort();
                        remember(fp, info.get_fullname().to_string(), addrs);
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => forget(&fullname),
                    _ => {}
                }
            }
        })
        .ok();
    Ok(daemon)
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
