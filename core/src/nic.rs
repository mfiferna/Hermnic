//! NIC enumeration: interfaces that are up, non-loopback, with an IPv4 address and an IPv4
//! gateway so outbound internet-bound traffic can actually route through them.
//!
//! Cross-platform via `netdev`, which supplies per-interface DNS servers on Windows (IP Helper)
//! and best-effort DNS on Linux. On Linux, loopback resolver stubs (systemd-resolved's
//! 127.0.0.53) are replaced with the real per-link upstream servers when they can be discovered.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Broad category of a network interface, used purely to pick a friendly label in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NicKind {
    Ethernet,
    Wireless,
    Other,
}

#[derive(Debug, Clone)]
pub struct NicInfo {
    /// Stable OS identifier (interface name on Linux, adapter GUID name on Windows).
    pub id: String,
    /// Friendly display name.
    pub name: String,
    pub description: String,
    pub ipv4_address: Ipv4Addr,
    /// First global IPv6 address, when the NIC also has an IPv6 gateway. Link-local
    /// addresses are excluded (they need scope ids). v6-only NICs are not yet supported;
    /// IPv4 remains the required baseline.
    pub ipv6_address: Option<Ipv6Addr>,
    /// The NIC's configured DNS servers (v4 and global v6). May be empty — the resolver
    /// then reports "no DNS servers configured" and the user sets an override.
    pub dns_servers: Vec<IpAddr>,
    pub kind: NicKind,
}


/// Where outbound proxy/DNS sockets are pinned. On Linux the source-address bind alone
/// does NOT force the egress interface (weak host model - the destination route decides),
/// so we additionally set SO_BINDTODEVICE with the kernel interface name. Windows uses a
/// strong host send model where the source-address bind already pins the interface.
#[derive(Debug, Clone)]
pub struct Egress {
    pub address: Ipv4Addr,
    /// Global IPv6 source address, when the NIC has usable IPv6. Enables AAAA
    /// resolution and v6 outbound connections; None keeps the proxy v4-only.
    pub address_v6: Option<Ipv6Addr>,
    /// Kernel interface name for SO_BINDTODEVICE (Linux only; None elsewhere).
    pub device: Option<String>,
}

impl From<Ipv4Addr> for Egress {
    fn from(address: Ipv4Addr) -> Egress {
        Egress { address, address_v6: None, device: None }
    }
}

impl NicInfo {
    pub fn egress(&self) -> Egress {
        Egress {
            address: self.ipv4_address,
            address_v6: self.ipv6_address,
            #[cfg(target_os = "linux")]
            device: Some(self.id.clone()),
            #[cfg(not(target_os = "linux"))]
            device: None,
        }
    }
}

/// Best-effort SO_BINDTODEVICE. Unprivileged since Linux 5.7; on older kernels this
/// fails with EPERM and we silently keep the source-address-only bind (old behavior).
#[cfg(target_os = "linux")]
pub fn pin_to_device(socket: &impl std::os::fd::AsFd, device: Option<&str>) {
    if let Some(device) = device {
        let _ = socket2::SockRef::from(socket).bind_device(Some(device.as_bytes()));
    }
}

#[cfg(not(target_os = "linux"))]
pub fn pin_to_device<T>(_socket: &T, _device: Option<&str>) {}

/// Enumerates usable NICs, sorted by display name (case-insensitive).
pub fn usable_nics() -> Vec<NicInfo> {
    let mut result: Vec<NicInfo> = Vec::new();
    for iface in netdev::get_interfaces() {
        if !iface.is_up() || iface.is_loopback() {
            continue;
        }
        let Some(ipv4) = iface.ipv4.first().map(|net| net.addr()) else {
            continue;
        };
        let has_ipv4_gateway = iface
            .gateway
            .as_ref()
            .map(|gw| gw.ipv4.iter().any(|a| *a != Ipv4Addr::UNSPECIFIED))
            .unwrap_or(false);
        if !has_ipv4_gateway {
            continue;
        }
        let dns_servers = effective_dns_servers(&iface);
        let name = iface.friendly_name.clone().unwrap_or_else(|| iface.name.clone());
        result.push(NicInfo {
            id: iface.name.clone(),
            name,
            description: iface.description.clone().unwrap_or_default(),
            ipv4_address: ipv4,
            ipv6_address: usable_ipv6(&iface),
            dns_servers,
            kind: classify_kind(iface.if_type),
        });
    }
    result.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    result
}


/// First global unicast IPv6 address, only when the NIC also has an IPv6 gateway.
/// Prefers 2000::/3 (GUA); falls back to ULA (fc00::/7) which is at least routable
/// on the local site. Link-local is never returned.
fn usable_ipv6(iface: &netdev::Interface) -> Option<Ipv6Addr> {
    let has_v6_gateway = iface
        .gateway
        .as_ref()
        .map(|gw| gw.ipv6.iter().any(|a| !a.is_unspecified()))
        .unwrap_or(false);
    if !has_v6_gateway {
        return None;
    }
    let addrs: Vec<Ipv6Addr> = iface.ipv6.iter().map(|net| net.addr()).collect();
    let is_gua = |a: &Ipv6Addr| (a.segments()[0] & 0xE000) == 0x2000;
    let is_ula = |a: &Ipv6Addr| (a.segments()[0] & 0xFE00) == 0xFC00;
    addrs.iter().copied().find(is_gua).or_else(|| addrs.iter().copied().find(is_ula))
}

fn classify_kind(if_type: netdev::interface::InterfaceType) -> NicKind {
    use netdev::interface::InterfaceType as T;
    match if_type {
        T::Wireless80211 => NicKind::Wireless,
        T::Ethernet | T::Ethernet3Megabit | T::FastEthernetT | T::FastEthernetFx | T::GigabitEthernet => {
            NicKind::Ethernet
        }
        _ => NicKind::Other,
    }
}


/// Loopback stubs are handled separately; IPv6 link-local servers (RA-advertised
/// fe80:: resolvers) are excluded because they need scope ids we don't track.
fn is_usable_dns_server(addr: &IpAddr) -> bool {
    match addr {
        IpAddr::V4(_) => true,
        IpAddr::V6(v6) => (v6.segments()[0] & 0xFFC0) != 0xFE80,
    }
}

fn effective_dns_servers(iface: &netdev::Interface) -> Vec<IpAddr> {
    let reported: Vec<IpAddr> = iface
        .dns_servers
        .iter()
        .copied()
        .filter(is_usable_dns_server)
        .collect();

    #[cfg(target_os = "linux")]
    {
        // A loopback resolver (systemd-resolved's 127.0.0.53 stub) can't be queried through
        // a socket bound to the NIC's own address without defeating the whole point of
        // per-NIC DNS, so replace it with the real per-link upstream servers if we can.
        let only_loopback = reported.iter().all(|a| a.is_loopback());
        if reported.is_empty() || only_loopback {
            if let Some(link_servers) = linux::per_link_dns(&iface.name) {
                if !link_servers.is_empty() {
                    return link_servers;
                }
            }
            if let Some(global) = linux::resolved_upstream_dns() {
                if !global.is_empty() {
                    return global;
                }
            }
            // Nothing usable: return only non-loopback entries (possibly empty). The
            // resolver's "set a DNS override" error is the first-class fallback.
            return reported.into_iter().filter(|a| !a.is_loopback()).collect();
        }
        // Keep non-loopback servers only.
        return reported.into_iter().filter(|a| !a.is_loopback()).collect();
    }

    #[cfg(not(target_os = "linux"))]
    reported
}

#[cfg(target_os = "linux")]
mod linux {
    use std::net::IpAddr;
    use std::process::Command;

    /// Per-link upstream DNS via `resolvectl dns <ifname>`, e.g.
    /// `Link 2 (eth0): 192.168.1.1 fd00::1`.
    pub fn per_link_dns(ifname: &str) -> Option<Vec<IpAddr>> {
        let output = Command::new("resolvectl").args(["dns", ifname]).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let after_colon = text.split_once(':').map(|(_, rest)| rest).unwrap_or(&text);
        Some(parse_addresses(after_colon))
    }

    /// Global upstream servers that systemd-resolved forwards to, from its generated
    /// resolv.conf (not the 127.0.0.53 stub file).
    pub fn resolved_upstream_dns() -> Option<Vec<IpAddr>> {
        let text = std::fs::read_to_string("/run/systemd/resolve/resolv.conf").ok()?;
        let mut servers = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("nameserver") {
                if let Ok(addr) = rest.trim().parse::<IpAddr>() {
                    if !addr.is_loopback() && super::is_usable_dns_server(&addr) {
                        servers.push(addr);
                    }
                }
            }
        }
        Some(servers)
    }

    fn parse_addresses(text: &str) -> Vec<IpAddr> {
        text.split_whitespace()
            .filter_map(|token| token.parse::<IpAddr>().ok())
            .filter(|a| !a.is_loopback() && super::is_usable_dns_server(a))
            .collect()
    }
}
