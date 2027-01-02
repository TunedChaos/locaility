// crates/locaility-server/src/lan/tests/transport_cli.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests 10-12: `locaility-lan-v1` encrypted handshake + Ed25519 proof-of-possession,
//! LAN listener admin isolation, and `locaility coordinator advertise` loopback confirmation.

use super::{cleanup, http_get_raw, test_identity, unique_temp_dir};
use crate::lan::cli::{advertise_on, cmd_coordinator};
use crate::lan::identity::IdentityRole;
use crate::lan::transport::{client_get_encrypted_json, spawn_test_encrypted_lan_server};

#[tokio::test]
async fn lan_encrypted_handshake_verifies_ed25519_proof_of_possession_and_rejects_wrong_pin() {
    let dir = unique_temp_dir("handshake");
    let identity = test_identity(&dir, IdentityRole::Coordinator);

    let (addr, server_task) = spawn_test_encrypted_lan_server(identity.clone())
        .await
        .expect("spawn_test_encrypted_lan_server must succeed");

    let pin = identity.fingerprint();
    let (status, health) = client_get_encrypted_json(addr, &pin, "/health")
        .await
        .expect("encrypted /health with matching pin must succeed");
    assert_eq!(status, 200);
    assert_eq!(health["status"], "ok");

    let wrong_pin = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    let err = client_get_encrypted_json(addr, wrong_pin, "/health")
        .await
        .expect_err("wrong pin must be rejected during handshake");
    assert!(
        err.contains("fingerprint") || err.contains("pin"),
        "expected fingerprint mismatch error, got: {err}"
    );

    server_task.abort();
    cleanup(&dir);
}

#[tokio::test]
async fn lan_listener_blocks_admin_routes_and_keeps_loopback_admin_intact() {
    let dir = unique_temp_dir("admin-block");
    let identity = test_identity(&dir, IdentityRole::Coordinator);

    let (lan_addr, server_task) = spawn_test_encrypted_lan_server(identity.clone())
        .await
        .expect("spawn_test_encrypted_lan_server must succeed");

    let outer_admin = http_get_raw(lan_addr, "/admin/nodes").await;
    assert!(outer_admin.contains("403"), "got: {outer_admin}");
    assert!(
        outer_admin.contains("lan_admin_forbidden"),
        "got: {outer_admin}"
    );

    let outer_dash = http_get_raw(lan_addr, "/dashboard").await;
    assert!(outer_dash.contains("403"), "got: {outer_dash}");

    let (inner_status, inner_body) =
        client_get_encrypted_json(lan_addr, &identity.fingerprint(), "/admin/nodes")
            .await
            .expect("encrypted request roundtrip");
    assert_eq!(inner_status, 403);
    assert_eq!(inner_body["error"]["code"], "lan_admin_forbidden");

    let cfg = crate::config::GatewayConfig::default();
    assert_eq!(cfg.host, "127.0.0.1");
    assert_eq!(cfg.port, 18765);

    server_task.abort();
    cleanup(&dir);
}

#[test]
fn cli_advertise_on_requires_confirmation_when_gateway_is_loopback() {
    let dir = unique_temp_dir("cli");

    let unconfirmed = advertise_on("127.0.0.1", false, &dir);
    assert!(unconfirmed.needs_confirmation);
    assert!(!unconfirmed.applied);

    let code_no = cmd_coordinator(&["advertise".to_string(), "on".to_string()], &dir);
    assert_eq!(code_no, 2, "unconfirmed loopback advertise on must exit 2");

    let confirmed = advertise_on("127.0.0.1", true, &dir);
    assert!(confirmed.applied);
    assert!(!confirmed.needs_confirmation);

    let code_yes = cmd_coordinator(
        &[
            "advertise".to_string(),
            "on".to_string(),
            "--yes".to_string(),
        ],
        &dir,
    );
    assert_eq!(code_yes, 0);

    cleanup(&dir);
}
