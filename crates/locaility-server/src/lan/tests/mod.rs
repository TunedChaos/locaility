// crates/locaility-server/src/lan/tests/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 1 TDD suite for issue #168: coordinator identity, DNS/mDNS wire
//! codec, fake mDNS advertisement/goodbye/cache expiry, encrypted LAN listener
//! handshake and admin isolation, and `locaility coordinator` CLI gates.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::mdns::{CoordinatorAdSpec, DiscoveredCoordinator};
use crate::lan::net_ifaces::LanInterface;

mod dns_mdns;
mod identity;
mod m2_discovery_selection;
mod m2_failover_surfaces;
mod m3_approval_surfaces;
mod m3_pairing_protocol;
mod m4_revocation_hardening;
mod transport_cli;

pub(super) fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX_EPOCH")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "locaility-lan-tests-{}-{}-{tag}",
        std::process::id(),
        nanos
    ));
    std::fs::create_dir_all(&dir).expect("create temp state dir");
    dir
}

pub(super) fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

pub(super) fn is_lower_hex(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub(super) fn test_identity(dir: &Path, role: IdentityRole) -> NodeIdentity {
    NodeIdentity::load_or_generate(dir, role).expect("identity load_or_generate")
}

pub(super) fn ad_spec(identity: &NodeIdentity) -> CoordinatorAdSpec {
    CoordinatorAdSpec {
        instance_label: "coordinator-01".to_string(),
        display_name: "office-primary".to_string(),
        host_fqdn: "coordinator.example.local.".to_string(),
        port: 18769,
        version: "0.42.0".to_string(),
        identity: identity.clone(),
        interfaces: vec![LanInterface {
            name: "eth0".to_string(),
            index: 2,
            v4: vec![[192, 0, 2, 10]],
            v6: vec![[
                0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
            ]],
        }],
    }
}

pub(super) fn discovered(label: &str, expires_at_ms: u64) -> DiscoveredCoordinator {
    DiscoveredCoordinator {
        instance_label: label.to_string(),
        display_name: label.to_string(),
        host_target: "coordinator.example.local.".to_string(),
        addr_v4: Some([192, 0, 2, 10]),
        addr_v6: Some([
            0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
        ]),
        port: 18769,
        version: "0.42.0".to_string(),
        proto_version: "1".to_string(),
        transport_proto: "lan-aead-v1".to_string(),
        fingerprint: format!("sha256:{}", "ab".repeat(32)),
        id: format!("{label:0<32}").chars().take(32).collect::<String>(),
        expires_at_ms,
    }
}

pub(super) async fn http_get_raw(addr: SocketAddr, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to listener");
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .expect("write request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    String::from_utf8_lossy(&buf).to_string()
}
