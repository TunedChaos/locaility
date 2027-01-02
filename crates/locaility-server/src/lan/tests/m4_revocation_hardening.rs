// crates/locaility-server/src/lan/tests/m4_revocation_hardening.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 4 TDD tests: worker revocation (`cancel` vs `drain`), persistent
//! `0600` `revoked.json` tombstones surviving restarts and requiring fresh SAS
//! pairing + explicit admin approval to rejoin, Mode B `/rpc/stop` +
//! `/distributed/stop` session teardown, worker-side `POST /pair/revoke` and
//! `locaility node leave` immediate credential drop, secret-free `0600`
//! `audit.jsonl` + gateway events, ANSI/control escaping, and cross-mode
//! (`static` + `file` + `paired`) compatibility.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::body::{to_bytes, Bytes};
use axum::extract::{Path as AxumPath, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{cleanup, test_identity, unique_temp_dir};
use crate::config::Config;
use crate::controller::Controller;
use crate::lan::identity::IdentityRole;
use crate::lan::pairing::audit::{
    append_audit_event, read_audit_entries, sanitize_untrusted_label, AuditRecordInput,
};
use crate::lan::pairing::protocol_http::{
    get_admin_pairing, post_admin_pairing_approve, post_admin_pairing_revoke,
};
use crate::lan::pairing::revocation::{
    is_fingerprint_revoked, revoke_paired_worker_live, worker_leave_local, InFlightRevokePolicy,
};
use crate::lan::pairing::store::load_worker_credentials;
use crate::lan::pairing::worker_join::{
    poll_worker_join_once, submit_worker_join_request, PollJoinStatus,
};
use crate::lan::transport::spawn_lan_listener;
use crate::scheduler::{Dispatch, Scheduler};
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

fn build_coord_state(dir: &std::path::Path, mut cfg: Config) -> AppState {
    let cfg_path = dir.join("config.json");
    if !cfg_path.is_file() {
        std::fs::write(
            &cfg_path,
            serde_json::to_string_pretty(&json!({
                "preferences": { "networked_nodes": true }
            }))
            .unwrap(),
        )
        .unwrap();
    }
    cfg.source_path = Some(cfg_path.clone());
    let usage = Arc::new(UsageDb::new(dir).unwrap());
    let holds = TaskHolds::new(&dir.join("locaility.db"), 3600, 60, 60, 60, 5).unwrap();
    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = Scheduler::new(cfg_arc.clone(), Controller::Static);
    AppState::new(
        cfg_arc,
        sched,
        Controller::Static,
        usage,
        holds,
        Some(cfg_path),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_worker_removes_routing_drops_worker_creds_and_tombstone_survives_restart_requiring_fresh_approval(
) {
    let dir_coord = unique_temp_dir("m4-rev-coord");
    let dir_worker = unique_temp_dir("m4-rev-worker");
    let coord_id = test_identity(&dir_coord, IdentityRole::Coordinator);
    let worker_id = test_identity(&dir_worker, IdentityRole::Worker);

    let coord_state = build_coord_state(&dir_coord, Config::default());
    let (coord_lan_addr, coord_lan_srv) = spawn_lan_listener(
        "127.0.0.1",
        0,
        coord_id.clone(),
        Vec::new(),
        Some(crate::router(coord_state.clone())),
    )
    .await
    .unwrap();

    let worker_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker_addr = worker_listener.local_addr().unwrap();
    let worker_url = format!("lan://{worker_addr}");

    // 1. Pair worker-revokable and boot real locaility-node.
    let sess1 = submit_worker_join_request(
        &dir_worker,
        coord_lan_addr,
        &coord_id.fingerprint(),
        "worker-revokable",
        &worker_url,
        json!({"profile": "cpu"}),
    )
    .await
    .unwrap();
    let app1 = post_admin_pairing_approve(
        State(coord_state.clone()),
        HeaderMap::new(),
        AxumPath(sess1.request_id.clone()),
        Bytes::from(serde_json::to_vec(&json!({"code": sess1.sas_code})).unwrap()),
    )
    .await;
    assert_eq!(app1.status(), 200);
    let old_creds = match poll_worker_join_once(&dir_worker, coord_lan_addr, &sess1)
        .await
        .unwrap()
    {
        PollJoinStatus::Approved(c) => c,
        other => panic!("expected Approved, got {other:?}"),
    };

    let events = Arc::new(crate::events::EventBus::new());
    let mut nstate = crate::node::test_state_with_control_opts(
        events,
        None,
        None,
        dir_worker.clone(),
        false,
        false,
        false,
    );
    crate::node::apply_paired_credentials_from_store(&mut nstate);
    let real_app = crate::node::node_router(nstate, "127.0.0.1".to_string());
    let real_srv = tokio::spawn(async move {
        let _ = axum::serve(
            worker_listener,
            real_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    let old_node_cfg = coord_state
        .config
        .read()
        .unwrap()
        .nodes
        .get("worker-revokable")
        .cloned()
        .expect("paired worker present before revocation");
    assert!(
        crate::hardware_caps::probe_remote_hardware("worker-revokable", &old_node_cfg, 3.0)
            .await
            .is_ok()
    );

    // 2. Admin revokes worker-revokable via POST /admin/nodes/pairing/{id}/revoke.
    let rev_resp = post_admin_pairing_revoke(
        State(coord_state.clone()),
        HeaderMap::new(),
        AxumPath("worker-revokable".to_string()),
        Bytes::from_static(br#"{"in_flight":"cancel","reason":"decommissioned"}"#),
    )
    .await;
    assert_eq!(rev_resp.status(), 200);

    // Immediately removed from Config.nodes, paired_nodes, and credentials!
    assert!(
        !coord_state
            .config
            .read()
            .unwrap()
            .nodes
            .contains_key("worker-revokable"),
        "revoked worker must be immediately removed from Config.nodes"
    );
    assert!(is_fingerprint_revoked(&dir_coord, &worker_id.fingerprint()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir_coord.join("pairing").join("revoked.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "revoked.json must be mode 0600");
    }

    // Worker received signed POST /pair/revoke and dropped worker_credentials.json + refuses old token!
    assert!(
        load_worker_credentials(&dir_worker).is_none(),
        "worker must immediately drop worker_credentials.json on revocation notice"
    );
    crate::node_auth::register_paired_secret("LOCAILITY_TEST_REVOKED_TOK", &old_creds.bearer_token);
    crate::node_auth::register_paired_secret("LOCAILITY_TEST_REVOKED_SIG", &old_creds.signing_key);
    crate::http_client::register_lan_endpoint_fingerprint(&worker_url, &worker_id.fingerprint());
    let mut replay_old = old_node_cfg.clone();
    replay_old.token_env = "LOCAILITY_TEST_REVOKED_TOK".into();
    replay_old.signing_key_env = Some("LOCAILITY_TEST_REVOKED_SIG".into());
    assert!(
        crate::hardware_caps::probe_remote_hardware("worker-revokable", &replay_old, 3.0)
            .await
            .is_err(),
        "revoked worker must refuse requests using old revoked credentials"
    );

    // 3. Simulated coordinator restart: tombstone persists and keeps worker out of Config.nodes.
    let restarted_state = build_coord_state(&dir_coord, Config::default());
    crate::node_discovery::run_startup(&restarted_state);
    assert!(
        !restarted_state
            .config
            .read()
            .unwrap()
            .nodes
            .contains_key("worker-revokable"),
        "revocation tombstone must persist across coordinator restart"
    );

    // 4. Revoked worker attempts to rejoin: flagged `previously_revoked = true`, stays out of Config.nodes until fresh admin approval!
    let sess2 = submit_worker_join_request(
        &dir_worker,
        coord_lan_addr,
        &coord_id.fingerprint(),
        "worker-revokable",
        &worker_url,
        json!({"profile": "cpu"}),
    )
    .await
    .expect("revoked worker may submit a fresh pending request");
    assert!(!coord_state
        .config
        .read()
        .unwrap()
        .nodes
        .contains_key("worker-revokable"));
    let pending_resp = get_admin_pairing(State(coord_state.clone()), HeaderMap::new()).await;
    let pending_json: Value =
        serde_json::from_slice(&to_bytes(pending_resp.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(
        pending_json["pending"][0]["previously_revoked"],
        json!(true),
        "rejoin request from revoked Ed25519 key must surface previously_revoked=true"
    );

    // Explicit fresh admin approval clears tombstone and issues brand-new credentials!
    let app2 = post_admin_pairing_approve(
        State(coord_state.clone()),
        HeaderMap::new(),
        AxumPath(sess2.request_id.clone()),
        Bytes::from(serde_json::to_vec(&json!({"code": sess2.sas_code})).unwrap()),
    )
    .await;
    assert_eq!(app2.status(), 200);
    assert!(!is_fingerprint_revoked(
        &dir_coord,
        &worker_id.fingerprint()
    ));
    let new_creds = match poll_worker_join_once(&dir_worker, coord_lan_addr, &sess2)
        .await
        .unwrap()
    {
        PollJoinStatus::Approved(c) => c,
        other => panic!("expected Approved on re-pair, got {other:?}"),
    };
    assert_ne!(new_creds.bearer_token, old_creds.bearer_token);
    assert_ne!(new_creds.signing_key, old_creds.signing_key);

    real_srv.abort();
    coord_lan_srv.abort();
    cleanup(&dir_coord);
    cleanup(&dir_worker);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_cancel_vs_drain_policies_and_mode_b_rpc_distributed_teardown() {
    let dir_coord = unique_temp_dir("m4-inflight-coord");
    let dir_w1 = unique_temp_dir("m4-inflight-w1");
    let dir_w2 = unique_temp_dir("m4-inflight-w2");
    let coord_id = test_identity(&dir_coord, IdentityRole::Coordinator);
    let w1_id = test_identity(&dir_w1, IdentityRole::Worker);
    let w2_id = test_identity(&dir_w2, IdentityRole::Worker);

    let rpc_stops = Arc::new(AtomicUsize::new(0));
    let dist_stops = Arc::new(AtomicUsize::new(0));
    let rpc_cl = Arc::clone(&rpc_stops);
    let dist_cl = Arc::clone(&dist_stops);
    let fake_w1 = Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route(
            "/rpc/stop",
            post(move || {
                let c = Arc::clone(&rpc_cl);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"stopped": true}))
                }
            }),
        )
        .route(
            "/distributed/stop",
            post(move || {
                let c = Arc::clone(&dist_cl);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"stopped": true}))
                }
            }),
        )
        .route(
            "/pair/revoke",
            post(|| async { Json(json!({"revoked": true})) }),
        );

    let (w1_addr, w1_srv) =
        spawn_lan_listener("127.0.0.1", 0, w1_id.clone(), Vec::new(), Some(fake_w1))
            .await
            .unwrap();
    let (w2_addr, w2_srv) = spawn_lan_listener(
        "127.0.0.1",
        0,
        w2_id.clone(),
        Vec::new(),
        Some(Router::new().route("/health", get(|| async { Json(json!({"status": "ok"})) }))),
    )
    .await
    .unwrap();

    let coord_state = build_coord_state(&dir_coord, Config::default());
    let (coord_lan_addr, coord_lan_srv) = spawn_lan_listener(
        "127.0.0.1",
        0,
        coord_id.clone(),
        Vec::new(),
        Some(crate::router(coord_state.clone())),
    )
    .await
    .unwrap();

    // Pair w1 ("worker-cancel") and w2 ("worker-drain").
    for (wdir, name, url) in [
        (&dir_w1, "worker-cancel", format!("lan://{w1_addr}")),
        (&dir_w2, "worker-drain", format!("lan://{w2_addr}")),
    ] {
        let s = submit_worker_join_request(
            wdir,
            coord_lan_addr,
            &coord_id.fingerprint(),
            name,
            &url,
            json!({}),
        )
        .await
        .unwrap();
        let _ = post_admin_pairing_approve(
            State(coord_state.clone()),
            HeaderMap::new(),
            AxumPath(s.request_id.clone()),
            Bytes::from(serde_json::to_vec(&json!({"code": s.sas_code})).unwrap()),
        )
        .await;
    }

    // Register in-flight requests on both workers.
    let (_guard1, sig_cancel) = coord_state.inflight.register(
        "req-cancel-1",
        &Dispatch {
            slot_name: "worker-cancel-gpu".into(),
            slot_uuid: "00000000-0000-4000-8000-000000000011".into(),
            node_name: "worker-cancel".into(),
            node_uuid: "00000000-0000-4000-8000-000000000012".into(),
            base_url: format!("lan://{w1_addr}"),
            queue_ms: 0,
            api_model: None,
            route_kind: "single-slot",
        },
        "qwen4",
        None,
    );
    let (_guard2, sig_drain) = coord_state.inflight.register(
        "req-drain-1",
        &Dispatch {
            slot_name: "worker-drain-gpu".into(),
            slot_uuid: "00000000-0000-4000-8000-000000000021".into(),
            node_name: "worker-drain".into(),
            node_uuid: "00000000-0000-4000-8000-000000000022".into(),
            base_url: format!("lan://{w2_addr}"),
            queue_ms: 0,
            api_model: None,
            route_kind: "single-slot",
        },
        "qwen4",
        None,
    );

    // Cancel policy immediately aborts in-flight stream with "node_revoked" and tears down Mode B RPC/distributed!
    let out_cancel = revoke_paired_worker_live(
        &coord_state,
        "worker-cancel",
        InFlightRevokePolicy::Cancel,
        "admin",
        Some("security revoke"),
    )
    .await
    .expect("revoke with cancel");
    assert_eq!(out_cancel.cancelled_requests, 1);
    assert_eq!(sig_cancel.reason().as_deref(), Some("node_revoked"));
    assert!(rpc_stops.load(Ordering::SeqCst) >= 1);
    assert!(dist_stops.load(Ordering::SeqCst) >= 1);

    // Drain policy removes worker-drain from Config.nodes immediately without aborting active in-flight stream!
    let out_drain = revoke_paired_worker_live(
        &coord_state,
        "worker-drain",
        InFlightRevokePolicy::Drain,
        "admin",
        Some("maintenance drain"),
    )
    .await
    .expect("revoke with drain");
    assert_eq!(out_drain.cancelled_requests, 0);
    assert!(sig_drain.reason().is_none());
    assert!(!coord_state
        .config
        .read()
        .unwrap()
        .nodes
        .contains_key("worker-drain"));

    w1_srv.abort();
    w2_srv.abort();
    coord_lan_srv.abort();
    cleanup(&dir_coord);
    cleanup(&dir_w1);
    cleanup(&dir_w2);
}

#[test]
fn secret_free_0600_audit_log_gateway_events_and_terminal_escape_sanitization() {
    let dir = unique_temp_dir("m4-audit");
    let bus = crate::events::EventBus::new();
    let mut rx = bus.subscribe();

    let clean = sanitize_untrusted_label("worker\x1b]52;c;evil\x07\r\nforged", 64);
    assert!(!clean.contains('\x1b'));
    assert!(!clean.contains('\x07'));
    assert!(!clean.contains('\n'));
    assert!(!clean.contains('\r'));

    for ev in [
        crate::events::PAIR_REQUESTED,
        crate::events::PAIR_APPROVED,
        crate::events::PAIR_REJECTED,
        crate::events::PAIR_EXPIRED,
        crate::events::COORDINATOR_KEY_CHANGED,
        crate::events::NODE_KEY_CHANGED,
        crate::events::NODE_REVOKED,
    ] {
        append_audit_event(
            &dir,
            Some(&bus),
            AuditRecordInput {
                event: ev,
                actor: "admin",
                peer_id: Some("peer_01"),
                peer_name: Some("worker-\x1b[31mred\x1b[0m\nline2"),
                fingerprint: Some(
                    "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ),
                source_ip: Some("192.0.2.44"),
                reason: Some("reason\r\nforged"),
            },
        )
        .expect("append audit entry");
    }

    let audit_path = dir.join("pairing").join("audit.jsonl");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&audit_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "audit.jsonl must be mode 0600");
    }
    let raw = std::fs::read_to_string(&audit_path).unwrap();
    assert_eq!(
        raw.lines().count(),
        7,
        "newlines in untrusted fields must never forge extra JSONL lines"
    );
    assert!(!raw.contains('\x1b'));

    let entries = read_audit_entries(&dir, 20);
    assert_eq!(entries.len(), 7);
    let first_bus_ev = rx.try_recv().expect("gateway event emitted on EventBus");
    assert_eq!(first_bus_ev.event_type, crate::events::PAIR_REQUESTED);

    cleanup(&dir);
}

#[test]
fn worker_leave_drops_local_credentials_and_cross_mode_static_file_paired_coexistence() {
    let dir_worker = unique_temp_dir("m4-leave-worker");
    crate::lan::pairing::store::save_worker_credentials(
        &dir_worker,
        &crate::lan::pairing::store::WorkerPairedCredentials {
            node_id: "worker-leave".into(),
            bearer_token: "a".repeat(64),
            signing_key: "b".repeat(64),
            require_signed: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(load_worker_credentials(&dir_worker).is_some());
    assert!(worker_leave_local(&dir_worker).expect("worker leave"));
    assert!(load_worker_credentials(&dir_worker).is_none());

    // Cross-mode coexistence: static + file discovery + paired LAN node.
    let dir_coord = unique_temp_dir("m4-coexist-coord");
    let disc_file = dir_coord.join("discovered_nodes.json");
    std::fs::write(
        &disc_file,
        serde_json::to_string_pretty(&json!({
            "nodes": {
                "node-from-file": { "url": "https://192.0.2.61:18770" },
                "node-static-wins": { "url": "https://192.0.2.99:18770" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut cfg = Config::default();
    cfg.discovery.mode = "file".into();
    cfg.discovery.file = Some(disc_file.to_string_lossy().to_string());
    cfg.nodes.insert(
        "node-static-wins".into(),
        serde_json::from_value(json!({"url": "https://192.0.2.60:18770"})).unwrap(),
    );
    let state = build_coord_state(&dir_coord, cfg);

    // Register a paired node in store and run discovery.
    let wid = test_identity(&dir_coord.join("w"), IdentityRole::Worker);
    let mut pk = [0u8; 32];
    let mut th = [0u8; 32];
    getrandom::fill(&mut pk).unwrap();
    getrandom::fill(&mut th).unwrap();
    crate::lan::pairing::store::register_pending_request(
        &dir_coord,
        &["node-static-wins".to_string()].into_iter().collect(),
        &["node-from-file".to_string()].into_iter().collect(),
        crate::lan::pairing::store::NewPendingInput {
            request_id: "pair_coexist_1".into(),
            worker_id: wid.id(),
            worker_pubkey_b64: wid.public_key_b64(),
            fingerprint: wid.fingerprint(),
            proposed_name: "node-paired-lan".into(),
            worker_url: "lan://192.0.2.62:18770".into(),
            version: "0.50.0".into(),
            source_ip: "192.0.2.62".parse().unwrap(),
            hardware_summary: json!({}),
            sas_code: "321-654".into(),
            pair_key_material: pk,
            transcript_hash: th,
            now_unix_s: 5_000,
        },
    )
    .unwrap();
    crate::lan::pairing::store::approve_pending_in_store(
        &dir_coord,
        &["node-static-wins".to_string()].into_iter().collect(),
        &["node-from-file".to_string()].into_iter().collect(),
        "pair_coexist_1",
        Some("321-654"),
        None,
        None,
        "coord1",
        "00000000-0000-4000-8000-000000000001",
        "sha256:aa",
        None,
        5_005,
    )
    .unwrap();

    let outcome = crate::node_discovery::discover_into(&state).unwrap();
    assert_eq!(outcome.total, 3);
    let (_host, nodes_view) = crate::node_view::build_nodes_payload(&state);
    let src_of = |name: &str| {
        nodes_view
            .iter()
            .find(|n| n["name"] == json!(name))
            .and_then(|n| n["source"].as_str())
            .unwrap_or("")
            .to_string()
    };
    assert_eq!(src_of("node-static-wins"), "static");
    assert_eq!(src_of("node-from-file"), "discovered");
    assert_eq!(src_of("node-paired-lan"), "paired");

    cleanup(&dir_worker);
    cleanup(&dir_coord);
}
