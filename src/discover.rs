//! mDNS advertisement and browse. This is the only LAN-specific piece.
//! A later rendezvous server can replace it without changing session frames.

use crate::proto::SERVICE_TYPE;
use anyhow::{Context, Result};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use tokio::sync::mpsc;

#[derive(Clone, Debug)]
pub struct PeerView {
    pub device_id: [u8; 16],
    pub name: String,
    pub addr: SocketAddr,
}

pub struct Discovery {
    daemon: ServiceDaemon,
    fullname: Option<String>,
}

impl Discovery {
    pub fn start(
        device_id: [u8; 16],
        name: &str,
        port: u16,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Vec<PeerView>>)> {
        let daemon = ServiceDaemon::new().context("starting mDNS")?;
        let fullname = register(&daemon, device_id, name, port)?;
        let receiver = daemon.browse(SERVICE_TYPE).context("browsing for peers")?;
        let (tx, rx) = mpsc::unbounded_channel();
        let self_id = device_id;
        std::thread::spawn(move || {
            let mut peers: HashMap<String, PeerView> = HashMap::new();
            while let Ok(event) = receiver.recv() {
                match event {
                    ServiceEvent::ServiceResolved(info) => {
                        if let Some(peer) = peer_from_info(&info) {
                            if peer.device_id == self_id {
                                continue;
                            }
                            peers.insert(info.get_fullname().to_string(), peer);
                            if tx.send(sorted(&peers)).is_err() {
                                break;
                            }
                        }
                    }
                    ServiceEvent::ServiceRemoved(_ty, fullname) => {
                        peers.remove(&fullname);
                        if tx.send(sorted(&peers)).is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
        });
        Ok((
            Self {
                daemon,
                fullname: Some(fullname),
            },
            rx,
        ))
    }

    pub fn set_name(&mut self, device_id: [u8; 16], name: &str, port: u16) -> Result<()> {
        if let Some(fullname) = self.fullname.take() {
            let _ = self.daemon.unregister(&fullname);
        }
        self.fullname = Some(register(&self.daemon, device_id, name, port)?);
        Ok(())
    }

}

fn register(daemon: &ServiceDaemon, device_id: [u8; 16], name: &str, port: u16) -> Result<String> {
    let instance = instance_name(name, &device_id);
    let host = format!("{}.local.", hex::encode(&device_id[..6]));
    let id = hex::encode(device_id);
    let nm = txt_name(name);
    let info = ServiceInfo::new(
        SERVICE_TYPE,
        &instance,
        &host,
        "",
        port,
        &[("id", id.as_str()), ("nm", nm.as_str())][..],
    )
    .context("mDNS service info")?
    .enable_addr_auto();
    let fullname = info.get_fullname().to_string();
    daemon.register(info).context("registering mDNS service")?;
    Ok(fullname)
}

fn peer_from_info(info: &ServiceInfo) -> Option<PeerView> {
    let id = info.get_property_val_str("id")?;
    let device_id = parse_id(id)?;
    let name = info
        .get_property_val_str("nm")
        .unwrap_or("Reach")
        .to_string();
    let addr = pick_addr(info)?;
    Some(PeerView {
        device_id,
        name,
        addr,
    })
}

fn pick_addr(info: &ServiceInfo) -> Option<SocketAddr> {
    let port = info.get_port();
    let addresses: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
    let ip = addresses
        .iter()
        .copied()
        .find(|ip| ip.is_ipv4() && !ip.is_loopback() && !is_link_local(*ip))
        .or_else(|| addresses.iter().copied().find(|ip| ip.is_ipv4()))
        .or_else(|| addresses.first().copied())?;
    Some(SocketAddr::new(ip, port))
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 169 && v4.octets()[1] == 254,
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

fn parse_id(text: &str) -> Option<[u8; 16]> {
    let bytes = hex::decode(text).ok()?;
    if bytes.len() != 16 {
        return None;
    }
    let mut id = [0u8; 16];
    id.copy_from_slice(&bytes);
    Some(id)
}

fn sorted(peers: &HashMap<String, PeerView>) -> Vec<PeerView> {
    let mut list: Vec<_> = peers.values().cloned().collect();
    list.sort_by(|a, b| a.name.cmp(&b.name).then(a.addr.cmp(&b.addr)));
    list
}

fn instance_name(name: &str, id: &[u8; 16]) -> String {
    let clean: String = name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .take(20)
        .collect();
    let clean = if clean.is_empty() { "Reach".into() } else { clean };
    format!("{clean}-{}", &hex::encode(&id[..4]))
}

fn txt_name(name: &str) -> String {
    name.chars().filter(|ch| !ch.is_control()).take(64).collect()
}
