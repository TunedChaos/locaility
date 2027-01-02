// crates/locaility-server/src/lan/tests/m3_approval_surfaces.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 3 TDD tests (part 2): end-to-end fake-worker join -> admin
//! approval & rejection -> sealed `0600` credential delivery -> live `/hardware`
//! (#60) probe + reserve-honoring slot registration -> busy-worker non-disruption
//! -> static-wins collision & additive `POST /admin/nodes/discover` fields.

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
use crate::lan::pairing::protocol_http::{
    get_admin_pairing, post_admin_pairing_approve, post_admin_pairing_reject,
};
use crate::lan::pairing::store::load_worker_credentials;
use crate::lan::pairing::worker_join::{
    poll_worker_join_once, submit_worker_join_request, PollJoinStatus,
};
use crate::lan::transport::spawn_lan_listener;
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

fn build_test_coord_state(dir: &std::path::Path, mut cfg: Config) -> AppState {
    let cfg_path = dir.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&json!({
            "preferences": { "networked_nodes": true }
        }))
        .unwrap(),
    )
    .unwrap();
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
async fn end_to_end_fake_worker_cli_and_admin_approval_live_hardware_reserves_busy_gate_and_discover(
) {
    let dir_coord = unique_temp_dir("m3-e2e-coord");
    let dir_w_approve = unique_temp_dir("m3-e2e-w-approve");
    let dir_w_reject = unique_temp_dir("m3-e2e-w-reject");

    let coord_id = test_identity(&dir_coord, IdentityRole::Coordinator);
    let worker_id = test_identity(&dir_w_approve, IdentityRole::Worker);
    let _reject_id = test_identity(&dir_w_reject, IdentityRole::Worker);

    // Fake busy worker running an active model slot: pairing/discovery must NEVER call /unload or /down!
    let unload_hits = Arc::new(AtomicUsize::new(0));
    let unload_cl = Arc::clone(&unload_hits);
    let fake_worker_app = Router::new()
        .route(
            "/health",
            get(|| async {
                Json(json!({
                    "status": "ok",
                    "version": crate::kit::VERSION,
                    "runtime": "llamacpp",
                    "slots": 1,
                    "loaded_slots": 1,
                    "busy_slots": 1,
                    "active_rpc_shards": 0
                }))
            }),
        )
        .route(
            "/hardware",
            get(|| async {
                (
                    [("x-locaility-node-id", "worker-lan-01")],
                    Json(json!({
                        "os": "linux",
                        "arch": "x86_64",
                        "cpu_count": 16,
                        "ram_gib": 64.0,
                        "ram_total_bytes": 68_719_476_736u64,
                        "ram_available_bytes": 48_318_382_080u64,
                        "disk_free_gib": 200.0,
                        "disk_free_bytes": 214_748_364_800u64,
                        "gpu_count": 1,
                        "vram_gib": 24.0,
                        "gpus": [{"index": 0, "name": "Test GPU 24G", "vram_gib": 24.0, "vendor": "amd"}],
                        "profile": "llamacpp-single",
                        "probed_at_ms": 1_700_000_000_000u64
                    })),
                )
            }),
        )
        .route(
            "/unload",
            post(move || {
                let u = Arc::clone(&unload_cl);
                async move {
                    u.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"unloaded": true}))
                }
            }),
        );

    let (worker_addr, worker_srv) = spawn_lan_listener(
        "127.0.0.1",
        0,
        worker_id.clone(),
        Vec::new(),
        Some(fake_worker_app),
    )
    .await
    .expect("spawn fake encrypted worker listener");
    let worker_url = format!("lan://{worker_addr}");

    let base_cfg = Config::default();
    let coord_state = build_test_coord_state(&dir_coord, base_cfg);
    let coord_router = crate::router(coord_state.clone());
    let (coord_lan_addr, coord_lan_srv) = spawn_lan_listener(
        "127.0.0.1",
        0,
        coord_id.clone(),
        Vec::new(),
        Some(coord_router),
    )
    .await
    .expect("spawn coordinator LAN listener");

    // 1. Worker 1 submits join request; verify it stays Pending and NOT in Config.nodes!
    let join_sess = submit_worker_join_request(
        &dir_w_approve,
        coord_lan_addr,
        &coord_id.fingerprint(),
        "worker-lan-01",
        &worker_url,
        json!({"profile": "llamacpp-single", "gpu_count": 1, "vram_gib": 24.0}),
    )
    .await
    .expect("worker 1 submits join request");
    assert!(
        !coord_state
            .config
            .read()
            .unwrap()
            .nodes
            .contains_key("worker-lan-01"),
        "unapproved pending worker must NEVER enter Config.nodes"
    );

    // 2. Worker 2 submits join request and is REJECTED by admin.
    let reject_sess = submit_worker_join_request(
        &dir_w_reject,
        coord_lan_addr,
        &coord_id.fingerprint(),
        "worker-unwanted",
        "lan://192.0.2.55:18770",
        json!({"profile": "cpu"}),
    )
    .await
    .expect("worker 2 submits join request");

    let list_resp = get_admin_pairing(State(coord_state.clone()), HeaderMap::new()).await;
    assert_eq!(list_resp.status(), 200);
    let list_json: Value =
        serde_json::from_slice(&to_bytes(list_resp.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(list_json["pending"].as_array().unwrap().len(), 2);
    assert!(
        list_json["pending"][0].get("sas_code").is_none(),
        "GET /admin/nodes/pairing must not leak SAS code so admin must verify from worker display"
    );

    let rej_resp = post_admin_pairing_reject(
        State(coord_state.clone()),
        HeaderMap::new(),
        AxumPath(reject_sess.request_id.clone()),
        Bytes::from_static(br#"{"reason":"unrecognized machine"}"#),
    )
    .await;
    assert_eq!(rej_resp.status(), 200);
    match poll_worker_join_once(&dir_w_reject, coord_lan_addr, &reject_sess)
        .await
        .expect("poll rejected worker")
    {
        PollJoinStatus::Rejected(r) => assert!(r.contains("unrecognized")),
        other => panic!("expected Rejected status, got {other:?}"),
    }
    assert!(load_worker_credentials(&dir_w_reject).is_none());

    // 3. Admin approves Worker 1 using the 6-digit SAS code displayed on Worker 1.
    let app_resp = post_admin_pairing_approve(
        State(coord_state.clone()),
        HeaderMap::new(),
        AxumPath(join_sess.request_id.clone()),
        Bytes::from(
            serde_json::to_vec(&json!({
                "code": join_sess.sas_code
            }))
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(app_resp.status(), 200);

    // 4. Worker 1 polls, decrypts 0600 credentials, and locks down privileges.
    let creds = match poll_worker_join_once(&dir_w_approve, coord_lan_addr, &join_sess)
        .await
        .expect("poll approved worker")
    {
        PollJoinStatus::Approved(c) => c,
        other => panic!("expected Approved status, got {other:?}"),
    };
    assert_eq!(creds.node_id, "worker-lan-01");
    assert_eq!(creds.bearer_token.len(), 64);
    assert_eq!(creds.signing_key.len(), 64);
    assert_ne!(creds.bearer_token, creds.signing_key);
    assert!(creds.require_signed);
    assert!(!creds.allow_plaintext);
    assert!(!creds.allow_downloads);
    assert!(!creds.allow_remote_host_priv);
    assert!(!creds.allowed_coordinators.is_empty());

    // Verify config.json on coordinator contains ZERO raw tokens!
    let raw_coord_cfg = std::fs::read_to_string(dir_coord.join("config.json")).unwrap();
    assert!(!raw_coord_cfg.contains(&creds.bearer_token));
    assert!(!raw_coord_cfg.contains(&creds.signing_key));

    // Verify busy worker was NEVER unloaded during pairing/hardware probe, and /admin/nodes shows source="paired"!
    assert_eq!(
        unload_hits.load(Ordering::SeqCst),
        0,
        "pairing a busy worker must never unload active models"
    );
    let (_host_view, nodes_view) = crate::node_view::build_nodes_payload(&coord_state);
    let paired_view = nodes_view
        .iter()
        .find(|n| n["name"] == json!("worker-lan-01"))
        .expect("paired worker present in /admin/nodes");
    assert_eq!(paired_view["source"], json!("paired"));
    assert_eq!(paired_view["signed"], json!(true));
    assert_eq!(paired_view["identity_pinned"], json!(true));

    // 5. POST /admin/nodes/discover preserves discovery & seeds and reports additive pairing fields.
    let disc_resp =
        crate::admin::nodes_discover(State(coord_state.clone()), HeaderMap::new()).await;
    assert_eq!(disc_resp.status(), 200);
    let disc_json: Value =
        serde_json::from_slice(&to_bytes(disc_resp.into_body(), 65_536).await.unwrap()).unwrap();
    assert!(disc_json.get("discovery").is_some());
    assert!(disc_json.get("seeds").is_some());
    assert!(disc_json.get("pending_pairing_count").is_some());
    assert!(disc_json.get("lan_candidates").is_some());

    coord_lan_srv.abort();
    worker_srv.abort();
    cleanup(&dir_coord);
    cleanup(&dir_w_approve);
    cleanup(&dir_w_reject);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_locaility_node_router_serves_lan_aead_and_enforces_paired_worker_credentials() {
    let dir_coord = unique_temp_dir("m3-realnode-coord");
    let dir_worker = unique_temp_dir("m3-realnode-worker");
    let coord_id = test_identity(&dir_coord, IdentityRole::Coordinator);
    let _worker_id = test_identity(&dir_worker, IdentityRole::Worker);

    let coord_state = build_test_coord_state(&dir_coord, Config::default());
    let coord_router = crate::router(coord_state.clone());
    let (coord_lan_addr, coord_lan_srv) = spawn_lan_listener(
        "127.0.0.1",
        0,
        coord_id.clone(),
        Vec::new(),
        Some(coord_router),
    )
    .await
    .expect("spawn coordinator LAN listener");

    // Pre-bind ephemeral port for the real locaility-node axum server.
    let worker_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker_addr = worker_listener.local_addr().unwrap();
    let worker_url = format!("lan://{worker_addr}");

    let join_sess = submit_worker_join_request(
        &dir_worker,
        coord_lan_addr,
        &coord_id.fingerprint(),
        "real-worker-01",
        &worker_url,
        json!({"profile": "cpu"}),
    )
    .await
    .expect("submit join");

    // Approve before worker starts serving so finalize_live_paired_node notes offline worker gracefully,
    // then worker polls, writes worker_credentials.json, boots real node_router on axum::serve, and probes!
    let app_resp = post_admin_pairing_approve(
        State(coord_state.clone()),
        HeaderMap::new(),
        AxumPath(join_sess.request_id.clone()),
        Bytes::from(serde_json::to_vec(&json!({"code": join_sess.sas_code})).unwrap()),
    )
    .await;
    assert_eq!(app_resp.status(), 200);

    let creds = match poll_worker_join_once(&dir_worker, coord_lan_addr, &join_sess)
        .await
        .expect("worker receives sealed credentials")
    {
        PollJoinStatus::Approved(c) => c,
        other => panic!("expected Approved, got {other:?}"),
    };

    // Boot REAL crate::node::node_router configured exclusively from worker_credentials.json!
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
    let _ = creds;
    let real_app = crate::node::node_router(nstate, "127.0.0.1".to_string());
    let real_srv = tokio::spawn(async move {
        let _ = axum::serve(
            worker_listener,
            real_app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    // Coordinator probes /health and /hardware over lan://<worker_addr> on the real axum::serve node_router!
    let paired_node_cfg = coord_state
        .config
        .read()
        .unwrap()
        .nodes
        .get("real-worker-01")
        .cloned()
        .expect("paired worker in Config.nodes");
    let ver = crate::node_health::probe_once("real-worker-01", &paired_node_cfg, 3.0)
        .await
        .expect("signed lan:// /health probe against real locaility-node must succeed");
    assert_eq!(ver.as_deref(), Some(crate::kit::VERSION));

    let hw = crate::hardware_caps::probe_remote_hardware("real-worker-01", &paired_node_cfg, 3.0)
        .await
        .expect("signed lan:// /hardware probe against real locaility-node must succeed");
    assert!(!hw.info.os.is_empty());

    // Worker booted AFTER admin approval: POST /admin/nodes/discover must hydrate
    // reserve-honoring paired worker slots once live /hardware becomes reachable!
    assert_eq!(
        coord_state
            .config
            .read()
            .unwrap()
            .slots
            .iter()
            .filter(|s| s.node.as_deref() == Some("real-worker-01"))
            .count(),
        0
    );
    let disc_after_boot =
        crate::admin::nodes_discover(State(coord_state.clone()), HeaderMap::new()).await;
    assert_eq!(disc_after_boot.status(), 200);
    assert!(
        coord_state
            .config
            .read()
            .unwrap()
            .slots
            .iter()
            .any(|s| s.node.as_deref() == Some("real-worker-01")),
        "paired worker slots must hydrate automatically once locaility-node comes online after approval"
    );
    assert!(
        !crate::lan::pairing::store::load_approved_nodes(&dir_coord)["real-worker-01"]
            .slots_json
            .is_empty(),
        "approved_nodes.json slots_json must persist hydrated slots"
    );

    // Missing bearer token or wrong HMAC signing key over lan:// must be rejected (401) by real locaility-node!
    let mut no_auth_cfg = paired_node_cfg.clone();
    no_auth_cfg.token_env = "LOCAILITY_TEST_MISSING_BEARER_M3".to_string();
    no_auth_cfg.signing_key_env = Some("LOCAILITY_TEST_MISSING_SIGN_M3".to_string());
    assert!(
        crate::hardware_caps::probe_remote_hardware("real-worker-01", &no_auth_cfg, 3.0)
            .await
            .is_err(),
        "unauthenticated request to paired locaility-node /hardware must fail closed"
    );

    crate::node_auth::register_paired_secret(
        "LOCAILITY_PAIRED_TEST_WRONG_SIGN_M3",
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
    );
    let mut wrong_sig_cfg = paired_node_cfg.clone();
    wrong_sig_cfg.signing_key_env = Some("LOCAILITY_PAIRED_TEST_WRONG_SIGN_M3".to_string());
    assert!(
        crate::hardware_caps::probe_remote_hardware("real-worker-01", &wrong_sig_cfg, 3.0)
            .await
            .is_err(),
        "wrong-HMAC-key request to paired locaility-node /hardware must fail closed"
    );

    real_srv.abort();
    coord_lan_srv.abort();
    cleanup(&dir_coord);
    cleanup(&dir_worker);
}
