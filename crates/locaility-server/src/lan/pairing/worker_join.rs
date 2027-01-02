// crates/locaility-server/src/lan/pairing/worker_join.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Worker-side join client, temporary `_locaility-join._tcp.local.` mDNS
//! advertisement with `TTL=0` goodbye on completion, and LAN join candidate
//! packet decoding.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::lan::dns_wire::{
    self, DnsPacket, DnsRecord, DnsRecordData, CLASS_IN, TYPE_A, TYPE_AAAA, TYPE_PTR, TYPE_SRV,
    TYPE_TXT,
};
use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::mdns::{MDNS_IPV4_GROUP, MDNS_PORT};
use crate::lan::net_ifaces::LanInterface;
use crate::lan::pairing::sas_crypto::{
    build_worker_handshake_init, finalize_worker_handshake, open_credential_bundle,
    sign_worker_poll, WorkerHandshakeInit,
};
use crate::lan::pairing::store::{save_worker_credentials, WorkerPairedCredentials};
use crate::lan::transport::client_request_encrypted_json;
use crate::lan::{
    DEFAULT_MDNS_TTL_S, DISCOVERY_PROTO_VERSION, SERVICE_WORKER_JOIN, TRANSPORT_PROTO_AEAD,
};

pub trait JoinPacketSink: Send + 'static {
    fn send_packet(&self, packet: &[u8]) -> Result<(), String>;
}

#[derive(Debug, Clone, Default)]
pub struct FakeJoinMdnsSink {
    packets: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl FakeJoinMdnsSink {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn sent_packets(&self) -> Vec<Vec<u8>> {
        self.packets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl JoinPacketSink for FakeJoinMdnsSink {
    fn send_packet(&self, packet: &[u8]) -> Result<(), String> {
        self.packets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(packet.to_vec());
        Ok(())
    }
}

/// Live UDP multicast sink used by `locaility node join` when temporarily
/// announcing `_locaility-join._tcp.local.` during an active join session.
pub struct UdpJoinMdnsSink {
    sock_v4: UdpSocket,
    interfaces: Vec<LanInterface>,
}

impl UdpJoinMdnsSink {
    pub fn bind(interfaces: Vec<LanInterface>) -> Result<Self, String> {
        let sock_v4 = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("bind udp: {e}"))?;
        let _ = sock_v4.set_multicast_loop_v4(true);
        Ok(Self {
            sock_v4,
            interfaces,
        })
    }
}

impl JoinPacketSink for UdpJoinMdnsSink {
    fn send_packet(&self, packet: &[u8]) -> Result<(), String> {
        let dst = SocketAddr::from((Ipv4Addr::from(MDNS_IPV4_GROUP), MDNS_PORT));
        let mut sent = false;
        for iface in &self.interfaces {
            for v4 in &iface.v4 {
                if let Ok(iface_sock) = UdpSocket::bind((Ipv4Addr::from(*v4), 0)) {
                    let _ = iface_sock.set_multicast_loop_v4(true);
                    let _ = iface_sock.send_to(packet, dst);
                    sent = true;
                }
            }
        }
        if !sent {
            let _ = self.sock_v4.send_to(packet, dst);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredJoinCandidate {
    pub name: String,
    pub worker_id: String,
    pub fingerprint: String,
    pub host_target: String,
    pub port: u16,
    pub addr_v4: Option<String>,
    pub version: String,
}

fn normalize_fqdn(name: &str) -> String {
    if name.ends_with('.') {
        name.to_string()
    } else {
        format!("{name}.")
    }
}

pub fn build_worker_join_packet(
    worker_name: &str,
    host_fqdn: &str,
    port: u16,
    identity: &NodeIdentity,
    interfaces: &[LanInterface],
    ttl_s: u32,
) -> Result<Vec<u8>, String> {
    let clean_label = dns_wire::sanitize_display_text(worker_name);
    let label = if clean_label.is_empty() {
        "worker"
    } else {
        &clean_label
    };
    let service = normalize_fqdn(SERVICE_WORKER_JOIN);
    let instance = format!("{label}.{service}");
    let host = normalize_fqdn(host_fqdn);

    let mut pkt = DnsPacket {
        id: 0,
        is_response: true,
        questions: Vec::new(),
        answers: Vec::new(),
    };
    pkt.answers.push(DnsRecord {
        name: service,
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
            port,
            target: host.clone(),
        },
    });
    let txt = vec![
        format!("v={DISCOVERY_PROTO_VERSION}"),
        format!("ver={}", crate::kit::VERSION),
        "role=worker-join".to_string(),
        format!("name={label}"),
        format!("id={}", identity.id()),
        format!("fp={}", identity.fingerprint()),
        format!("proto={TRANSPORT_PROTO_AEAD}"),
    ];
    pkt.answers.push(DnsRecord {
        name: instance,
        rtype: TYPE_TXT,
        rclass: CLASS_IN,
        ttl: ttl_s,
        data: DnsRecordData::Txt(txt),
    });
    for iface in interfaces {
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

#[derive(Debug, Clone)]
pub struct WorkerJoinSession {
    pub request_id: String,
    pub coordinator_id: String,
    pub coordinator_fingerprint: String,
    pub worker_fingerprint: String,
    pub sas_code: String,
    pub expires_at_unix_s: u64,
    pub pair_key_material: [u8; 32],
    pub transcript_hash: [u8; 32],
    pub init: WorkerHandshakeInit,
}

#[derive(Debug, Clone)]
pub enum PollJoinStatus {
    Pending,
    Approved(WorkerPairedCredentials),
    Rejected(String),
    Expired,
}

pub struct WorkerJoinMdnsGuard<T: JoinPacketSink> {
    sink: T,
    worker_name: String,
    host_fqdn: String,
    port: u16,
    identity: NodeIdentity,
    interfaces: Vec<LanInterface>,
    stopped: bool,
}

impl<T: JoinPacketSink> WorkerJoinMdnsGuard<T> {
    pub fn start(
        sink: T,
        worker_name: &str,
        host_fqdn: &str,
        port: u16,
        identity: NodeIdentity,
        interfaces: Vec<LanInterface>,
    ) -> Result<Self, String> {
        let pkt = build_worker_join_packet(
            worker_name,
            host_fqdn,
            port,
            &identity,
            &interfaces,
            DEFAULT_MDNS_TTL_S,
        )?;
        sink.send_packet(&pkt)?;
        Ok(Self {
            sink,
            worker_name: worker_name.to_string(),
            host_fqdn: host_fqdn.to_string(),
            port,
            identity,
            interfaces,
            stopped: false,
        })
    }

    pub fn stop_with_goodbye(&mut self) -> Result<(), String> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        let bye = build_worker_join_packet(
            &self.worker_name,
            &self.host_fqdn,
            self.port,
            &self.identity,
            &self.interfaces,
            0,
        )?;
        self.sink.send_packet(&bye)
    }
}

impl<T: JoinPacketSink> Drop for WorkerJoinMdnsGuard<T> {
    fn drop(&mut self) {
        let _ = self.stop_with_goodbye();
    }
}

pub async fn submit_worker_join_request(
    worker_state_dir: &Path,
    coord_lan_addr: SocketAddr,
    expected_coord_fp: &str,
    proposed_name: &str,
    worker_url: &str,
    hardware_summary: Value,
) -> Result<WorkerJoinSession, String> {
    let worker_id = NodeIdentity::load_or_generate(worker_state_dir, IdentityRole::Worker)?;
    let init = build_worker_handshake_init(
        &worker_id,
        expected_coord_fp,
        proposed_name,
        worker_url,
        crate::kit::VERSION,
    )?;

    let body = json!({
        "proposed_name": proposed_name,
        "worker_url": worker_url,
        "version": crate::kit::VERSION,
        "worker_pubkey_b64": init.worker_pubkey_b64,
        "worker_epk_b64": init.worker_epk_b64,
        "worker_nonce_b64": init.worker_nonce_b64,
        "request_sig_b64": init.request_sig_b64,
        "hardware_summary": hardware_summary,
    });
    let (status, resp) = client_request_encrypted_json(
        coord_lan_addr,
        expected_coord_fp,
        "POST",
        "/pair/request",
        Some(&body),
    )
    .await?;
    if status != 200 && status != 202 {
        let msg = resp
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("join request rejected");
        return Err(format!("coordinator returned HTTP {status}: {msg}"));
    }

    let request_id = resp
        .get("request_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing request_id in /pair/request response".to_string())?
        .to_string();
    let coord_id = resp
        .get("coordinator_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let coord_pubkey_b64 = resp
        .get("coord_pubkey_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing coord_pubkey_b64".to_string())?;
    let coord_epk_b64 = resp
        .get("coord_epk_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing coord_epk_b64".to_string())?;
    let coord_nonce_b64 = resp
        .get("coord_nonce_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing coord_nonce_b64".to_string())?;
    let coord_sig_b64 = resp
        .get("coord_sig_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing coord_sig_b64".to_string())?;
    let expires_at_unix_s = resp
        .get("expires_at_unix_s")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let (pair_key_material, transcript_hash, sas_code) = finalize_worker_handshake(
        &init,
        expected_coord_fp,
        &request_id,
        coord_pubkey_b64,
        coord_epk_b64,
        coord_nonce_b64,
        coord_sig_b64,
    )?;

    let coord_fp = resp
        .get("coordinator_fingerprint")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    Ok(WorkerJoinSession {
        request_id,
        coordinator_id: coord_id,
        coordinator_fingerprint: coord_fp,
        worker_fingerprint: worker_id.fingerprint(),
        sas_code,
        expires_at_unix_s,
        pair_key_material,
        transcript_hash,
        init,
    })
}

pub async fn poll_worker_join_once(
    worker_state_dir: &Path,
    coord_lan_addr: SocketAddr,
    session: &WorkerJoinSession,
) -> Result<PollJoinStatus, String> {
    let worker_id = NodeIdentity::load_or_generate(worker_state_dir, IdentityRole::Worker)?;
    let now_s = u64::try_from(crate::node_transport::now_unix_s().max(0)).unwrap_or(0);
    let sig_b64 = sign_worker_poll(&worker_id, &session.request_id, now_s);
    let body = json!({
        "request_id": session.request_id,
        "timestamp_unix_s": now_s,
        "poll_sig_b64": sig_b64,
    });
    let (status, resp) = client_request_encrypted_json(
        coord_lan_addr,
        &session.coordinator_fingerprint,
        "POST",
        "/pair/poll",
        Some(&body),
    )
    .await?;
    if status != 200 {
        let msg = resp
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("poll failed");
        return Err(format!("poll HTTP {status}: {msg}"));
    }

    match resp
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("pending")
    {
        "pending" => Ok(PollJoinStatus::Pending),
        "rejected" => {
            let reason = resp
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("rejected_by_admin")
                .to_string();
            Ok(PollJoinStatus::Rejected(reason))
        }
        "expired" => Ok(PollJoinStatus::Expired),
        "approved" => {
            let sealed_b64 = resp
                .get("sealed_credentials_b64")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing sealed_credentials_b64 in approved poll".to_string())?;
            let bundle = open_credential_bundle(
                &session.pair_key_material,
                &session.transcript_hash,
                sealed_b64,
            )?;
            let mut allowed_coordinators = Vec::new();
            if !bundle.coordinator_uuid.trim().is_empty() {
                allowed_coordinators.push(bundle.coordinator_uuid.clone());
            }
            if !bundle.coordinator_id.trim().is_empty()
                && !allowed_coordinators.contains(&bundle.coordinator_id)
            {
                allowed_coordinators.push(bundle.coordinator_id.clone());
            }
            let creds = WorkerPairedCredentials {
                node_id: bundle.assigned_node_name,
                bearer_token: bundle.bearer_token,
                signing_key: bundle.signing_key,
                require_signed: true,
                coordinator_id: bundle.coordinator_id,
                coordinator_uuid: bundle.coordinator_uuid,
                coordinator_fingerprint: bundle.coordinator_fingerprint,
                coordinator_event_url: bundle.coordinator_event_url,
                allowed_coordinators,
                allow_plaintext: false,
                allow_downloads: false,
                allow_remote_host_priv: false,
            };
            save_worker_credentials(worker_state_dir, &creds)?;
            Ok(PollJoinStatus::Approved(creds))
        }
        other => Err(format!("unexpected poll state '{other}'")),
    }
}
