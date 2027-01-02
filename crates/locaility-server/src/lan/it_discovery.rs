// crates/locaility-server/src/lan/it_discovery.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: IT-managed unicast DNS SRV/TXT discovery (`_locaility._tcp.<domain>`)
//! and local/HTTPS coordinator configuration document loader with strict size,
//! timeout, scheme, zero-credential, and zero-redirect guards.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::Path;
use std::time::Duration;

use axum::http::{Method, Request};
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full};
use serde::{Deserialize, Serialize};

use crate::config::is_loopback_host;
use crate::lan::dns_wire::{
    decode_packet, encode_packet, sanitize_display_text, DnsPacket, DnsQuestion, DnsRecordData,
    CLASS_IN, MAX_DNS_PACKET_BYTES, TYPE_SRV, TYPE_TXT,
};
use crate::lan::DISCOVERY_PROTO_VERSION;
use crate::state::build_backend_client;

pub const MAX_IT_CONFIG_BYTES: usize = 65_536;
pub const IT_CONFIG_TIMEOUT_S: f64 = 5.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsSrvCoordinator {
    pub id: String,
    pub display_name: String,
    pub host_target: String,
    pub port: u16,
    pub priority: u16,
    pub weight: u16,
    pub addr_v4: Option<[u8; 4]>,
    pub addr_v6: Option<[u8; 16]>,
    pub fingerprint: Option<String>,
    pub version: String,
    pub proto_version: String,
    pub protocol_compatible: bool,
}

pub trait UnicastDnsTransport {
    fn query_packets(&self, qname: &str) -> Result<Vec<Vec<u8>>, String>;
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub struct FakeDnsTransport {
    pub packets: Vec<Vec<u8>>,
}

#[cfg(test)]
impl FakeDnsTransport {
    pub fn with_packets(packets: Vec<Vec<u8>>) -> Self {
        Self { packets }
    }
}

#[cfg(test)]
impl UnicastDnsTransport for FakeDnsTransport {
    fn query_packets(&self, _qname: &str) -> Result<Vec<Vec<u8>>, String> {
        Ok(self.packets.clone())
    }
}

/// System unicast UDP DNS client querying configured nameservers from
/// `/etc/resolv.conf` (falling back to empty result if none are reachable).
pub struct SystemUnicastDnsTransport {
    pub servers: Vec<SocketAddr>,
    pub timeout: Duration,
}

impl Default for SystemUnicastDnsTransport {
    fn default() -> Self {
        Self {
            servers: read_resolv_conf_servers(),
            timeout: Duration::from_secs(2),
        }
    }
}

fn read_resolv_conf_servers() -> Vec<SocketAddr> {
    let Ok(text) = std::fs::read_to_string("/etc/resolv.conf") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        let Some(rest) = trimmed.strip_prefix("nameserver") else {
            continue;
        };
        let ip_raw = rest.trim().split('%').next().unwrap_or("").trim();
        if let Ok(ip) = ip_raw.parse::<IpAddr>() {
            out.push(SocketAddr::new(ip, 53));
        }
    }
    out
}

impl UnicastDnsTransport for SystemUnicastDnsTransport {
    fn query_packets(&self, qname: &str) -> Result<Vec<Vec<u8>>, String> {
        if self.servers.is_empty() {
            return Ok(Vec::new());
        }
        let mut collected = Vec::new();
        for (idx, qtype) in [TYPE_SRV, TYPE_TXT].into_iter().enumerate() {
            let pkt = DnsPacket {
                id: 0x4c00 + (idx as u16),
                is_response: false,
                questions: vec![DnsQuestion {
                    name: qname.to_string(),
                    qtype,
                    qclass: CLASS_IN,
                }],
                answers: Vec::new(),
            };
            let Ok(query_wire) = encode_packet(&pkt) else {
                continue;
            };
            for srv in &self.servers {
                let bind_addr = if srv.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
                let Ok(sock) = UdpSocket::bind(bind_addr) else {
                    continue;
                };
                let _ = sock.set_read_timeout(Some(self.timeout));
                let _ = sock.set_write_timeout(Some(self.timeout));
                if sock.send_to(&query_wire, srv).is_err() {
                    continue;
                }
                let mut buf = vec![0u8; MAX_DNS_PACKET_BYTES];
                if let Ok((n, _)) = sock.recv_from(&mut buf) {
                    buf.truncate(n);
                    collected.push(buf);
                    break;
                }
            }
        }
        Ok(collected)
    }
}

fn norm_fqdn(s: &str) -> String {
    let trimmed = s.trim().trim_end_matches('.').to_ascii_lowercase();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}.")
    }
}

fn parse_txt_kv(entries: &[String]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for item in entries {
        if let Some((k, v)) = item.split_once('=') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    map
}

/// Query `_locaility._tcp.<domain>` via `transport`, honoring RFC 2782 SRV
/// priority and weight ordering and flagging incompatible `v != 1` records.
pub fn query_unicast_dns_srv(
    domain: &str,
    transport: &dyn UnicastDnsTransport,
) -> Result<Vec<DnsSrvCoordinator>, String> {
    let clean_domain = domain.trim().trim_matches('.');
    if clean_domain.is_empty() {
        return Err("DNS domain must not be empty".to_string());
    }
    let service_fqdn = norm_fqdn(&format!("_locaility._tcp.{clean_domain}"));
    let packets = transport.query_packets(&service_fqdn)?;

    struct SrvHit {
        priority: u16,
        weight: u16,
        port: u16,
        target_fqdn: String,
    }
    let mut srvs: Vec<SrvHit> = Vec::new();
    let mut txts_by_name: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut v4_by_name: BTreeMap<String, [u8; 4]> = BTreeMap::new();
    let mut v6_by_name: BTreeMap<String, [u8; 16]> = BTreeMap::new();

    for raw in &packets {
        if raw.len() > MAX_DNS_PACKET_BYTES {
            continue;
        }
        let Ok(pkt) = decode_packet(raw) else {
            continue;
        };
        if !pkt.is_response {
            continue;
        }
        for rec in pkt.answers {
            let rname = norm_fqdn(&rec.name);
            match rec.data {
                DnsRecordData::Srv {
                    priority,
                    weight,
                    port,
                    target,
                } if rname == service_fqdn && port > 0 => {
                    srvs.push(SrvHit {
                        priority,
                        weight,
                        port,
                        target_fqdn: norm_fqdn(&target),
                    });
                }
                DnsRecordData::Txt(lines) => {
                    let kv = parse_txt_kv(&lines);
                    let entry = txts_by_name.entry(rname).or_default();
                    for (k, v) in kv {
                        entry.insert(k, v);
                    }
                }
                DnsRecordData::A(v4) => {
                    v4_by_name.entry(rname).or_insert(v4);
                }
                DnsRecordData::Aaaa(v6) => {
                    v6_by_name.entry(rname).or_insert(v6);
                }
                _ => {}
            }
        }
    }

    srvs.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| Reverse(a.weight).cmp(&Reverse(b.weight)))
            .then_with(|| a.target_fqdn.cmp(&b.target_fqdn))
    });

    let service_txt = txts_by_name.get(&service_fqdn);
    let mut out = Vec::with_capacity(srvs.len());
    for hit in srvs {
        let txt = txts_by_name.get(&hit.target_fqdn).or(service_txt);
        let proto_version = txt
            .and_then(|m| m.get("v"))
            .cloned()
            .unwrap_or_else(|| DISCOVERY_PROTO_VERSION.to_string());
        let protocol_compatible = proto_version == DISCOVERY_PROTO_VERSION;
        let fingerprint = txt
            .and_then(|m| m.get("fp"))
            .filter(|fp| fp.starts_with("sha256:") && fp.len() == 71)
            .cloned();
        let id = txt
            .and_then(|m| m.get("id"))
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                fingerprint
                    .as_ref()
                    .map(|fp| fp["sha256:".len()..][..32].to_string())
            })
            .unwrap_or_else(|| format!("{}:{}", hit.target_fqdn.trim_end_matches('.'), hit.port));
        let raw_name = txt
            .and_then(|m| m.get("name"))
            .map(String::as_str)
            .unwrap_or_else(|| hit.target_fqdn.trim_end_matches('.'));
        let display_name = {
            let s = sanitize_display_text(raw_name);
            if s.is_empty() {
                "coordinator".to_string()
            } else {
                s
            }
        };
        let version = txt.and_then(|m| m.get("ver")).cloned().unwrap_or_default();
        out.push(DnsSrvCoordinator {
            id,
            display_name,
            host_target: hit.target_fqdn.trim_end_matches('.').to_string(),
            port: hit.port,
            priority: hit.priority,
            weight: hit.weight,
            addr_v4: v4_by_name.get(&hit.target_fqdn).copied(),
            addr_v6: v6_by_name.get(&hit.target_fqdn).copied(),
            fingerprint,
            version,
            proto_version,
            protocol_compatible,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ItDiscoveryPolicy {
    pub require_pinned: bool,
    pub allow_tofu: bool,
}

impl Default for ItDiscoveryPolicy {
    fn default() -> Self {
        Self {
            require_pinned: false,
            allow_tofu: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ItCoordinatorEntry {
    pub id: Option<String>,
    pub name: String,
    pub url: String,
    pub fingerprint: Option<String>,
    pub priority: u16,
    pub weight: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ItCoordinatorDocument {
    pub schema_version: u32,
    pub domain: Option<String>,
    pub policy: ItDiscoveryPolicy,
    pub coordinators: Vec<ItCoordinatorEntry>,
}

impl Default for ItCoordinatorDocument {
    fn default() -> Self {
        Self {
            schema_version: 1,
            domain: None,
            policy: ItDiscoveryPolicy::default(),
            coordinators: Vec::new(),
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub enum FakeHttpOutcome {
    Body(u16, Vec<u8>),
    Redirect(u16, String),
}

pub fn parse_it_config_json(raw: &str) -> Result<ItCoordinatorDocument, String> {
    if raw.len() > MAX_IT_CONFIG_BYTES {
        return Err(format!(
            "IT coordinator config exceeds {MAX_IT_CONFIG_BYTES}-byte size limit"
        ));
    }
    let mut doc: ItCoordinatorDocument = serde_json::from_str(raw)
        .map_err(|e| format!("invalid IT coordinator config JSON: {e}"))?;
    if doc.schema_version != 1 {
        return Err(format!(
            "unsupported IT coordinator config schema_version {} (expected 1)",
            doc.schema_version
        ));
    }
    if doc.policy.require_pinned {
        doc.policy.allow_tofu = false;
    }
    for entry in &mut doc.coordinators {
        entry.name = sanitize_display_text(&entry.name);
        entry.url = entry.url.trim().to_string();
        if entry.url.is_empty() {
            return Err("IT coordinator entry url must not be empty".to_string());
        }
        if let Some(fp) = &entry.fingerprint {
            let valid = fp.starts_with("sha256:")
                && fp.len() == 71
                && fp["sha256:".len()..].chars().all(|c| c.is_ascii_hexdigit());
            if !valid {
                return Err(format!(
                    "invalid coordinator fingerprint '{fp}' in IT config"
                ));
            }
        } else if doc.policy.require_pinned {
            return Err(format!(
                "IT config policy requires pinned fingerprints, but '{}' has none",
                entry.url
            ));
        }
    }
    Ok(doc)
}

pub fn load_it_config_file(path: &Path) -> Result<ItCoordinatorDocument, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot stat IT config {}: {e}", path.display()))?;
    if meta.len() > MAX_IT_CONFIG_BYTES as u64 {
        return Err(format!(
            "IT coordinator config {} exceeds {MAX_IT_CONFIG_BYTES}-byte size limit",
            path.display()
        ));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read IT config {}: {e}", path.display()))?;
    parse_it_config_json(&raw)
}

pub fn validate_it_config_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if let Some(rest) = trimmed.strip_prefix("https://") {
        if rest.is_empty() || rest.contains('@') {
            return Err("IT config https:// URL must not embed credentials or empty host".into());
        }
        return Ok(trimmed.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let host_port = rest.split('/').next().unwrap_or("");
        let host = if let Some(b) = host_port.strip_prefix('[') {
            b.split(']').next().unwrap_or("")
        } else {
            host_port.split(':').next().unwrap_or("")
        };
        if is_loopback_host(host) && !host_port.contains('@') {
            return Ok(trimmed.to_string());
        }
        return Err(
            "IT coordinator config URL must use https:// (plaintext http:// beyond loopback is refused)"
                .to_string(),
        );
    }
    Err("IT coordinator config URL must start with https://".to_string())
}

#[cfg(test)]
pub fn fetch_it_config_with<F>(url: &str, fetcher: F) -> Result<ItCoordinatorDocument, String>
where
    F: FnOnce(&str) -> FakeHttpOutcome,
{
    let clean = validate_it_config_url(url)?;
    match fetcher(&clean) {
        FakeHttpOutcome::Redirect(code, target) => Err(format!(
            "refusing HTTP {code} redirect to '{target}' when fetching IT coordinator config"
        )),
        FakeHttpOutcome::Body(code, bytes) => {
            if !(200..=299).contains(&code) {
                return Err(format!("IT coordinator config URL returned HTTP {code}"));
            }
            if bytes.len() > MAX_IT_CONFIG_BYTES {
                return Err(format!(
                    "IT coordinator config body ({} bytes) exceeds {MAX_IT_CONFIG_BYTES}-byte size cap",
                    bytes.len()
                ));
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|e| format!("IT coordinator config is not UTF-8: {e}"))?;
            parse_it_config_json(text)
        }
    }
}

/// Fetch an IT coordinator config URL with a 5s timeout, 64 KiB streaming body
/// cap, zero credentials, and zero redirect following.
pub async fn fetch_it_config_https_async(url: &str) -> Result<ItCoordinatorDocument, String> {
    let clean = validate_it_config_url(url)?;
    let req = Request::builder()
        .method(Method::GET)
        .uri(&clean)
        .header("Accept", "application/json")
        .body(Full::new(Bytes::new()))
        .map_err(|e| format!("build IT config request: {e}"))?;
    let client = build_backend_client();
    let dur = Duration::from_secs_f64(IT_CONFIG_TIMEOUT_S);
    let resp = tokio::time::timeout(dur, client.request(req))
        .await
        .map_err(|_| format!("IT config fetch timed out after {IT_CONFIG_TIMEOUT_S:.1}s"))?
        .map_err(|e| format!("IT config fetch failed: {e}"))?;
    let code = resp.status().as_u16();
    if (300..=399).contains(&code) {
        return Err(format!(
            "refusing HTTP {code} redirect when fetching IT coordinator config"
        ));
    }
    if !(200..=299).contains(&code) {
        return Err(format!("IT coordinator config URL returned HTTP {code}"));
    }
    let mut stream = resp.into_body().into_data_stream();
    let mut buf = Vec::new();
    while let Some(chunk_res) = tokio::time::timeout(dur, stream.next())
        .await
        .map_err(|_| "IT config body stream timed out".to_string())?
    {
        let chunk = chunk_res.map_err(|e| format!("IT config read error: {e}"))?;
        if buf.len() + chunk.len() > MAX_IT_CONFIG_BYTES {
            return Err(format!(
                "IT coordinator config exceeds {MAX_IT_CONFIG_BYTES}-byte size limit"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    let text = std::str::from_utf8(&buf)
        .map_err(|e| format!("IT coordinator config is not UTF-8: {e}"))?;
    parse_it_config_json(text)
}
