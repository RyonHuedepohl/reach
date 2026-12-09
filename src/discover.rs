//! mDNS advertisement and browse. This is the only LAN-specific piece.
//! A later rendezvous server can replace it without changing session frames.

use crate::proto::SERVICE_TYPE;
use anyhow::{Context, Result};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tokio::sync::mpsc;

#[derive(Clone, Debug)]
pub struct PeerView {
    pub device_id: [u8; 16],
    pub name: String,
    /// Best address to show and try first.
    pub addr: SocketAddr,
    /// Dial order, best first. Always includes `addr` when non-empty.
    pub candidates: Vec<SocketAddr>,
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
        hide_virtual_interfaces(&daemon);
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

/// Addresses this computer should show for a direct connection.
pub fn lan_endpoints(port: u16) -> Vec<SocketAddr> {
    advertise_v4()
        .into_iter()
        .map(|ip| SocketAddr::new(IpAddr::V4(ip), port))
        .collect()
}

fn register(daemon: &ServiceDaemon, device_id: [u8; 16], name: &str, port: u16) -> Result<String> {
    let instance = instance_name(name, &device_id);
    let host = format!("{}.local.", hex::encode(&device_id[..6]));
    let id = hex::encode(device_id);
    let nm = txt_name(name);
    let ips = advertise_v4();
    let ip_list = ips
        .iter()
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut info = ServiceInfo::new(
        SERVICE_TYPE,
        &instance,
        &host,
        ip_list.as_str(),
        port,
        &[("id", id.as_str()), ("nm", nm.as_str())][..],
    )
    .context("mDNS service info")?;
    if ips.is_empty() {
        info = info.enable_addr_auto();
    }
    tracing::info!(port, addresses = %ip_list, "advertising on the local network");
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
    let port = info.get_port();
    let local = local_prefixes();
    let candidates = rank_addrs(info.get_addresses().iter().copied(), &local)
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect::<Vec<_>>();
    let addr = *candidates.first()?;
    Some(PeerView {
        device_id,
        name,
        addr,
        candidates,
    })
}

fn hide_virtual_interfaces(daemon: &ServiceDaemon) {
    let names: Vec<String> = interfaces()
        .into_iter()
        .filter(|iface| is_virtual_interface(&iface.name))
        .map(|iface| iface.name)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    for name in names {
        if let Err(err) = daemon.disable_interface(name.as_str()) {
            tracing::warn!(interface = %name, "could not hide virtual adapter from discovery: {err:#}");
        }
    }
}

fn advertise_v4() -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = interfaces()
        .iter()
        .filter_map(usable_v4)
        .map(|(ip, _mask)| ip)
        .collect();
    ips.sort();
    ips.dedup();
    ips
}

fn local_prefixes() -> Vec<V4Prefix> {
    interfaces()
        .iter()
        .filter_map(usable_v4)
        .map(|(ip, mask)| V4Prefix::new(ip, mask))
        .collect()
}

fn interfaces() -> Vec<if_addrs::Interface> {
    if_addrs::get_if_addrs().unwrap_or_default()
}

fn usable_v4(iface: &if_addrs::Interface) -> Option<(Ipv4Addr, Ipv4Addr)> {
    if iface.is_loopback() || is_virtual_interface(&iface.name) {
        return None;
    }
    match &iface.addr {
        if_addrs::IfAddr::V4(v4) => {
            if v4.ip.is_loopback() || v4.ip.is_unspecified() || is_link_local_v4(v4.ip) {
                return None;
            }
            Some((v4.ip, v4.netmask))
        }
        if_addrs::IfAddr::V6(_) => None,
    }
}

fn is_virtual_interface(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    const PARTS: &[&str] = &[
        "vethernet",
        "hyper-v",
        "wsl",
        "virtualbox",
        "vmware",
        "vbox",
        "bluetooth",
        "loopback",
        "teredo",
        "isatap",
        "npcap",
        "tunnel",
        "pseudo",
        "default switch",
        "wi-fi direct",
        "local area connection*",
        "wan miniport",
    ];
    PARTS.iter().any(|part| n.contains(part))
}

#[derive(Clone, Copy, Debug)]
struct V4Prefix {
    ip: Ipv4Addr,
    network: u32,
    bits: u8,
}

impl V4Prefix {
    fn new(ip: Ipv4Addr, mask: Ipv4Addr) -> Self {
        let bits = u32::from(mask).leading_ones().min(32) as u8;
        let network = u32::from(ip) & mask_from_bits(bits);
        Self { ip, network, bits }
    }

    fn contains(self, ip: Ipv4Addr) -> bool {
        if self.bits == 0 {
            return false;
        }
        (u32::from(ip) & mask_from_bits(self.bits)) == self.network
    }
}

fn mask_from_bits(bits: u8) -> u32 {
    if bits == 0 {
        0
    } else if bits >= 32 {
        u32::MAX
    } else {
        u32::MAX << (32 - bits)
    }
}

fn rank_addrs(addrs: impl IntoIterator<Item = IpAddr>, local: &[V4Prefix]) -> Vec<IpAddr> {
    let addrs: Vec<IpAddr> = addrs.into_iter().collect();
    let own: std::collections::HashSet<Ipv4Addr> = local.iter().map(|prefix| prefix.ip).collect();
    let mut v4: Vec<Ipv4Addr> = addrs
        .iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4)
                if !v4.is_unspecified()
                    && !v4.is_loopback()
                    && !is_link_local_v4(*v4)
                    && !own.contains(v4) =>
            {
                Some(*v4)
            }
            _ => None,
        })
        .collect();
    v4.sort();
    v4.dedup();
    v4.sort_by(|a, b| {
        score(*b, local)
            .cmp(&score(*a, local))
            .then_with(|| a.cmp(b))
    });
    if !v4.is_empty() {
        return v4.into_iter().map(IpAddr::V4).collect();
    }
    let mut rest: Vec<IpAddr> = addrs
        .into_iter()
        .filter(|ip| !ip.is_unspecified() && !is_link_local(*ip) && !ip.is_loopback())
        .collect();
    rest.sort();
    rest.dedup();
    rest
}

fn score(ip: Ipv4Addr, local: &[V4Prefix]) -> u32 {
    let mut best = if is_private_v4(ip) { 100 } else { 10 };
    for prefix in local {
        if prefix.contains(ip) {
            best = best.max(1_000 + u32::from(prefix.bits));
        }
    }
    best
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 || (o[0] == 172 && (16..32).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

fn is_link_local_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 169 && o[1] == 254
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_link_local_v4(v4),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn prefix(ip: &str, mask: &str) -> V4Prefix {
        V4Prefix::new(ip.parse().unwrap(), mask.parse().unwrap())
    }

    #[test]
    fn prefers_the_shared_subnet_over_a_virtual_nat() {
        let local = vec![prefix("192.168.80.10", "255.255.255.0")];
        let ranked = rank_addrs(
            [
                IpAddr::from(Ipv4Addr::new(172, 22, 112, 4)),
                IpAddr::from(Ipv4Addr::new(192, 168, 80, 2)),
                IpAddr::from(Ipv4Addr::new(169, 254, 1, 1)),
                IpAddr::from(Ipv4Addr::new(127, 0, 0, 1)),
            ],
            &local,
        );
        assert_eq!(ranked[0], IpAddr::from(Ipv4Addr::new(192, 168, 80, 2)));
        assert!(!ranked.iter().any(|ip| ip.to_string().starts_with("169.254.")));
        assert!(!ranked.iter().any(|ip| ip.is_loopback()));
    }

    #[test]
    fn longer_shared_prefix_beats_a_wide_private_network() {
        let local = vec![
            prefix("192.168.1.20", "255.255.255.0"),
            prefix("10.0.0.5", "255.0.0.0"),
        ];
        let ranked = rank_addrs(
            [
                IpAddr::from(Ipv4Addr::new(10, 1, 2, 3)),
                IpAddr::from(Ipv4Addr::new(192, 168, 1, 50)),
            ],
            &local,
        );
        assert_eq!(
            ranked,
            vec![
                IpAddr::from(Ipv4Addr::new(192, 168, 1, 50)),
                IpAddr::from(Ipv4Addr::new(10, 1, 2, 3)),
            ]
        );
    }

    #[test]
    fn does_not_dial_this_computer() {
        let local = vec![prefix("192.168.80.2", "255.255.255.0")];
        let ranked = rank_addrs(
            [
                IpAddr::from(Ipv4Addr::new(192, 168, 80, 2)),
                IpAddr::from(Ipv4Addr::new(192, 168, 80, 3)),
            ],
            &local,
        );
        assert_eq!(ranked, vec![IpAddr::from(Ipv4Addr::new(192, 168, 80, 3))]);
    }

    #[test]
    fn virtual_adapter_names_are_not_advertised() {
        assert!(is_virtual_interface("vEthernet (Default Switch)"));
        assert!(is_virtual_interface("Bluetooth Network Connection"));
        assert!(is_virtual_interface("VMware Network Adapter VMnet8"));
        assert!(is_virtual_interface("Local Area Connection* 1"));
        assert!(!is_virtual_interface("Ethernet"));
        assert!(!is_virtual_interface("Wi-Fi"));
    }
}
