//! Counters on the same network nudge each other: after a counter sends a
//! change it broadcasts a tiny UDP datagram, and the other counters of the
//! same business that hear it sync at once instead of waiting for their next
//! poll. The server stays the only source of data; a nudge carries none, so
//! a lost, blocked or forged one only means a sync happens a little later
//! (or a little sooner). Desktop only: phones need extra network
//! permissions for broadcasts, and poll instead.
#![cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))] // phones only poll

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use sha2::{Digest, Sha256};

pub const PORT: u16 = 47_291;
const MAGIC: &str = "DIWAN-NUDGE1";
/// Election and heartbeat packets (`election`): this prefix, then a body
/// sealed with the business's key, opened by `runtime`. The Main Counter's
/// heartbeat is one of them; its sender address comes from the packet
/// itself, so an address the router changed is picked up on the next beat.
pub const ELECTION_MAGIC: &[u8] = b"DIWAN-EL1";

/// Main Counters heard lately: install id → (IP address, when).
static HUBS_HEARD: Mutex<Option<HashMap<String, (std::net::IpAddr, Instant)>>> = Mutex::new(None);

/// Where the Main Counter `install` was heard in the last `within`.
pub fn hub_heard(install: &str, within: std::time::Duration) -> Option<std::net::IpAddr> {
    let heard = HUBS_HEARD.lock().ok()?;
    let (ip, at) = heard.as_ref()?.get(install)?;
    (at.elapsed() <= within).then_some(*ip)
}

pub fn remember_hub(install: String, ip: std::net::IpAddr) {
    if let Ok(mut heard) = HUBS_HEARD.lock() {
        heard.get_or_insert_with(HashMap::new).insert(install, (ip, Instant::now()));
    }
}

/// `(business tag, this install id)` while connected.
static IDENTITY: Mutex<Option<(String, String)>> = Mutex::new(None);

/// A tag that names the business without revealing its id.
fn business_tag(business_id: i64) -> String {
    let digest = Sha256::digest(format!("diwan-lan:{business_id}").as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Remembers which business this counter belongs to (None: not connected).
pub fn set_identity(business_id: Option<i64>, install_id: &str) {
    if let Ok(mut identity) = IDENTITY.lock() {
        *identity = business_id.map(|id| (business_tag(id), install_id.to_string()));
    }
}

fn identity() -> Option<(String, String)> {
    IDENTITY.lock().ok().and_then(|i| i.clone())
}

/// Whether `packet` is a nudge from another counter of this business.
fn is_nudge_for(packet: &[u8], tag: &str, own_install: &str) -> bool {
    let Ok(text) = std::str::from_utf8(packet) else { return false };
    let mut parts = text.split(' ');
    parts.next() == Some(MAGIC) && parts.next() == Some(tag) && parts.next().is_some_and(|from| from != own_install && !from.is_empty())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod net {
    use std::net::UdpSocket;
    use std::time::{Duration, Instant};

    use super::*;

    fn broadcast(message: &str) {
        let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0)) else { return };
        if socket.set_broadcast(true).is_ok() {
            let _ = socket.send_to(message.as_bytes(), ("255.255.255.255", PORT));
        }
    }

    /// Tells the other counters on this network to sync now.
    pub fn announce() {
        let Some((tag, install)) = identity() else { return };
        broadcast(&format!("{MAGIC} {tag} {install}"));
    }

    /// Sends one election packet to every counter on this network.
    pub fn broadcast_packet(body: &[u8]) {
        let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0)) else { return };
        if socket.set_broadcast(true).is_ok() {
            let mut packet = ELECTION_MAGIC.to_vec();
            packet.extend_from_slice(body);
            let _ = socket.send_to(&packet, ("255.255.255.255", PORT));
        }
    }

    /// Listens for nudges on a thread of its own and calls `on_nudge` for
    /// each one from this business, at most once a second. If the port is
    /// taken (a second copy of the app) or blocked, counters simply poll.
    pub fn spawn_listener(on_nudge: impl Fn() + Send + 'static, on_election: impl Fn(&[u8], std::net::IpAddr) + Send + 'static) {
        let spawned = std::thread::Builder::new().name("workspace-lan".into()).spawn(move || {
            let socket = match UdpSocket::bind(("0.0.0.0", PORT)) {
                Ok(socket) => socket,
                Err(e) => {
                    crate::startup_log::log(&format!("workspace: same-network nudges off ({e})"));
                    return;
                }
            };
            let mut buffer = [0u8; 1024];
            let mut last = Instant::now() - Duration::from_secs(5);
            loop {
                let Ok((len, sender)) = socket.recv_from(&mut buffer) else { continue };
                let Some((tag, install)) = identity() else { continue };
                if let Some(body) = buffer[..len].strip_prefix(ELECTION_MAGIC) {
                    on_election(body, sender.ip());
                    continue;
                }
                if is_nudge_for(&buffer[..len], &tag, &install) && last.elapsed() >= Duration::from_secs(1) {
                    last = Instant::now();
                    on_nudge();
                }
            }
        });
        if let Err(e) = spawned {
            crate::startup_log::warn(&format!("workspace: could not start the network listener: {e}"));
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
mod net {
    pub fn announce() {}
    pub fn spawn_listener(_on_nudge: impl Fn() + Send + 'static, _on_election: impl Fn(&[u8], std::net::IpAddr) + Send + 'static) {}
    pub fn broadcast_packet(_body: &[u8]) {}
}

pub use net::{announce, broadcast_packet, spawn_listener};

/// This device's IPv4 addresses on the shop network, found without sending
/// anything (a UDP "connect" only picks the route). Used to scan for the Main
/// Counter when its heartbeat does not get through.
pub fn local_ipv4() -> Option<std::net::Ipv4Addr> {
    for probe in ["10.255.255.255:9", "192.168.255.255:9", "172.31.255.255:9", "8.8.8.8:9"] {
        let Ok(socket) = std::net::UdpSocket::bind(("0.0.0.0", 0)) else { continue };
        if socket.connect(probe).is_err() {
            continue;
        }
        if let Ok(std::net::SocketAddr::V4(addr)) = socket.local_addr() {
            let ip = *addr.ip();
            if !ip.is_loopback() && !ip.is_unspecified() && ip.is_private() {
                return Some(ip);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_nudge_from_another_counter_of_the_same_business_counts() {
        let tag = business_tag(7);
        assert_ne!(tag, business_tag(8));
        let packet = format!("{MAGIC} {tag} aaaa");
        assert!(is_nudge_for(packet.as_bytes(), &tag, "bbbb"));
        assert!(!is_nudge_for(packet.as_bytes(), &tag, "aaaa"), "not our own");
        assert!(!is_nudge_for(packet.as_bytes(), &business_tag(8), "bbbb"), "not another business");
        assert!(!is_nudge_for(b"hello", &tag, "bbbb"));
        assert!(!is_nudge_for(&[0xff, 0xfe], &tag, "bbbb"));
    }

    #[test]
    fn a_main_counter_heard_is_remembered_by_its_latest_address() {
        let ip: std::net::IpAddr = "192.168.1.20".parse().unwrap();
        remember_hub("mainmain".into(), ip);
        assert_eq!(hub_heard("mainmain", std::time::Duration::from_secs(10)), Some(ip));
        remember_hub("mainmain".into(), "192.168.1.77".parse().unwrap());
        assert_eq!(hub_heard("mainmain", std::time::Duration::from_secs(10)), Some("192.168.1.77".parse().unwrap()), "a new address replaces the old one");
        assert_eq!(hub_heard("nobody", std::time::Duration::from_secs(10)), None);
    }
}
