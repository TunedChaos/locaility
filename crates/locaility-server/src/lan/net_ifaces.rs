// crates/locaility-server/src/lan/net_ifaces.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! LAN interface enumeration and private-address policy for the mDNS/DNS-SD
//! advertisement path. Only loopback, RFC 1918, link-local, CGNAT, ULA, and
//! documentation test blocks are treated as LAN-reachable; public internet
//! addresses are rejected unless explicitly allow-listed via CIDR.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// A single OS network interface with its assigned v4/v6 addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanInterface {
    pub name: String,
    pub index: u32,
    pub v4: Vec<[u8; 4]>,
    pub v6: Vec<[u8; 16]>,
}

/// Interface names that are never valid LAN advertisement targets.
pub fn is_excluded_iface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == "lo" || lower == "lo0" {
        return true;
    }
    const PREFIXES: &[&str] = &["docker", "veth", "br-", "virbr", "utun", "tun"];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Filter enumerated interfaces down to LAN candidates. Excluded names are
/// always dropped; interfaces without any v4/v6 address are always dropped;
/// when `explicit` is non-empty only case-insensitive name matches survive.
pub fn filter_lan_interfaces(available: &[LanInterface], explicit: &[String]) -> Vec<LanInterface> {
    available
        .iter()
        .filter(|iface| !is_excluded_iface_name(&iface.name))
        .filter(|iface| !iface.v4.is_empty() || !iface.v6.is_empty())
        .filter(|iface| {
            if explicit.is_empty() {
                return true;
            }
            explicit.iter().any(|e| e.eq_ignore_ascii_case(&iface.name))
        })
        .cloned()
        .collect()
}

/// Enumerate OS interfaces and apply the LAN filter using pure safe Rust
/// (`ip -o addr show up` on Linux, `/sbin/ifconfig` on macOS, with a
/// non-blocking UDP route probe fallback across all platforms).
pub fn select_lan_interfaces(explicit: &[String]) -> Vec<LanInterface> {
    let available = enumerate_interfaces();
    filter_lan_interfaces(&available, explicit)
}

fn enumerate_interfaces() -> Vec<LanInterface> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("ip")
            .args(["-o", "addr", "show", "up"])
            .output()
        {
            if out.status.success() {
                let parsed = parse_linux_ip_o_addr(&String::from_utf8_lossy(&out.stdout));
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/sbin/ifconfig").output() {
            if out.status.success() {
                let parsed = parse_macos_ifconfig(&String::from_utf8_lossy(&out.stdout));
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
    }
    udp_route_fallback()
}

fn udp_route_fallback() -> Vec<LanInterface> {
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else {
        return Vec::new();
    };
    if sock.connect("192.0.2.1:80").is_err() {
        return Vec::new();
    }
    match sock.local_addr() {
        Ok(addr) => match addr.ip() {
            IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => vec![LanInterface {
                name: "lan0".to_string(),
                index: 1,
                v4: vec![v4.octets()],
                v6: Vec::new(),
            }],
            _ => Vec::new(),
        },
        Err(_) => Vec::new(),
    }
}

/// Parse `ip -o addr show up` output lines into grouped `LanInterface` entries.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_linux_ip_o_addr(output: &str) -> Vec<LanInterface> {
    use std::collections::BTreeMap;

    type IfaceAddrs = (String, Vec<[u8; 4]>, Vec<[u8; 16]>);
    let mut by_index: BTreeMap<u32, IfaceAddrs> = BTreeMap::new();
    for line in output.lines() {
        let mut toks = line.split_whitespace();
        let Some(idx_raw) = toks.next() else {
            continue;
        };
        let Ok(index) = idx_raw.trim_end_matches(':').parse::<u32>() else {
            continue;
        };
        let Some(raw_name) = toks.next() else {
            continue;
        };
        let name = raw_name
            .split('@')
            .next()
            .unwrap_or(raw_name)
            .trim_end_matches(':')
            .to_string();
        let Some(family) = toks.next() else {
            continue;
        };
        let Some(cidr) = toks.next() else {
            continue;
        };
        let ip_str = cidr.split('/').next().unwrap_or(cidr).trim();
        match family {
            "inet" => {
                if let Ok(v4) = ip_str.parse::<Ipv4Addr>() {
                    if !v4.is_loopback() && !v4.is_unspecified() {
                        let slot = by_index
                            .entry(index)
                            .or_insert_with(|| (name, Vec::new(), Vec::new()));
                        let oct = v4.octets();
                        if !slot.1.contains(&oct) {
                            slot.1.push(oct);
                        }
                    }
                }
            }
            "inet6" => {
                let clean = ip_str.split('%').next().unwrap_or(ip_str);
                if let Ok(v6) = clean.parse::<Ipv6Addr>() {
                    if !v6.is_loopback() && !v6.is_unspecified() {
                        let slot = by_index
                            .entry(index)
                            .or_insert_with(|| (name, Vec::new(), Vec::new()));
                        let oct = v6.octets();
                        if !slot.2.contains(&oct) {
                            slot.2.push(oct);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    by_index
        .into_iter()
        .map(|(index, (name, v4, v6))| LanInterface {
            name,
            index,
            v4,
            v6,
        })
        .collect()
}

/// Parse `/sbin/ifconfig` output blocks into `LanInterface` entries.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn parse_macos_ifconfig(output: &str) -> Vec<LanInterface> {
    let mut out: Vec<LanInterface> = Vec::new();
    let mut current: Option<LanInterface> = None;
    let mut current_active = false;
    let mut next_index: u32 = 1;

    for line in output.lines() {
        let starts_header = !line.is_empty()
            && !line.starts_with(' ')
            && !line.starts_with('\t')
            && line.contains(": ");
        if starts_header {
            if let Some(iface) = current.take() {
                if current_active && (!iface.v4.is_empty() || !iface.v6.is_empty()) {
                    out.push(iface);
                }
            }
            let Some((raw_name, rest)) = line.split_once(':') else {
                current_active = false;
                continue;
            };
            let flags_str = rest
                .split('<')
                .nth(1)
                .and_then(|s| s.split('>').next())
                .unwrap_or("");
            let is_up = flags_str.split(',').any(|f| f.trim() == "UP");
            let is_loopback = flags_str.split(',').any(|f| f.trim() == "LOOPBACK");
            current_active = is_up && !is_loopback;
            let idx = next_index;
            next_index = next_index.saturating_add(1);
            current = Some(LanInterface {
                name: raw_name.trim().to_string(),
                index: idx,
                v4: Vec::new(),
                v6: Vec::new(),
            });
            continue;
        }
        if !current_active {
            continue;
        }
        let Some(iface) = current.as_mut() else {
            continue;
        };
        let mut toks = line.split_whitespace();
        match toks.next() {
            Some("inet") => {
                if let Some(ip_str) = toks.next() {
                    if let Ok(v4) = ip_str.parse::<Ipv4Addr>() {
                        if !v4.is_loopback() && !v4.is_unspecified() {
                            let oct = v4.octets();
                            if !iface.v4.contains(&oct) {
                                iface.v4.push(oct);
                            }
                        }
                    }
                }
            }
            Some("inet6") => {
                if let Some(ip_str) = toks.next() {
                    let clean = ip_str.split('%').next().unwrap_or(ip_str);
                    if let Ok(v6) = clean.parse::<Ipv6Addr>() {
                        if !v6.is_loopback() && !v6.is_unspecified() {
                            let oct = v6.octets();
                            if !iface.v6.contains(&oct) {
                                iface.v6.push(oct);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(iface) = current {
        if current_active && (!iface.v4.is_empty() || !iface.v6.is_empty()) {
            out.push(iface);
        }
    }
    out
}

/// True when `ip` belongs to a LAN-reachable range (loopback, RFC 1918,
/// link-local, CGNAT/Tailscale, IPv6 ULA, documentation test blocks) or matches
/// one of the explicit `ip/prefix` CIDRs in `extra_cidrs`.
pub fn is_allowed_lan_ip(ip: IpAddr, extra_cidrs: &[String]) -> bool {
    match ip {
        IpAddr::V4(v4) => is_allowed_v4(v4, extra_cidrs),
        IpAddr::V6(v6) => is_allowed_v6(v6, extra_cidrs),
    }
}

fn is_allowed_v4(ip: Ipv4Addr, extra_cidrs: &[String]) -> bool {
    let o = ip.octets();
    if ip.is_loopback() {
        return true;
    }
    // RFC 1918 private ranges.
    if o[0] == 10 {
        return true;
    }
    if o[0] == 172 && (16..=31).contains(&o[1]) {
        return true;
    }
    if o[0] == 192 && o[1] == 168 {
        return true;
    }
    // Link-local.
    if o[0] == 169 && o[1] == 254 {
        return true;
    }
    // CGNAT / Tailscale 100.64.0.0/10.
    if o[0] == 100 && (64..=127).contains(&o[1]) {
        return true;
    }
    // RFC 5737 / RFC 3849 documentation test blocks.
    if (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
    {
        return true;
    }
    extra_cidrs.iter().any(|cidr| v4_in_cidr(ip, cidr))
}

fn is_allowed_v6(ip: Ipv6Addr, extra_cidrs: &[String]) -> bool {
    if ip.is_loopback() {
        return true;
    }
    let seg = ip.segments();
    // Link-local fe80::/10.
    if seg[0] & 0xFFC0 == 0xFE80 {
        return true;
    }
    // Unique local addresses fc00::/7.
    if (seg[0] & 0xFE00) == 0xFC00 {
        return true;
    }
    // Documentation prefix 2001:db8::/32.
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return true;
    }
    extra_cidrs.iter().any(|cidr| v6_in_cidr(ip, cidr))
}

fn v4_in_cidr(ip: Ipv4Addr, cidr: &str) -> bool {
    let Some((addr_part, prefix_part)) = cidr.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix_part.trim().parse::<u32>() else {
        return false;
    };
    if prefix > 32 {
        return false;
    }
    let Ok(base) = addr_part.trim().parse::<Ipv4Addr>() else {
        return false;
    };
    let ip_bits = u32::from_be_bytes(ip.octets());
    let base_bits = u32::from_be_bytes(base.octets());
    if prefix == 0 {
        return true;
    }
    let mask = !0u32 << (32 - prefix);
    ip_bits & mask == base_bits & mask
}

fn v6_in_cidr(ip: Ipv6Addr, cidr: &str) -> bool {
    let Some((addr_part, prefix_part)) = cidr.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix_part.trim().parse::<u32>() else {
        return false;
    };
    if prefix > 128 {
        return false;
    }
    let Ok(base) = addr_part.trim().parse::<Ipv6Addr>() else {
        return false;
    };
    let ip_bits = u128::from_be_bytes(ip.octets());
    let base_bits = u128::from_be_bytes(base.octets());
    if prefix == 0 {
        return true;
    }
    let mask = u128::MAX << (128 - prefix);
    ip_bits & mask == base_bits & mask
}
