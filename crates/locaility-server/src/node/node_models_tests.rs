// crates/locaility-server/src/node/node_models_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit, HTTP/security, CLI, and MCP tests for remote worker model inspection,
//! dry-run planning, and opt-in downloads (issue #59).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use tokio::net::TcpListener;

use crate::events::{EventBus, DOWNLOAD_SCHEDULED, DOWNLOAD_STARTED};
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::{node_router, parse_args, test_state_with_options, NodeState};
use crate::node_models::config_allow_downloads;
use crate::node_transport;

fn write_hf_fixtures(fx: &Path) {
    std::fs::write(
        fx.join("model_acme_test-tool.json"),
        json!({
            "id": "acme/test-tool",
            "gated": false,
            "downloads": 500,
            "likes": 25,
            "lastModified": "2026-01-15T00:00:00Z",
            "pipeline_tag": "automatic-speech-recognition",
            "siblings": [{"rfilename": "model.safetensors", "size": 104857600}]
        })
        .to_string(),
    )
    .unwrap();
    let hits = json!([
        {
            "id": "acme/test-tool",
            "gated": false,
            "downloads": 500,
            "likes": 25,
            "lastModified": "2026-01-15T00:00:00Z",
            "pipeline_tag": "automatic-speech-recognition",
            "tags": ["whisper", "speech"]
        }
    ]);
    for sort in ["downloads", "trendingScore"] {
        std::fs::write(
            fx.join(format!(
                "search_automatic-speech-recognition__{sort}__none.json"
            )),
            hits.to_string(),
        )
        .unwrap();
    }
}

fn write_hardware_json(fx: &Path, disk_free_bytes: u64) -> PathBuf {
    let path = fx.join("hardware.json");
    std::fs::write(
        &path,
        json!({
            "profile": "cpu",
            "ram_total_bytes": 64u64 * 1024 * 1024 * 1024,
            "ram_available_bytes": 48u64 * 1024 * 1024 * 1024,
            "disk_free_bytes": disk_free_bytes
        })
        .to_string(),
    )
    .unwrap();
    path
}

fn write_worker_config(dir: &Path, allow_downloads: bool) {
    std::fs::write(
        dir.join("config.json"),
        json!({
            "allow_downloads": allow_downloads,
            "slots": [{"name": "slot1", "role": "general", "memory_gib": 24.0, "max_concurrency": 1}],
            "finder": {"disk_margin_gib": 1.0, "large_download_gib": 50.0, "quiet_hours": "02:00-08:00"},
            "models": {}
        })
        .to_string(),
    )
    .unwrap();
}

async fn spawn_worker(state: NodeState) -> (String, tokio::task::JoinHandle<()>) {
    let app = node_router(state, "127.0.0.1".to_string());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

fn signed_headers(token: &str, method: &str, url: &str, body: &[u8]) -> Vec<(String, String)> {
    let mut hdrs = vec![("authorization".to_string(), format!("Bearer {token}"))];
    hdrs.extend(node_transport::signed_request_headers(
        method, url, body, token,
    ));
    hdrs
}

#[test]
fn config_allow_downloads_defaults_false_and_parses_both_shapes() {
    let dir = unique_temp_dir("locaility-node-models-cfg");
    assert!(!config_allow_downloads(&dir.join("missing.json")));

    let p = dir.join("config.json");
    std::fs::write(&p, "{}").unwrap();
    assert!(!config_allow_downloads(&p));

    std::fs::write(&p, r#"{"allow_downloads": true}"#).unwrap();
    assert!(config_allow_downloads(&p));

    std::fs::write(&p, r#"{"node": {"allow_downloads": true}}"#).unwrap();
    assert!(config_allow_downloads(&p));

    std::fs::write(
        &p,
        r#"{"allow_downloads": false, "node": {"allow_downloads": true}}"#,
    )
    .unwrap();
    assert!(!config_allow_downloads(&p));

    let a_default = parse_args(std::iter::empty::<String>()).unwrap();
    assert!(!a_default.allow_downloads);
    let a_opt = parse_args(["--allow-downloads"].into_iter().map(str::to_string)).unwrap();
    assert!(a_opt.allow_downloads);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn worker_auth_ordering_401_before_403_and_hmac_rejection() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("locaility-node-models-auth");
        write_worker_config(&dir, false);
        let events = Arc::new(EventBus::new());
        let state = test_state_with_options(
            events,
            Some("worker-secret-token"),
            Some("worker-a"),
            dir.clone(),
            false,
            true,
        );
        let (base, handle) = spawn_worker(state).await;

        // 1. Missing bearer token on all 3 endpoints -> 401 (never 403).
        for (method, path, body) in [
            ("GET", "/models", Vec::new()),
            (
                "POST",
                "/models/plan",
                br#"{"repo":"acme/test-tool","capability":"speech-to-text"}"#.to_vec(),
            ),
            (
                "POST",
                "/models/download",
                br#"{"repo":"acme/test-tool","capability":"speech-to-text","confirmed":true}"#
                    .to_vec(),
            ),
        ] {
            let (st, _) =
                http_client::http_json_ca(method, &format!("{base}{path}"), &[], body, 5.0, None)
                    .await
                    .unwrap();
            assert_eq!(st, 401, "{method} {path} without auth must return 401");
        }

        // 2. Wrong bearer token -> 401 (never 403).
        let dl_url = format!("{base}/models/download");
        let dl_body =
            br#"{"repo":"acme/test-tool","capability":"speech-to-text","confirmed":true}"#.to_vec();
        let (st, _) = http_client::http_json_ca(
            "POST",
            &dl_url,
            &[(
                "authorization".to_string(),
                "Bearer wrong-token".to_string(),
            )],
            dl_body.clone(),
            5.0,
            None,
        )
        .await
        .unwrap();
        assert_eq!(st, 401);

        // 3. Valid bearer token without HMAC signature (require_signed=true) -> 401 (never 403).
        let (st, _) = http_client::http_json_ca(
            "POST",
            &dl_url,
            &[(
                "authorization".to_string(),
                "Bearer worker-secret-token".to_string(),
            )],
            dl_body.clone(),
            5.0,
            None,
        )
        .await
        .unwrap();
        assert_eq!(st, 401);

        // 4. Valid bearer token + tampered HMAC signature -> 401 (never 403).
        let mut bad_sig = signed_headers("worker-secret-token", "POST", &dl_url, &dl_body);
        bad_sig.last_mut().unwrap().1 = format!("v1={}", "0".repeat(64));
        let (st, _) =
            http_client::http_json_ca("POST", &dl_url, &bad_sig, dl_body.clone(), 5.0, None)
                .await
                .unwrap();
        assert_eq!(st, 401);

        // 5. Valid bearer + valid HMAC signature with allow_downloads=false -> 403 downloads_disabled.
        let ok_hdrs = signed_headers("worker-secret-token", "POST", &dl_url, &dl_body);
        let (st, resp) = http_client::http_json_ca("POST", &dl_url, &ok_hdrs, dl_body, 5.0, None)
            .await
            .unwrap();
        assert_eq!(st, 403);
        assert_eq!(resp["error"]["code"].as_str(), Some("downloads_disabled"));
        let dumped = resp.to_string();
        assert!(!dumped.contains("worker-secret-token"));

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn worker_models_inventory_and_plan_dry_run_writes_nothing() {
    let _lock = lock_env();
    let fx = unique_temp_dir("locaility-node-models-plan-fx");
    write_hf_fixtures(&fx);
    let hw = write_hardware_json(&fx, 200u64 * 1024 * 1024 * 1024);
    let _g1 = EnvGuard::set("LOCAILITY_HF_FIXTURES", &fx);
    let _g2 = EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("locaility-node-models-plan");
        write_worker_config(&dir, false);
        let events = Arc::new(EventBus::new());
        let state = test_state_with_options(
            events,
            Some("tok"),
            Some("gpu-1"),
            dir.clone(),
            false,
            false,
        );
        let (base, handle) = spawn_worker(state).await;
        let auth = vec![("authorization", "Bearer tok".to_string())];

        let (st, inv) = http_client::get_json(&format!("{base}/models"), &auth, 5.0)
            .await
            .unwrap();
        assert_eq!(st, 200);
        assert_eq!(inv["node_id"].as_str(), Some("gpu-1"));
        assert_eq!(inv["allow_downloads"].as_bool(), Some(false));
        assert_eq!(inv["download_running"].as_bool(), Some(false));
        assert!(inv["disk_free_gib"].as_f64().unwrap_or(0.0) > 100.0);
        assert_eq!(inv["slots"].as_array().map(Vec::len), Some(1));

        // Even if the request attempts download=true + confirmed=true, /models/plan stays strictly dry-run.
        let plan_req = json!({
            "repo": "acme/test-tool",
            "capability": "speech-to-text",
            "download": true,
            "confirmed": true
        });
        let (st, plan) =
            http_client::post_json(&format!("{base}/models/plan"), &auth, &plan_req, 5.0)
                .await
                .unwrap();
        assert_eq!(st, 200);
        assert_eq!(plan["dry_run"].as_bool(), Some(true));
        assert_eq!(plan["downloaded"].as_bool(), Some(false));
        assert_eq!(plan["fits"].as_bool(), Some(true));
        assert!(plan["download_size_gib"].as_f64().unwrap_or(0.0) > 0.0);
        assert!(plan["memory_estimate_gib"].as_f64().unwrap_or(0.0) > 0.0);
        assert!(plan["slot_budget_gib"].as_f64().unwrap_or(0.0) > 0.0);
        assert!(
            plan["disk_free_after_gib"].as_f64().unwrap_or(0.0)
                < plan["disk_free_before_gib"].as_f64().unwrap_or(0.0)
        );
        assert!(plan["quiet_hours"].as_str().is_some());

        // Dry-run must write zero files into worker state dir.
        let mut entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        entries.sort();
        assert_eq!(entries, vec!["config.json".to_string()]);

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&fx);
    });
}

#[test]
fn worker_download_confirmation_lock_and_schedule_events() {
    let _lock = lock_env();
    let fx = unique_temp_dir("locaility-node-models-dl-fx");
    write_hf_fixtures(&fx);
    let hw = write_hardware_json(&fx, 200u64 * 1024 * 1024 * 1024);
    let _g1 = EnvGuard::set("LOCAILITY_HF_FIXTURES", &fx);
    let _g2 = EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("locaility-node-models-dl");
        write_worker_config(&dir, true);
        let events = Arc::new(EventBus::new());
        let mut rx = events.subscribe();
        let state = test_state_with_options(
            Arc::clone(&events),
            Some("tok"),
            Some("gpu-2"),
            dir.clone(),
            true,
            false,
        );
        let gate = Arc::clone(&state.download_gate);
        let (base, handle) = spawn_worker(state).await;
        let auth = vec![("authorization", "Bearer tok".to_string())];
        let dl_url = format!("{base}/models/download");

        // 1. Reject missing confirmation.
        let (st, resp) = http_client::post_json(
            &dl_url,
            &auth,
            &json!({"repo": "acme/test-tool", "capability": "speech-to-text"}),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(st, 400);
        assert_eq!(resp["error"]["code"].as_str(), Some("confirmation_required"));

        // 2. Reject confirmed=false.
        let (st, resp) = http_client::post_json(
            &dl_url,
            &auth,
            &json!({"repo": "acme/test-tool", "capability": "speech-to-text", "confirmed": false}),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(st, 400);
        assert_eq!(resp["error"]["code"].as_str(), Some("confirmation_required"));

        // 3. Single-download lock serialization -> 409 when held.
        let held = gate.lock().await;
        let (st, resp) = http_client::post_json(
            &dl_url,
            &auth,
            &json!({"repo": "acme/test-tool", "capability": "speech-to-text", "confirmed": true, "schedule": true}),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(st, 409);
        assert_eq!(resp["error"]["code"].as_str(), Some("download_in_progress"));
        drop(held);

        // 4. Confirmed schedule succeeds, queues pending download, and emits started + scheduled events.
        let (st, resp) = http_client::post_json(
            &dl_url,
            &auth,
            &json!({"repo": "acme/test-tool", "capability": "speech-to-text", "confirmed": true, "schedule": true}),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(st, 200, "unexpected body: {resp}");
        assert_eq!(resp["scheduled"].as_bool(), Some(true));
        assert_eq!(resp["node_id"].as_str(), Some("gpu-2"));

        let ev1 = rx.recv().await.unwrap();
        let ev2 = rx.recv().await.unwrap();
        assert_eq!(ev1.event_type, DOWNLOAD_STARTED);
        assert_eq!(ev2.event_type, DOWNLOAD_SCHEDULED);
        assert_eq!(ev2.node.as_deref(), Some("gpu-2"));

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&fx);
    });
}

#[path = "node_models_coord_tests.rs"]
mod coord_tests;
