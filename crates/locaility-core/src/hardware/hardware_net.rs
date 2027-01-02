// crates/locaility-core/src/hardware/hardware_net.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 4 Mode B network link-speed probing (`net_max_mbps`, `net_kind`)
//! and `1GbE` / `Wi-Fi` vs `10GbE+` sharding bottleneck classification.

/// Probe the fastest active non-loopback network interface speed in Mbps and
/// medium kind (`"ethernet"`, `"wifi"`, `"overlay"`). Honors optional
/// `LOCAILITY_NET_SPEED_MBPS` (`"<mbps>"` or `"<mbps>:<kind>"`) for CI fixtures.
pub fn probe_active_lan_link() -> (Option<u64>, Option<String>) {
    if let Ok(raw) = std::env::var("LOCAILITY_NET_SPEED_MBPS") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let (num_s, kind_s) = match trimmed.split_once(':') {
                Some((n, k)) => (n.trim(), Some(k.trim().to_ascii_lowercase())),
                None => (trimmed, None),
            };
            if let Ok(mbps) = num_s.parse::<u64>() {
                if mbps > 0 {
                    let kind = kind_s
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "ethernet".to_string());
                    return (Some(mbps), Some(kind));
                }
            }
        }
    }
    probe_os_lan_link()
}

#[cfg(target_os = "linux")]
fn probe_os_lan_link() -> (Option<u64>, Option<String>) {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return (None, None);
    };
    let mut best_wired: Option<(u64, String)> = None;
    let mut saw_wifi_up: Option<u64> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "lo"
            || name.starts_with("docker")
            || name.starts_with("veth")
            || name.starts_with("br-")
            || name.starts_with("virbr")
        {
            continue;
        }
        let path = entry.path();
        let state = std::fs::read_to_string(path.join("operstate"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if state != "up" && state != "unknown" {
            continue;
        }
        let is_wifi = path.join("wireless").exists() || path.join("phy80211").exists();
        let is_overlay =
            name.starts_with("tailscale") || name.starts_with("wg") || name.starts_with("tun");
        let speed = std::fs::read_to_string(path.join("speed"))
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&v| v > 0)
            .map(|v| v as u64);
        if is_wifi {
            let s = speed.unwrap_or(600);
            saw_wifi_up = Some(saw_wifi_up.map_or(s, |prev| prev.max(s)));
            continue;
        }
        if let Some(mbps) = speed {
            let kind = if is_overlay { "overlay" } else { "ethernet" }.to_string();
            if best_wired.as_ref().is_none_or(|(b, _)| mbps > *b) {
                best_wired = Some((mbps, kind));
            }
        }
    }
    if let Some((mbps, kind)) = best_wired {
        return (Some(mbps), Some(kind));
    }
    if let Some(wifi_mbps) = saw_wifi_up {
        return (Some(wifi_mbps), Some("wifi".to_string()));
    }
    (None, None)
}

#[cfg(not(target_os = "linux"))]
fn probe_os_lan_link() -> (Option<u64>, Option<String>) {
    (None, None)
}

/// Compact badge label for planner, `doctor`, TUI, and dashboard cards.
pub fn format_link_speed_badge(mbps: Option<u64>, kind: Option<&str>) -> String {
    if kind.is_some_and(|k| k.eq_ignore_ascii_case("wifi")) {
        return "Wi-Fi".to_string();
    }
    match mbps {
        Some(m) if m >= 10_000 => "10GbE+".to_string(),
        Some(m) if m >= 2_500 => "2.5GbE".to_string(),
        Some(m) if m > 0 => "1GbE".to_string(),
        _ => "unknown".to_string(),
    }
}

/// Return an actionable latency warning when cross-node Mode B sharding is
/// bottlenecked by Wi-Fi or `< 2500 Mbps` (`1GbE`-class) links.
pub fn classify_sharding_link_warning(mbps: Option<u64>, kind: Option<&str>) -> Option<String> {
    if kind.is_some_and(|k| k.eq_ignore_ascii_case("wifi")) {
        return Some(
            "Wi-Fi link detected; cross-node Mode B tensor hops add high jitter and latency (wired 10GbE+ recommended)"
                .to_string(),
        );
    }
    match mbps {
        Some(m) if m > 0 && m < 2_500 => Some(format!(
            "{m} Mbps (1GbE) link detected; cross-node Mode B tensor hops and cold weight uploads add noticeable latency (2.5GbE acceptable, 10GbE+ recommended)"
        )),
        _ => None,
    }
}
