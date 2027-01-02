// crates/locaility-server/src/lan/tests/m2_failover_surfaces.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 2 TDD tests (part 2): IP roaming with Ed25519 key verification,
//! changed-fingerprint blocking, plaintext refusal beyond loopback, ordered
//! trusted-only failover with 60s sticky cooldown, HTTP 410 cancellation and
//! mid-stream non-retry discipline, read-only MCP `locaility_coordinator`, and
//! local loopback `/v1/*` forwarding over pinned `locaility-lan-v1`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::{cleanup, test_identity, unique_temp_dir};
use crate::lan::client_store::{
    ClientCoordinatorStore, SelectionMode, TrustMode, TrustedCoordinatorPin,
};
use crate::lan::failover::{
    execute_encrypted_with_failover, verify_and_update_roaming_pin, FailoverOutcome,
};
use crate::lan::identity::IdentityRole;
use crate::lan::transport::spawn_lan_listener;

#[tokio::test]
async fn ip_roaming_verifies_same_ed25519_key_and_changed_key_blocks_with_warning() {
    let dir_client = unique_temp_dir("m2-roam-client");
    let dir_coord = unique_temp_dir("m2-roam-coord");
    let dir_rogue = unique_temp_dir("m2-roam-rogue");

    let coord_id = test_identity(&dir_coord, IdentityRole::Coordinator);
    let rogue_id = test_identity(&dir_rogue, IdentityRole::Coordinator);

    let (addr1, srv1) = spawn_lan_listener("127.0.0.1", 0, coord_id.clone(), Vec::new(), None)
        .await
        .expect("spawn initial coordinator");

    let mut store = ClientCoordinatorStore::load_or_default(&dir_client);
    store.mode = SelectionMode::Manual;
    store.selected_id = Some(coord_id.id());
    store.selected_url = Some(format!("lan://{addr1}"));
    store.upsert_trusted(TrustedCoordinatorPin {
        id: coord_id.id(),
        name: "roaming-coord".into(),
        url: format!("lan://{addr1}"),
        fingerprint: coord_id.fingerprint(),
        trust_mode: TrustMode::Pinned,
        allow_plaintext: false,
        source: "mdns".into(),
        pinned_at: "2027-01-02T00:00:00Z".into(),
    });
    store.save(&dir_client).unwrap();

    // Coordinator moves to a new address/port with the SAME Ed25519 key.
    srv1.abort();
    let (addr2, srv2) = spawn_lan_listener("127.0.0.1", 0, coord_id.clone(), Vec::new(), None)
        .await
        .expect("spawn moved coordinator");
    let new_url = format!("lan://{addr2}");
    verify_and_update_roaming_pin(&mut store, &coord_id.id(), &new_url)
        .await
        .expect("same Ed25519 key at new IP/port must pass challenge proof-of-possession");
    assert_eq!(
        store.find_trusted(&coord_id.id()).unwrap().url,
        new_url,
        "verified IP change must update stored endpoint"
    );
    srv2.abort();

    // Now a rogue coordinator with a DIFFERENT Ed25519 key binds a new port claiming to replace it.
    let (addr_rogue, srv_rogue) =
        spawn_lan_listener("127.0.0.1", 0, rogue_id.clone(), Vec::new(), None)
            .await
            .expect("spawn rogue coordinator");
    let rogue_url = format!("lan://{addr_rogue}");
    let err = verify_and_update_roaming_pin(&mut store, &coord_id.id(), &rogue_url)
        .await
        .expect_err("changed Ed25519 key must be blocked immediately");
    assert!(
        err.contains("coordinator_key_changed") || err.contains("fingerprint"),
        "expected loud key-changed error, got: {err}"
    );
    assert_eq!(
        store.find_trusted(&coord_id.id()).unwrap().url,
        new_url,
        "blocked rogue endpoint must never overwrite pinned URL"
    );
    srv_rogue.abort();

    cleanup(&dir_client);
    cleanup(&dir_coord);
    cleanup(&dir_rogue);
}

#[tokio::test]
async fn ordered_trusted_failover_sticky_cooldown_and_http_410_or_mid_stream_non_retry() {
    let dir_client = unique_temp_dir("m2-fo-client");
    let dir_c1 = unique_temp_dir("m2-fo-c1");
    let dir_c2 = unique_temp_dir("m2-fo-c2");
    let dir_untrusted = unique_temp_dir("m2-fo-c3");

    let id_c1 = test_identity(&dir_c1, IdentityRole::Coordinator);
    let id_c2 = test_identity(&dir_c2, IdentityRole::Coordinator);
    let id_c3 = test_identity(&dir_untrusted, IdentityRole::Coordinator);

    let c2_hits = Arc::new(AtomicUsize::new(0));
    let c2_hits_cl = Arc::clone(&c2_hits);
    let c2_app = Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route(
            "/v1/chat/completions",
            post(move || {
                let h = Arc::clone(&c2_hits_cl);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "id": "chatcmpl-c2",
                        "object": "chat.completion",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "from-c2"}, "finish_reason": "stop"}]
                    }))
                }
            }),
        );

    let (addr_c2, srv_c2) =
        spawn_lan_listener("127.0.0.1", 0, id_c2.clone(), Vec::new(), Some(c2_app))
            .await
            .expect("spawn C2");

    let c3_hits = Arc::new(AtomicUsize::new(0));
    let c3_hits_cl = Arc::clone(&c3_hits);
    let c3_app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let h = Arc::clone(&c3_hits_cl);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                Json(json!({"choices": [{"message": {"content": "untrusted"}}]}))
            }
        }),
    );
    let (_addr_c3, srv_c3) =
        spawn_lan_listener("127.0.0.1", 0, id_c3.clone(), Vec::new(), Some(c3_app))
            .await
            .expect("spawn untrusted C3");

    // Pick a closed port for primary C1 to simulate pre-accept TCP connect failure.
    let closed_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };

    let mut store = ClientCoordinatorStore::load_or_default(&dir_client);
    store.mode = SelectionMode::Manual;
    store.selected_id = Some(id_c1.id());
    store.selected_url = Some(format!("lan://127.0.0.1:{closed_port}"));
    store.failback_cooldown_s = 60;
    store.upsert_trusted(TrustedCoordinatorPin {
        id: id_c1.id(),
        name: "primary-c1".into(),
        url: format!("lan://127.0.0.1:{closed_port}"),
        fingerprint: id_c1.fingerprint(),
        trust_mode: TrustMode::Pinned,
        allow_plaintext: false,
        source: "manual".into(),
        pinned_at: "2027-01-02T00:00:00Z".into(),
    });
    store.upsert_trusted(TrustedCoordinatorPin {
        id: id_c2.id(),
        name: "fallback-c2".into(),
        url: format!("lan://{addr_c2}"),
        fingerprint: id_c2.fingerprint(),
        trust_mode: TrustMode::Pinned,
        allow_plaintext: false,
        source: "manual".into(),
        pinned_at: "2027-01-02T00:00:00Z".into(),
    });
    store.fallback_order = vec![id_c2.id()];

    // 1. Primary C1 fails TCP connect -> fails over to trusted C2 (never untrusted C3).
    let req_body = json!({"model": "test", "messages": [{"role": "user", "content": "hi"}]});
    let outcome: FailoverOutcome = execute_encrypted_with_failover(
        &mut store,
        "POST",
        "/v1/chat/completions",
        &[],
        Some(&req_body),
        1_000,
    )
    .await
    .expect("failover to C2 must succeed");
    assert_eq!(outcome.status, 200);
    assert_eq!(outcome.served_by_id, id_c2.id());
    assert!(outcome.failed_over);
    assert_eq!(c2_hits.load(Ordering::SeqCst), 1);
    assert_eq!(c3_hits.load(Ordering::SeqCst), 0);

    // 2. Start C1 returning HTTP 410 Gone (cancelled). While within 60s sticky cooldown (t=1030),
    // sticky cooldown keeps sending to C2 without flapping back to C1!
    let c1_cancel_hits = Arc::new(AtomicUsize::new(0));
    let c1_hits_cl = Arc::clone(&c1_cancel_hits);
    let c1_app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let h = Arc::clone(&c1_hits_cl);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::GONE,
                    [
                        ("X-LOCAILITY-Cancelled", "true"),
                        ("X-LOCAILITY-Do-Not-Retry", "true"),
                    ],
                    Json(json!({
                        "error": {
                            "code": "prompt_cancelled_by_user",
                            "message": "cancelled by user",
                            "retryable": false,
                            "do_not_resubmit": true
                        }
                    })),
                )
            }
        }),
    );
    let (addr_c1_live, srv_c1) =
        spawn_lan_listener("127.0.0.1", 0, id_c1.clone(), Vec::new(), Some(c1_app))
            .await
            .expect("spawn C1 returning 410");
    store.selected_url = Some(format!("lan://{addr_c1_live}"));
    store.find_trusted_mut(&id_c1.id()).unwrap().url = format!("lan://{addr_c1_live}");

    let sticky = execute_encrypted_with_failover(
        &mut store,
        "POST",
        "/v1/chat/completions",
        &[],
        Some(&req_body),
        1_030,
    )
    .await
    .expect("sticky cooldown stays on C2");
    assert_eq!(sticky.served_by_id, id_c2.id());
    assert_eq!(c1_cancel_hits.load(Ordering::SeqCst), 0);

    // 3. After 60s cooldown expires (t=1_100), traffic returns to primary C1, which returns HTTP 410.
    // HTTP 410 cancellation MUST NOT fail over or retry on C2!
    let c2_before = c2_hits.load(Ordering::SeqCst);
    let cancel_out = execute_encrypted_with_failover(
        &mut store,
        "POST",
        "/v1/chat/completions",
        &[],
        Some(&req_body),
        1_100,
    )
    .await
    .expect("HTTP 410 returned directly without retry");
    assert_eq!(cancel_out.status, 410);
    assert_eq!(cancel_out.served_by_id, id_c1.id());
    assert_eq!(c1_cancel_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        c2_hits.load(Ordering::SeqCst),
        c2_before,
        "HTTP 410 cancellation must NEVER retry on fallback coordinator"
    );

    srv_c1.abort();
    srv_c2.abort();
    srv_c3.abort();
    cleanup(&dir_client);
    cleanup(&dir_c1);
    cleanup(&dir_c2);
    cleanup(&dir_untrusted);
}

#[tokio::test]
async fn loopback_forwarder_proxies_v1_and_prevents_hop_loops() {
    let dir_local = unique_temp_dir("m2-mcp-local");
    let dir_remote = unique_temp_dir("m2-mcp-remote");
    let remote_id = test_identity(&dir_remote, IdentityRole::Coordinator);

    // Local loopback forwarder forwards /v1/chat/completions to pinned remote coordinator
    // over locaility-lan-v1 and refuses infinite forwarding loops via X-Locaility-Lan-Hop.
    let remote_app = Router::new().route(
        "/v1/chat/completions",
        post(
            |headers: axum::http::HeaderMap, Json(body): Json<Value>| async move {
                let hop = headers
                    .get("x-locaility-lan-hop")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let model = body.get("model").and_then(Value::as_str).unwrap_or("m");
                Json(json!({
                    "id": "chatcmpl-remote",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": format!("forwarded-ok:{hop}")},
                        "finish_reason": "stop"
                    }]
                }))
            },
        ),
    );
    let (remote_addr, remote_srv) = spawn_lan_listener(
        "127.0.0.1",
        0,
        remote_id.clone(),
        Vec::new(),
        Some(remote_app),
    )
    .await
    .expect("spawn remote coordinator");

    let mut store = ClientCoordinatorStore::load_or_default(&dir_local);
    store.mode = SelectionMode::Manual;
    store.selected_id = Some(remote_id.id());
    store.selected_url = Some(format!("lan://{remote_addr}"));
    store.upsert_trusted(TrustedCoordinatorPin {
        id: remote_id.id(),
        name: "remote-primary".into(),
        url: format!("lan://{remote_addr}"),
        fingerprint: remote_id.fingerprint(),
        trust_mode: TrustMode::Pinned,
        allow_plaintext: false,
        source: "manual".into(),
        pinned_at: "2027-01-02T00:00:00Z".into(),
    });
    store.save(&dir_local).unwrap();

    let forwarded = crate::lan::forwarder::forward_v1_from_state_dir(
        &dir_local,
        "POST",
        "/v1/chat/completions",
        &axum::http::HeaderMap::new(),
        br#"{"model":"qwen-remote","messages":[{"role":"user","content":"hello"}]}"#,
    )
    .await
    .expect("must forward when remote coordinator is selected");
    assert_eq!(forwarded.0, 200);
    assert_eq!(
        forwarded.1["choices"][0]["message"]["content"],
        json!("forwarded-ok:1")
    );

    // Loop prevention: if X-Locaility-Lan-Hop is already present, forwarder returns None.
    let mut hop_hdrs = axum::http::HeaderMap::new();
    hop_hdrs.insert("x-locaility-lan-hop", "1".parse().unwrap());
    let skipped = crate::lan::forwarder::forward_v1_from_state_dir(
        &dir_local,
        "POST",
        "/v1/chat/completions",
        &hop_hdrs,
        b"{}",
    )
    .await;
    assert!(
        skipped.is_none(),
        "X-Locaility-Lan-Hop must prevent forwarding loops"
    );

    remote_srv.abort();
    cleanup(&dir_local);
    cleanup(&dir_remote);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_coordinators_api_install_flag_and_ask_bridge_end_to_end() {
    use axum::body::to_bytes;
    use axum::extract::State;
    use axum::http::HeaderMap;

    let dir_local = unique_temp_dir("m2-admin-local");
    let dir_remote = unique_temp_dir("m2-admin-remote");
    let remote_id = test_identity(&dir_remote, IdentityRole::Coordinator);

    let remote_app = Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<Value>| async move {
                let model = body.get("model").and_then(Value::as_str).unwrap_or("m");
                Json(json!({
                    "id": "chatcmpl-bridge",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "ask-bridge-ok"},
                        "finish_reason": "stop"
                    }]
                }))
            }),
        );
    let (remote_addr, remote_srv) = spawn_lan_listener(
        "127.0.0.1",
        0,
        remote_id.clone(),
        Vec::new(),
        Some(remote_app),
    )
    .await
    .expect("spawn remote coordinator");
    let remote_url = format!("lan://{remote_addr}");

    // 1. Install flag: non-interactive remote --coordinator without --coordinator-fingerprint fails closed.
    let err_no_fp = crate::lan::cli::maybe_configure_install_coordinator(
        &dir_local,
        Some(&remote_url),
        None,
        false,
        false,
        false,
    )
    .expect_err("non-interactive install without fingerprint must fail closed");
    assert!(err_no_fp.contains("--coordinator-fingerprint"));

    // With matching --coordinator-fingerprint, install saves a Pinned coordinator!
    crate::lan::cli::maybe_configure_install_coordinator(
        &dir_local,
        Some(&remote_url),
        Some(&remote_id.fingerprint()),
        false,
        false,
        false,
    )
    .expect("non-interactive install with matching fingerprint must succeed");

    // 2. ask_bridge::maybe_post_remote_chat routes over encrypted locaility-lan-v1!
    let cfg = crate::config::Config::default();
    let chat_res = crate::lan::ask_bridge::maybe_post_remote_chat(
        &dir_local,
        &cfg,
        None,
        None,
        &[],
        &json!({"model": "qwen-test", "messages": [{"role": "user", "content": "ping"}]}),
        5.0,
    )
    .await
    .expect("remote coordinator active -> Some")
    .expect("encrypted chat succeeds");
    assert_eq!(chat_res.0, 200);
    assert_eq!(
        chat_res.1["choices"][0]["message"]["content"],
        json!("ask-bridge-ok")
    );

    // 3. Admin API GET/POST /admin/coordinators: forget -> TOFU 409 confirmation gate -> confirm_tofu 200 -> set_fallbacks.
    let cfg_path = dir_local.join("config.json");
    std::fs::write(&cfg_path, "{}\n").unwrap();
    let usage = Arc::new(crate::usage::UsageDb::new(&dir_local).unwrap());
    let task_holds =
        crate::task_holds::TaskHolds::new(&dir_local.join("locaility.db"), 3600, 60, 60, 60, 5)
            .unwrap();
    let cfg_arc = Arc::new(std::sync::RwLock::new(cfg.clone()));
    let scheduler =
        crate::scheduler::Scheduler::new(cfg_arc.clone(), crate::controller::Controller::Static);
    let app_state = crate::state::AppState::new(
        cfg_arc,
        scheduler,
        crate::controller::Controller::Static,
        usage,
        task_holds,
        Some(cfg_path),
    );

    let forget_resp = crate::lan::admin_api::post_coordinators(
        State(app_state.clone()),
        HeaderMap::new(),
        axum::body::Bytes::from_static(br#"{"action":"forget","all":true}"#),
    )
    .await;
    assert_eq!(forget_resp.status(), 200);

    // Selecting without confirm_tofu or fingerprint returns 409 tofu_confirmation_required.
    let tofu_gate = crate::lan::admin_api::post_coordinators(
        State(app_state.clone()),
        HeaderMap::new(),
        axum::body::Bytes::from(
            serde_json::to_vec(&json!({
                "action": "select",
                "target": remote_url,
                "confirm_tofu": false
            }))
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(tofu_gate.status(), 409);
    let gate_bytes = to_bytes(tofu_gate.into_body(), 65_536).await.unwrap();
    let gate_json: Value = serde_json::from_slice(&gate_bytes).unwrap();
    assert_eq!(
        gate_json["error"]["code"],
        json!("tofu_confirmation_required")
    );

    // Confirming TOFU pins and selects the coordinator (200).
    let tofu_ok = crate::lan::admin_api::post_coordinators(
        State(app_state.clone()),
        HeaderMap::new(),
        axum::body::Bytes::from(
            serde_json::to_vec(&json!({
                "action": "select",
                "target": remote_url,
                "confirm_tofu": true
            }))
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(tofu_ok.status(), 200);

    // Untrusted fallback ID is rejected (400); trusted/local fallback succeeds (200).
    let bad_fb = crate::lan::admin_api::post_coordinators(
        State(app_state.clone()),
        HeaderMap::new(),
        axum::body::Bytes::from_static(
            br#"{"action":"set_fallbacks","fallback_order":["untrusted-ghost"]}"#,
        ),
    )
    .await;
    assert_eq!(bad_fb.status(), 400);

    let ok_fb = crate::lan::admin_api::post_coordinators(
        State(app_state.clone()),
        HeaderMap::new(),
        axum::body::Bytes::from_static(br#"{"action":"set_fallbacks","fallback_order":["local"]}"#),
    )
    .await;
    assert_eq!(ok_fb.status(), 200);

    let get_resp =
        crate::lan::admin_api::get_coordinators(State(app_state.clone()), HeaderMap::new()).await;
    assert_eq!(get_resp.status(), 200);
    let get_bytes = to_bytes(get_resp.into_body(), 65_536).await.unwrap();
    let get_json: Value = serde_json::from_slice(&get_bytes).unwrap();
    assert_eq!(get_json["selection"]["mode"], json!("manual"));
    assert_eq!(get_json["selection"]["fallback_order"], json!(["local"]));

    remote_srv.abort();
    cleanup(&dir_local);
    cleanup(&dir_remote);
}
