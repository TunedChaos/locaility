// crates/locaility-server/src/lan/resolver.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: shared client coordinator resolver, precedence engine, live
//! multi-source discovery aggregator, and nearest-healthy auto-selection.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{is_loopback_host, Config};
use crate::http_client;
use crate::lan::client_store::{ClientCoordinatorStore, SelectionMode};
use crate::lan::dns_wire::{encode_packet, DnsPacket, DnsQuestion, CLASS_IN, TYPE_PTR};
use crate::lan::it_discovery::{
    fetch_it_config_https_async, load_it_config_file, query_unicast_dns_srv,
    SystemUnicastDnsTransport,
};
use crate::lan::mdns::{CoordinatorDiscoveryCache, MDNS_IPV4_GROUP, MDNS_PORT};
use crate::lan::net_ifaces::select_lan_interfaces;
use crate::lan::transport::probe_lan_identity;
use crate::lan::{DEFAULT_LAN_PORT, SERVICE_COORDINATOR};
use crate::setup::enforce::networked_nodes_enabled;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateHealth {
    Healthy,
    Draining,
    Down,
    Incompatible,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoordinatorCandidate {
    pub id: String,
    pub name: String,
    pub url: String,
    pub peer_ip: Option<IpAddr>,
    pub fingerprint: Option<String>,
    pub version: String,
    pub role: String,
    pub source: String,
    pub trusted: bool,
    pub is_local: bool,
    pub protocol_compatible: bool,
    pub health: CandidateHealth,
    pub rtt_ms: Option<u64>,
    pub queued: usize,
    pub running: usize,
}

impl CoordinatorCandidate {
    pub fn trust_badge(&self, store: &ClientCoordinatorStore) -> &'static str {
        if self.is_local {
            return "local";
        }
        if let Some(pin) = store
            .find_trusted(&self.id)
            .or_else(|| store.find_trusted(&self.url))
        {
            if let Some(live_fp) = self.fingerprint.as_deref() {
                if !live_fp.is_empty() && live_fp != pin.fingerprint {
                    return "key-changed";
                }
            }
            return pin.trust_mode.badge(pin.allow_plaintext);
        }
        if self.trusted {
            return "it_policy";
        }
        "untrusted"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTargetKind {
    Local,
    RemotePinned,
    RemotePlaintextConsented,
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCoordinatorTarget {
    pub kind: ResolvedTargetKind,
    pub id: Option<String>,
    pub url: String,
    pub fingerprint: Option<String>,
    pub source: &'static str,
}

pub struct ResolveInputs<'a> {
    pub cli_coordinator: Option<&'a str>,
    pub cli_fingerprint: Option<&'a str>,
    pub env_gateway_url: Option<&'a str>,
    pub store: &'a ClientCoordinatorStore,
    pub local_gateway_url: &'a str,
}

pub fn extract_url_host_port(url: &str) -> Option<(String, String, u16)> {
    let trimmed = url.trim().trim_end_matches('/');
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("lan://") {
        ("lan", r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http", r)
    } else {
        ("lan", trimmed)
    };
    let authority = rest.split('/').next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let default_port = match scheme {
        "https" => 443,
        "http" => 18765,
        _ => DEFAULT_LAN_PORT,
    };
    if let Some(bracket) = authority.strip_prefix('[') {
        let (host, after) = bracket.split_once(']')?;
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().ok()?
        } else {
            default_port
        };
        return Some((scheme.to_string(), host.to_string(), port));
    }
    if let Some((host, p)) = authority.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return Some((scheme.to_string(), host.to_string(), port));
        }
    }
    Some((scheme.to_string(), authority.to_string(), default_port))
}

pub fn parse_endpoint_socket_addr(url: &str) -> Result<SocketAddr, String> {
    let (_scheme, host, port) = extract_url_host_port(url)
        .ok_or_else(|| format!("malformed coordinator endpoint '{url}'"))?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    let lookup = format!("{host}:{port}");
    lookup
        .to_socket_addrs()
        .map_err(|e| format!("resolve '{lookup}': {e}"))?
        .next()
        .ok_or_else(|| format!("no socket address resolved for '{lookup}'"))
}

pub fn is_loopback_url(url: &str) -> bool {
    extract_url_host_port(url).is_some_and(|(_, h, _)| is_loopback_host(&h))
}

fn validate_remote_override(
    raw: &str,
    explicit_fp: Option<&str>,
    store: &ClientCoordinatorStore,
    source: &'static str,
) -> Result<ResolvedCoordinatorTarget, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.eq_ignore_ascii_case("local") {
        return Ok(ResolvedCoordinatorTarget {
            kind: ResolvedTargetKind::Local,
            id: Some("local".to_string()),
            url: String::new(),
            fingerprint: None,
            source,
        });
    }
    if trimmed.eq_ignore_ascii_case("auto") {
        return Ok(ResolvedCoordinatorTarget {
            kind: ResolvedTargetKind::Auto,
            id: None,
            url: String::new(),
            fingerprint: None,
            source,
        });
    }
    if let Some(pin) = store.find_trusted(trimmed) {
        let kind = if pin.allow_plaintext {
            ResolvedTargetKind::RemotePlaintextConsented
        } else {
            ResolvedTargetKind::RemotePinned
        };
        return Ok(ResolvedCoordinatorTarget {
            kind,
            id: Some(pin.id.clone()),
            url: pin.url.clone(),
            fingerprint: Some(pin.fingerprint.clone()),
            source,
        });
    }
    if is_loopback_url(trimmed) {
        return Ok(ResolvedCoordinatorTarget {
            kind: ResolvedTargetKind::Local,
            id: Some("local".to_string()),
            url: trimmed.to_string(),
            fingerprint: None,
            source,
        });
    }
    let Some((scheme, _host, _port)) = extract_url_host_port(trimmed) else {
        return Err(format!(
            "unknown or untrusted coordinator '{trimmed}'; run `locaility coordinator list` and `locaility coordinator select`"
        ));
    };
    if scheme == "http" {
        return Err(format!(
            "refusing unverified plaintext http:// coordinator '{trimmed}' beyond loopback; use pinned lan:// or https://, or explicit per-connection --allow-plaintext consent"
        ));
    }
    if let Some(fp) = explicit_fp.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(ResolvedCoordinatorTarget {
            kind: ResolvedTargetKind::RemotePinned,
            id: None,
            url: trimmed.to_string(),
            fingerprint: Some(fp.to_string()),
            source,
        });
    }
    if scheme == "https" {
        return Ok(ResolvedCoordinatorTarget {
            kind: ResolvedTargetKind::RemotePinned,
            id: None,
            url: trimmed.to_string(),
            fingerprint: None,
            source,
        });
    }
    Err(format!(
        "remote coordinator '{trimmed}' requires a pinned fingerprint (--coordinator-fingerprint sha256:...) or prior `locaility coordinator select`"
    ))
}

/// Resolve effective coordinator target following exact precedence:
/// (1) per-request CLI flag -> (2) `LOCAILITY_GATEWAY_URL` -> (3) saved store -> (4) local gateway.
pub fn resolve_effective_target(
    inputs: &ResolveInputs<'_>,
) -> Result<ResolvedCoordinatorTarget, String> {
    let local_clean = inputs.local_gateway_url.trim().trim_end_matches('/');
    if let Some(flag) = inputs
        .cli_coordinator
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut r =
            validate_remote_override(flag, inputs.cli_fingerprint, inputs.store, "cli_flag")?;
        if r.kind == ResolvedTargetKind::Local && r.url.is_empty() {
            r.url = local_clean.to_string();
        }
        return Ok(r);
    }
    if let Some(env_u) = inputs
        .env_gateway_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut r = validate_remote_override(env_u, inputs.cli_fingerprint, inputs.store, "env")?;
        if r.kind == ResolvedTargetKind::Local && r.url.is_empty() {
            r.url = local_clean.to_string();
        }
        return Ok(r);
    }
    match inputs.store.mode {
        SelectionMode::Local => Ok(ResolvedCoordinatorTarget {
            kind: ResolvedTargetKind::Local,
            id: Some("local".to_string()),
            url: local_clean.to_string(),
            fingerprint: None,
            source: "saved_local",
        }),
        SelectionMode::Auto => Ok(ResolvedCoordinatorTarget {
            kind: ResolvedTargetKind::Auto,
            id: None,
            url: local_clean.to_string(),
            fingerprint: None,
            source: "saved_auto",
        }),
        SelectionMode::Manual => {
            if let Some(pin) = inputs
                .store
                .selected_id
                .as_deref()
                .and_then(|id| inputs.store.find_trusted(id))
                .or_else(|| {
                    inputs
                        .store
                        .selected_url
                        .as_deref()
                        .and_then(|u| inputs.store.find_trusted(u))
                })
            {
                let kind = if pin.allow_plaintext {
                    ResolvedTargetKind::RemotePlaintextConsented
                } else {
                    ResolvedTargetKind::RemotePinned
                };
                return Ok(ResolvedCoordinatorTarget {
                    kind,
                    id: Some(pin.id.clone()),
                    url: pin.url.clone(),
                    fingerprint: Some(pin.fingerprint.clone()),
                    source: "saved_manual",
                });
            }
            Err("saved manual coordinator selection has no matching trusted pin; run `locaility coordinator select` or `forget`".to_string())
        }
    }
}

fn is_same_subnet(peer: Option<IpAddr>, local_ips: &[IpAddr]) -> bool {
    let Some(p) = peer else {
        return false;
    };
    local_ips.iter().any(|loc| match (p, *loc) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let ao = a.octets();
            let bo = b.octets();
            ao[0] == bo[0] && ao[1] == bo[1] && ao[2] == bo[2]
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let asg = a.segments();
            let bsg = b.segments();
            asg[0..4] == bsg[0..4]
        }
        _ => false,
    })
}

/// Nearest-healthy automatic coordinator selection among trusted/local candidates:
/// 1. Enabled healthy `local` gateway
/// 2. Same IPv4 `/24` or IPv6 `/64` subnet as an active local interface
/// 3. Lowest measured RTT (`None` sorts last)
/// 4. Lexicographic coordinator `id`
///
/// Busy coordinators (`queued > 0` or `running > 0`) stay `Healthy` so clients
/// queue normally instead of thrashing. Draining, down, untrusted, and protocol-
/// incompatible (`v != 1`) coordinators are excluded.
pub fn pick_nearest_healthy<'a>(
    candidates: &'a [CoordinatorCandidate],
    local_ips: &[IpAddr],
) -> Option<&'a CoordinatorCandidate> {
    candidates
        .iter()
        .filter(|c| {
            (c.is_local || c.trusted)
                && c.protocol_compatible
                && c.health == CandidateHealth::Healthy
        })
        .min_by(|a, b| {
            b.is_local
                .cmp(&a.is_local)
                .then_with(|| {
                    is_same_subnet(b.peer_ip, local_ips).cmp(&is_same_subnet(a.peer_ip, local_ips))
                })
                .then_with(|| {
                    a.rtt_ms
                        .unwrap_or(u64::MAX)
                        .cmp(&b.rtt_ms.unwrap_or(u64::MAX))
                })
                .then_with(|| a.id.cmp(&b.id))
        })
}

pub fn active_local_lan_ips() -> Vec<IpAddr> {
    let mut ips = Vec::new();
    for iface in select_lan_interfaces(&[]) {
        for v4 in iface.v4 {
            ips.push(IpAddr::V4(Ipv4Addr::from(v4)));
        }
        for v6 in iface.v6 {
            ips.push(IpAddr::V6(Ipv6Addr::from(v6)));
        }
    }
    ips
}

fn query_mdns_brief(timeout: Duration) -> Vec<crate::lan::mdns::DiscoveredCoordinator> {
    let pkt = DnsPacket {
        id: 0,
        is_response: false,
        questions: vec![DnsQuestion {
            name: SERVICE_COORDINATOR.to_string(),
            qtype: TYPE_PTR,
            qclass: CLASS_IN,
        }],
        answers: Vec::new(),
    };
    let Ok(wire) = encode_packet(&pkt) else {
        return Vec::new();
    };
    let group = SocketAddr::from((MDNS_IPV4_GROUP, MDNS_PORT));
    let mut sockets: Vec<UdpSocket> = Vec::new();
    for iface in select_lan_interfaces(&[]) {
        for v4 in iface.v4 {
            if let Ok(s) = UdpSocket::bind((Ipv4Addr::from(v4), 0)) {
                let _ = s.set_multicast_loop_v4(true);
                let _ = s.set_nonblocking(true);
                let _ = s.send_to(&wire, group);
                sockets.push(s);
            }
        }
    }
    if sockets.is_empty() {
        if let Ok(s) = UdpSocket::bind("0.0.0.0:0") {
            let _ = s.set_multicast_loop_v4(true);
            let _ = s.set_nonblocking(true);
            let _ = s.send_to(&wire, group);
            sockets.push(s);
        }
    }
    if sockets.is_empty() {
        return Vec::new();
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let started = Instant::now();
    let deadline = started + timeout;
    let settle = Duration::from_millis(80);
    let mut got_any = false;
    let mut cache = CoordinatorDiscoveryCache::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline {
        let mut progressed = false;
        for s in &sockets {
            while let Ok((n, _peer)) = s.recv_from(&mut buf) {
                if cache.ingest_packet(&buf[..n], now_ms).is_ok() {
                    got_any = true;
                }
                progressed = true;
            }
        }
        if got_any && started.elapsed() >= settle {
            break;
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(8));
        }
    }
    cache.candidates(now_ms)
}

/// Discover and probe coordinator candidates across local gateway, mDNS,
/// unicast DNS SRV/TXT, IT config file/URL, and saved trust pins.
pub async fn discover_all_candidates(
    state_dir: &Path,
    cfg: &Config,
    domain_override: Option<&str>,
    it_file_override: Option<&str>,
    it_url_override: Option<&str>,
) -> Vec<CoordinatorCandidate> {
    discover_candidates_with_mdns(
        state_dir,
        cfg,
        domain_override,
        it_file_override,
        it_url_override,
        false,
    )
    .await
}

pub async fn discover_candidates_with_mdns(
    state_dir: &Path,
    cfg: &Config,
    domain_override: Option<&str>,
    it_file_override: Option<&str>,
    it_url_override: Option<&str>,
    force_mdns: bool,
) -> Vec<CoordinatorCandidate> {
    let store = ClientCoordinatorStore::load_or_default(state_dir);
    let mut by_key: BTreeMap<String, CoordinatorCandidate> = BTreeMap::new();

    // 1. Local gateway probe (loopback / configured local host).
    let local_url = format!("http://{}:{}", cfg.gateway.host, cfg.gateway.port);
    let t0 = Instant::now();
    let (loc_health, loc_rtt, loc_q, loc_r, loc_ver) =
        match http_client::get_json(&format!("{local_url}/health"), &[], 1.0).await {
            Ok((200..=299, v)) => {
                let status = v.get("status").and_then(Value::as_str).unwrap_or("ok");
                let h = if status.eq_ignore_ascii_case("draining") {
                    CandidateHealth::Draining
                } else {
                    CandidateHealth::Healthy
                };
                (
                    h,
                    Some(t0.elapsed().as_millis() as u64),
                    v.get("queued").and_then(Value::as_u64).unwrap_or(0) as usize,
                    v.get("running").and_then(Value::as_u64).unwrap_or(0) as usize,
                    v.get("version")
                        .and_then(Value::as_str)
                        .unwrap_or(crate::kit::VERSION)
                        .to_string(),
                )
            }
            _ => (
                CandidateHealth::Down,
                None,
                0,
                0,
                crate::kit::VERSION.to_string(),
            ),
        };
    by_key.insert(
        "local".to_string(),
        CoordinatorCandidate {
            id: "local".to_string(),
            name: "local-gateway".to_string(),
            url: local_url,
            peer_ip: cfg.gateway.host.parse::<IpAddr>().ok(),
            fingerprint: None,
            version: loc_ver,
            role: "coordinator".to_string(),
            source: "local".to_string(),
            trusted: true,
            is_local: true,
            protocol_compatible: true,
            health: loc_health,
            rtt_ms: loc_rtt,
            queued: loc_q,
            running: loc_r,
        },
    );

    // 2. Saved trusted pins.
    for pin in &store.trusted {
        by_key.insert(
            pin.id.clone(),
            CoordinatorCandidate {
                id: pin.id.clone(),
                name: pin.name.clone(),
                url: pin.url.clone(),
                peer_ip: parse_endpoint_socket_addr(&pin.url).ok().map(|s| s.ip()),
                fingerprint: Some(pin.fingerprint.clone()),
                version: String::new(),
                role: "coordinator".to_string(),
                source: pin.source.clone(),
                trusted: true,
                is_local: false,
                protocol_compatible: true,
                health: CandidateHealth::Down,
                rtt_ms: None,
                queued: 0,
                running: 0,
            },
        );
    }

    // 3. mDNS brief query when networked_nodes is enabled or explicitly requested.
    if force_mdns || networked_nodes_enabled(state_dir, !cfg.nodes.is_empty()) {
        for d in query_mdns_brief(Duration::from_millis(320)) {
            let ip = d
                .addr_v4
                .map(|v| IpAddr::V4(Ipv4Addr::from(v)))
                .or_else(|| d.addr_v6.map(|v| IpAddr::V6(Ipv6Addr::from(v))));
            let host = ip
                .map(|i| match i {
                    IpAddr::V4(v4) => v4.to_string(),
                    IpAddr::V6(v6) => format!("[{v6}]"),
                })
                .unwrap_or_else(|| d.host_target.trim_end_matches('.').to_string());
            let url = format!("lan://{host}:{}", d.port);
            let proto_ok = d.proto_version == crate::lan::DISCOVERY_PROTO_VERSION;
            let trusted = store.find_trusted(&d.id).is_some();
            by_key.entry(d.id.clone()).or_insert(CoordinatorCandidate {
                id: d.id,
                name: d.display_name,
                url,
                peer_ip: ip,
                fingerprint: Some(d.fingerprint),
                version: d.version,
                role: "coordinator".to_string(),
                source: "mdns".to_string(),
                trusted,
                is_local: false,
                protocol_compatible: proto_ok,
                health: if proto_ok {
                    CandidateHealth::Down
                } else {
                    CandidateHealth::Incompatible
                },
                rtt_ms: None,
                queued: 0,
                running: 0,
            });
        }
    }

    // 4. Unicast DNS SRV/TXT if domain provided or configured.
    if let Some(dom) = domain_override
        .or(store.dns_domain.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let dns = SystemUnicastDnsTransport::default();
        if let Ok(found) = query_unicast_dns_srv(dom, &dns) {
            for s in found {
                let ip = s
                    .addr_v4
                    .map(|v| IpAddr::V4(Ipv4Addr::from(v)))
                    .or_else(|| s.addr_v6.map(|v| IpAddr::V6(Ipv6Addr::from(v))));
                let url = format!("lan://{}:{}", s.host_target, s.port);
                let trusted = store.find_trusted(&s.id).is_some();
                by_key.entry(s.id.clone()).or_insert(CoordinatorCandidate {
                    id: s.id,
                    name: s.display_name,
                    url,
                    peer_ip: ip,
                    fingerprint: s.fingerprint,
                    version: s.version,
                    role: "coordinator".to_string(),
                    source: "dns_srv".to_string(),
                    trusted,
                    is_local: false,
                    protocol_compatible: s.protocol_compatible,
                    health: if s.protocol_compatible {
                        CandidateHealth::Down
                    } else {
                        CandidateHealth::Incompatible
                    },
                    rtt_ms: None,
                    queued: 0,
                    running: 0,
                });
            }
        }
    }

    // 5. IT config file / HTTPS URL.
    let mut it_docs = Vec::new();
    if let Some(f) = it_file_override
        .or(store.it_config_file.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(doc) = load_it_config_file(Path::new(f)) {
            it_docs.push(("it_file", doc));
        }
    }
    if let Some(u) = it_url_override
        .or(store.it_config_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(doc) = fetch_it_config_https_async(u).await {
            it_docs.push(("it_url", doc));
        }
    }
    for (src, doc) in it_docs {
        for entry in doc.coordinators {
            let id = entry
                .id
                .clone()
                .or_else(|| {
                    entry
                        .fingerprint
                        .as_ref()
                        .map(|fp| fp["sha256:".len()..][..32].to_string())
                })
                .unwrap_or_else(|| entry.url.clone());
            let it_pinned = entry.fingerprint.is_some();
            by_key.entry(id.clone()).or_insert(CoordinatorCandidate {
                id,
                name: if entry.name.is_empty() {
                    "it-coordinator".to_string()
                } else {
                    entry.name
                },
                url: entry.url.clone(),
                peer_ip: parse_endpoint_socket_addr(&entry.url).ok().map(|s| s.ip()),
                fingerprint: entry.fingerprint,
                version: String::new(),
                role: "coordinator".to_string(),
                source: src.to_string(),
                trusted: it_pinned,
                is_local: false,
                protocol_compatible: true,
                health: CandidateHealth::Down,
                rtt_ms: None,
                queued: 0,
                running: 0,
            });
        }
    }

    // 6. Zero-secret identity probe on remote candidates to populate RTT, version, and key verification.
    let mut candidates: Vec<CoordinatorCandidate> = by_key.into_values().collect();
    for cand in &mut candidates {
        if cand.is_local || !cand.protocol_compatible {
            continue;
        }
        if let Ok(addr) = parse_endpoint_socket_addr(&cand.url) {
            cand.peer_ip = Some(addr.ip());
            if let Ok(probe) = probe_lan_identity(addr, 1.2).await {
                cand.rtt_ms = Some(probe.rtt_ms);
                if !probe.version.is_empty() {
                    cand.version = probe.version;
                }
                if !probe.role.is_empty() {
                    cand.role = probe.role;
                }
                cand.protocol_version_apply(&probe.protocol_version);
                if probe.challenge_verified {
                    if let Some(expected_fp) = cand.fingerprint.as_deref() {
                        if !expected_fp.is_empty() && expected_fp != probe.fingerprint {
                            cand.health = CandidateHealth::Down;
                            cand.fingerprint = Some(probe.fingerprint);
                            continue;
                        }
                    }
                    cand.fingerprint = Some(probe.fingerprint);
                    if cand.protocol_compatible {
                        cand.health = CandidateHealth::Healthy;
                    }
                }
            }
        }
    }
    candidates
}

impl CoordinatorCandidate {
    fn protocol_version_apply(&mut self, pv: &str) {
        if pv != crate::lan::DISCOVERY_PROTO_VERSION {
            self.protocol_compatible = false;
            self.health = CandidateHealth::Incompatible;
        }
    }
}
