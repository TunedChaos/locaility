// crates/locaility-server/src/lan/mdns.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M1: mDNS/DNS-SD advertisement and discovery for LocAIlity
//! coordinators on the LAN. Builds PTR/SRV/TXT/A/AAAA announcement packets for
//! `_locaility._tcp.local.`, parses inbound announcements into a TTL-bounded
//! candidate cache, and provides a UDP multicast advertiser that sends a
//! goodbye packet on drain or explicit stop.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::events;
use crate::lan::dns_wire::{
    self, DnsPacket, DnsRecord, DnsRecordData, CLASS_IN, TYPE_A, TYPE_AAAA, TYPE_PTR, TYPE_SRV,
    TYPE_TXT,
};
use crate::lan::identity::NodeIdentity;
use crate::lan::net_ifaces::LanInterface;
use crate::lan::{
    DEFAULT_MDNS_TTL_S, DISCOVERY_PROTO_VERSION, SERVICE_COORDINATOR, TRANSPORT_PROTO_AEAD,
};

pub const MDNS_IPV4_GROUP: [u8; 4] = [224, 0, 0, 251];
pub const MDNS_PORT: u16 = 5353;
//TODO(issue-168-m2): wired into live client coordinator browser in Milestone 2.
#[allow(dead_code)]
pub const MAX_CANDIDATES: usize = 64;

/// Everything needed to advertise one coordinator over mDNS.
#[derive(Debug, Clone)]
pub struct CoordinatorAdSpec {
    pub instance_label: String,
    pub display_name: String,
    pub host_fqdn: String,
    pub port: u16,
    pub version: String,
    pub identity: NodeIdentity,
    pub interfaces: Vec<LanInterface>,
}

/// A coordinator discovered on the LAN via mDNS.
//TODO(issue-168-m2): wired into shared client coordinator resolver in Milestone 2.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredCoordinator {
    pub instance_label: String,
    pub display_name: String,
    pub host_target: String,
    pub addr_v4: Option<[u8; 4]>,
    pub addr_v6: Option<[u8; 16]>,
    pub port: u16,
    pub version: String,
    pub proto_version: String,
    pub transport_proto: String,
    pub fingerprint: String,
    pub id: String,
    pub expires_at_ms: u64,
}

/// Advertising is opt-in: it requires the advertise flag on, the node not being
/// a worker, and networked nodes being enabled.
#[must_use]
pub fn should_advertise_coordinator(
    advertise: bool,
    is_worker: bool,
    networked_nodes_enabled: bool,
) -> bool {
    advertise && !is_worker && networked_nodes_enabled
}

/// Build the mDNS announcement packet for a coordinator: PTR on the service
/// name, SRV and TXT on the instance name, and one A/AAAA record per interface
/// address on the host FQDN. All records use `DEFAULT_MDNS_TTL_S`.
pub fn build_announcement_packet(spec: &CoordinatorAdSpec) -> Result<Vec<u8>, String> {
    build_records(spec, DEFAULT_MDNS_TTL_S)
}

/// Build a goodbye packet: the same records as the announcement but with TTL 0,
/// which tells listeners to drop the coordinator immediately.
pub fn build_goodbye_packet(spec: &CoordinatorAdSpec) -> Result<Vec<u8>, String> {
    build_records(spec, 0)
}

fn build_records(spec: &CoordinatorAdSpec, ttl_s: u32) -> Result<Vec<u8>, String> {
    let instance = instance_fqdn(&spec.instance_label);
    let host = normalize_fqdn(&spec.host_fqdn);

    let mut pkt = DnsPacket {
        id: 0,
        is_response: true,
        questions: Vec::new(),
        answers: Vec::new(),
    };

    pkt.answers.push(DnsRecord {
        name: normalize_fqdn(SERVICE_COORDINATOR),
        rtype: TYPE_PTR,
        rclass: CLASS_IN,
        ttl: ttl_s,
        data: DnsRecordData::Ptr(instance.clone()),
    });

    pkt.answers.push(DnsRecord {
        name: instance.clone(),
        rtype: TYPE_SRV,
        rclass: CLASS_IN,
        ttl: ttl_s,
        data: DnsRecordData::Srv {
            priority: 0,
            weight: 0,
            port: spec.port,
            target: host.clone(),
        },
    });

    let txt = vec![
        "v=1".to_string(),
        format!("ver={}", spec.version),
        "role=coordinator".to_string(),
        format!(
            "name={}",
            dns_wire::sanitize_display_text(&spec.display_name)
        ),
        format!("id={}", spec.identity.id()),
        format!("fp={}", spec.identity.fingerprint()),
        format!("proto={}", TRANSPORT_PROTO_AEAD),
    ];
    pkt.answers.push(DnsRecord {
        name: instance.clone(),
        rtype: TYPE_TXT,
        rclass: CLASS_IN,
        ttl: ttl_s,
        data: DnsRecordData::Txt(txt),
    });

    for iface in &spec.interfaces {
        for v4 in &iface.v4 {
            pkt.answers.push(DnsRecord {
                name: host.clone(),
                rtype: TYPE_A,
                rclass: CLASS_IN,
                ttl: ttl_s,
                data: DnsRecordData::A(*v4),
            });
        }
        for v6 in &iface.v6 {
            pkt.answers.push(DnsRecord {
                name: host.clone(),
                rtype: TYPE_AAAA,
                rclass: CLASS_IN,
                ttl: ttl_s,
                data: DnsRecordData::Aaaa(*v6),
            });
        }
    }

    dns_wire::encode_packet(&pkt)
}

fn instance_fqdn(instance_label: &str) -> String {
    let label = dns_wire::sanitize_display_text(instance_label);
    let label = if label.is_empty() {
        "coordinator"
    } else {
        &label
    };
    format!("{label}.{SERVICE_COORDINATOR}")
}

fn normalize_fqdn(name: &str) -> String {
    if name.ends_with('.') {
        name.to_string()
    } else {
        format!("{name}.")
    }
}

/// TTL-bounded cache of coordinators discovered on the LAN.
//TODO(issue-168-m2): wired into shared client coordinator resolver in Milestone 2.
#[allow(dead_code)]
#[derive(Debug)]
pub struct CoordinatorDiscoveryCache {
    pub max_candidates: usize,
    entries: Vec<DiscoveredCoordinator>,
}

impl Default for CoordinatorDiscoveryCache {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl CoordinatorDiscoveryCache {
    #[must_use]
    pub fn new() -> Self {
        Self {
            max_candidates: MAX_CANDIDATES,
            entries: Vec::new(),
        }
    }

    /// Decode an mDNS packet and upsert every coordinator instance it announces,
    /// carrying each record's own TTL so a TTL=0 goodbye removes the entry.
    pub fn ingest_packet(&mut self, packet_bytes: &[u8], now_ms: u64) -> Result<(), String> {
        let pkt = dns_wire::decode_packet(packet_bytes)?;
        for (record, ttl_s) in coordinator_records(&pkt) {
            self.upsert_with_ttl(record, ttl_s, now_ms);
        }
        Ok(())
    }

    /// Insert or replace the entry with the same `instance_label`. A TTL of 0
    /// removes the entry (goodbye). The expiry is recomputed from `now_ms`.
    pub fn upsert_with_ttl(&mut self, candidate: DiscoveredCoordinator, ttl_s: u32, now_ms: u64) {
        if ttl_s == 0 {
            self.entries
                .retain(|e| e.instance_label != candidate.instance_label);
            return;
        }
        let mut candidate = candidate;
        candidate.expires_at_ms = now_ms.saturating_add(u64::from(ttl_s) * 1000);
        match self
            .entries
            .iter()
            .position(|e| e.instance_label == candidate.instance_label)
        {
            Some(idx) => self.entries[idx] = candidate,
            None => self.entries.push(candidate),
        }
        while self.entries.len() > self.max_candidates {
            self.entries.remove(0);
        }
    }

    /// Return the non-expired candidates, oldest first, capped at
    /// `max_candidates`. Expired entries are pruned as a side effect.
    pub fn candidates(&mut self, now_ms: u64) -> Vec<DiscoveredCoordinator> {
        self.entries.retain(|e| now_ms < e.expires_at_ms);
        if self.entries.len() > self.max_candidates {
            let excess = self.entries.len() - self.max_candidates;
            self.entries.drain(..excess);
        }
        self.entries.clone()
    }
}

/// Extract coordinator candidates from a decoded packet, paired with the TTL of
/// the PTR record that announced each instance (0 for goodbye packets).
#[allow(dead_code)]
fn coordinator_records(pkt: &DnsPacket) -> Vec<(DiscoveredCoordinator, u32)> {
    let service = normalize_fqdn(SERVICE_COORDINATOR);
    let mut out = Vec::new();
    for rec in &pkt.answers {
        if rec.rtype != TYPE_PTR || rec.name != service {
            continue;
        }
        let DnsRecordData::Ptr(instance) = &rec.data else {
            continue;
        };
        let instance = normalize_fqdn(instance);
        let instance_label = instance_label_of(&instance);
        if rec.ttl == 0 {
            out.push((
                DiscoveredCoordinator {
                    instance_label: instance_label.clone(),
                    display_name: instance_label,
                    host_target: String::new(),
                    addr_v4: None,
                    addr_v6: None,
                    port: 0,
                    version: String::new(),
                    proto_version: DISCOVERY_PROTO_VERSION.to_string(),
                    transport_proto: TRANSPORT_PROTO_AEAD.to_string(),
                    fingerprint: String::new(),
                    id: String::new(),
                    expires_at_ms: 0,
                },
                0,
            ));
            continue;
        }
        let Some((port, host)) = find_srv(pkt, &instance) else {
            continue;
        };
        let txt = find_txt(pkt, &instance);
        if txt_get(&txt, "role").as_deref() != Some("coordinator") {
            continue;
        }
        let proto_ver = txt_get(&txt, "v").unwrap_or_default();
        if proto_ver != DISCOVERY_PROTO_VERSION {
            continue;
        }
        let fp = txt_get(&txt, "fp").unwrap_or_default();
        if !fp.starts_with("sha256:") || fp.len() != 7 + 64 {
            continue;
        }
        let mut addr_v4 = None;
        let mut addr_v6 = None;
        for rec in &pkt.answers {
            if rec.name != host {
                continue;
            }
            match &rec.data {
                DnsRecordData::A(bytes)
                    if addr_v4.is_none()
                        && crate::lan::net_ifaces::is_allowed_lan_ip(
                            std::net::IpAddr::V4(std::net::Ipv4Addr::from(*bytes)),
                            &[],
                        ) =>
                {
                    addr_v4 = Some(*bytes);
                }
                DnsRecordData::Aaaa(bytes)
                    if addr_v6.is_none()
                        && crate::lan::net_ifaces::is_allowed_lan_ip(
                            std::net::IpAddr::V6(std::net::Ipv6Addr::from(*bytes)),
                            &[],
                        ) =>
                {
                    addr_v6 = Some(*bytes);
                }
                _ => {}
            }
        }
        if addr_v4.is_none() && addr_v6.is_none() {
            continue;
        }
        let display_name = txt_get(&txt, "name")
            .map(|n| dns_wire::sanitize_display_text(&n))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| instance_label.clone());
        out.push((
            DiscoveredCoordinator {
                instance_label,
                display_name,
                host_target: host,
                addr_v4,
                addr_v6,
                port,
                version: dns_wire::sanitize_display_text(&txt_get(&txt, "ver").unwrap_or_default()),
                proto_version: proto_ver,
                transport_proto: dns_wire::sanitize_display_text(
                    &txt_get(&txt, "proto").unwrap_or_else(|| TRANSPORT_PROTO_AEAD.to_string()),
                ),
                fingerprint: fp,
                id: dns_wire::sanitize_display_text(&txt_get(&txt, "id").unwrap_or_default()),
                expires_at_ms: 0,
            },
            rec.ttl,
        ));
    }
    out
}

#[allow(dead_code)]
fn find_srv(pkt: &DnsPacket, instance: &str) -> Option<(u16, String)> {
    for rec in &pkt.answers {
        if rec.name == instance && rec.rtype == TYPE_SRV {
            if let DnsRecordData::Srv { port, target, .. } = &rec.data {
                return Some((*port, normalize_fqdn(target)));
            }
        }
    }
    None
}

#[allow(dead_code)]
fn find_txt(pkt: &DnsPacket, instance: &str) -> Vec<String> {
    for rec in &pkt.answers {
        if rec.name == instance && rec.rtype == TYPE_TXT {
            if let DnsRecordData::Txt(strings) = &rec.data {
                return strings.clone();
            }
        }
    }
    Vec::new()
}

#[allow(dead_code)]
fn txt_get(txt: &[String], key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    for item in txt {
        if let Some(value) = item.strip_prefix(&prefix) {
            return Some(value.to_string());
        }
    }
    None
}

#[allow(dead_code)]
fn instance_label_of(instance: &str) -> String {
    let suffix = format!(".{SERVICE_COORDINATOR}");
    instance
        .strip_suffix(&suffix)
        .unwrap_or(instance)
        .to_string()
}

/// In-memory mDNS network used by tests: records published packets and replays
/// them through a discovery cache.
#[cfg(test)]
#[derive(Debug, Default)]
pub struct FakeMdnsNetwork {
    published: Vec<Vec<u8>>,
    cache: CoordinatorDiscoveryCache,
}

#[cfg(test)]
impl FakeMdnsNetwork {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(&mut self, packet: Vec<u8>, now_ms: u64) -> Result<(), String> {
        self.cache.ingest_packet(&packet, now_ms)?;
        self.published.push(packet);
        Ok(())
    }

    #[must_use]
    #[allow(dead_code)]
    pub fn published(&self) -> &[Vec<u8>] {
        &self.published
    }

    pub fn discovered(&mut self, now_ms: u64) -> Vec<DiscoveredCoordinator> {
        self.cache.candidates(now_ms)
    }
}

/// Handle to a running UDP mDNS advertiser. Calling `stop_with_goodbye` (or
/// `NODE_DRAINING`) transmits a `TTL=0` goodbye packet across selected IPv4 and
/// IPv6 LAN interfaces before stopping.
pub struct MdnsAdvertiserHandle {
    stop: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl MdnsAdvertiserHandle {
    /// Spawn a background task that announces `_locaility._tcp.local.` over
    /// selected IPv4 and IPv6 LAN interfaces, answers incoming mDNS queries
    /// when UDP 5353 is available, and sends a `TTL=0` goodbye packet on stop
    /// or `events::NODE_DRAINING`.
    pub fn spawn_udp_advertiser(
        spec: CoordinatorAdSpec,
        bus: Arc<events::EventBus>,
        interval: Duration,
    ) -> Result<Self, String> {
        let rx_query = bind_mdns_query_listener(&spec.interfaces);
        Self::spawn_udp_advertiser_with_query_socket(spec, bus, interval, rx_query)
    }

    pub fn spawn_udp_advertiser_with_query_socket(
        spec: CoordinatorAdSpec,
        bus: Arc<events::EventBus>,
        interval: Duration,
        rx_query: Option<tokio::net::UdpSocket>,
    ) -> Result<Self, String> {
        let announcement = build_announcement_packet(&spec)?;
        let goodbye = build_goodbye_packet(&spec)?;
        let tx_v4 = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
        let _ = tx_v4.set_multicast_loop_v4(true);
        let tx_v6 = UdpSocket::bind("[::]:0").ok();
        if let Some(ref s6) = tx_v6 {
            let _ = s6.set_multicast_loop_v6(true);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());
        let stop_task = Arc::clone(&stop);
        let notify_task = Arc::clone(&notify);
        let interfaces = spec.interfaces.clone();

        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            let mut buf = [0u8; 2048];
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        if stop_task.load(Ordering::Relaxed) {
                            break;
                        }
                        send_multicast_all(&tx_v4, tx_v6.as_ref(), &interfaces, &announcement);
                    }
                    peer_opt = recv_mdns_query(rx_query.as_ref(), &mut buf) => {
                        if let Some(peer) = peer_opt {
                            send_multicast_all(&tx_v4, tx_v6.as_ref(), &interfaces, &announcement);
                            if peer.port() != MDNS_PORT {
                                match peer {
                                    SocketAddr::V4(_) => {
                                        let _ = tx_v4.send_to(&announcement, peer);
                                    }
                                    SocketAddr::V6(_) => {
                                        if let Some(ref s6) = tx_v6 {
                                            let _ = s6.send_to(&announcement, peer);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ = notify_task.notified() => {
                        break;
                    }
                    _ = drain_signal(&bus) => {
                        break;
                    }
                }
            }
            send_multicast_all(&tx_v4, tx_v6.as_ref(), &interfaces, &goodbye);
        });

        Ok(Self {
            stop,
            notify,
            task: Some(task),
        })
    }

    /// Signal the advertiser to transmit its `TTL=0` goodbye packet and await exit.
    pub async fn stop_with_goodbye(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.notify.notify_waiters();
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(500), task).await;
        }
    }
}

impl Drop for MdnsAdvertiserHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.notify.notify_waiters();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn send_multicast_all(
    tx_v4: &UdpSocket,
    tx_v6: Option<&UdpSocket>,
    interfaces: &[LanInterface],
    packet: &[u8],
) {
    let group_v4 = SocketAddr::from((MDNS_IPV4_GROUP, MDNS_PORT));
    let mut sent_v4 = false;
    for iface in interfaces {
        for v4 in &iface.v4 {
            if let Ok(iface_sock) = UdpSocket::bind((std::net::Ipv4Addr::from(*v4), 0)) {
                let _ = iface_sock.set_multicast_loop_v4(true);
                let _ = iface_sock.send_to(packet, group_v4);
                sent_v4 = true;
            }
        }
        if let Some(s6) = tx_v6 {
            if !iface.v6.is_empty() && iface.index > 0 {
                let group_v6 = SocketAddr::new(
                    std::net::IpAddr::V6(std::net::Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0x00fb)),
                    MDNS_PORT,
                );
                let _ = s6.send_to(packet, group_v6);
            }
        }
    }
    if !sent_v4 {
        let _ = tx_v4.send_to(packet, group_v4);
    }
}

fn bind_mdns_query_listener(interfaces: &[LanInterface]) -> Option<tokio::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    let _ = sock.set_reuse_address(true);
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let fd = std::os::fd::AsRawFd::as_raw_fd(&sock);
        let one: libc::c_int = 1;
        unsafe {
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                (&raw const one).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    #[cfg(target_os = "linux")]
    let bound_ok = {
        let mcast_addr = SocketAddr::from((MDNS_IPV4_GROUP, MDNS_PORT));
        if sock.bind(&mcast_addr.into()).is_ok() {
            true
        } else {
            let any_addr = SocketAddr::from(([0, 0, 0, 0], MDNS_PORT));
            sock.bind(&any_addr.into()).is_ok()
        }
    };
    #[cfg(not(target_os = "linux"))]
    let bound_ok = {
        let any_addr = SocketAddr::from(([0, 0, 0, 0], MDNS_PORT));
        sock.bind(&any_addr.into()).is_ok()
    };
    if !bound_ok {
        return None;
    }
    sock.set_nonblocking(true).ok()?;
    let std_sock: UdpSocket = sock.into();
    let group = std::net::Ipv4Addr::from(MDNS_IPV4_GROUP);
    let mut joined = false;
    for iface in interfaces {
        for v4 in &iface.v4 {
            if std_sock
                .join_multicast_v4(&group, &std::net::Ipv4Addr::from(*v4))
                .is_ok()
            {
                joined = true;
            }
        }
    }
    if !joined {
        let _ = std_sock_join_any(&std_sock, &group);
    }
    tokio::net::UdpSocket::from_std(std_sock).ok()
}

fn std_sock_join_any(sock: &UdpSocket, group: &std::net::Ipv4Addr) -> std::io::Result<()> {
    sock.join_multicast_v4(group, &std::net::Ipv4Addr::UNSPECIFIED)
}

async fn recv_mdns_query(
    sock: Option<&tokio::net::UdpSocket>,
    buf: &mut [u8],
) -> Option<SocketAddr> {
    let Some(s) = sock else {
        return std::future::pending().await;
    };
    let Ok((n, peer)) = s.recv_from(buf).await else {
        return None;
    };
    let Ok(pkt) = dns_wire::decode_packet(&buf[..n]) else {
        return None;
    };
    if pkt.is_response {
        return None;
    }
    let svc = normalize_fqdn(SERVICE_COORDINATOR);
    pkt.questions
        .iter()
        .any(|q| q.name.eq_ignore_ascii_case(&svc))
        .then_some(peer)
}

/// Resolve to `()` when the event bus reports a node-draining event.
async fn drain_signal(bus: &Arc<events::EventBus>) {
    let mut rx = bus.subscribe();
    loop {
        match rx.recv().await {
            Ok(event) => {
                if event.event_type == events::NODE_DRAINING {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}
