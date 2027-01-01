// gateway/src/node_models_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit, HTTP/security, CLI, and MCP tests for remote worker model inspection,
//! dry-run planning, and opt-in downloads (issue #59).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::config::{Config, NodeConfig};
use crate::controller::Controller;
use crate::events::{EventBus, DOWNLOAD_FAILED, DOWNLOAD_SCHEDULED, DOWNLOAD_STARTED};
use crate::finder::commands::{cmd_need, NeedOpts};
use crate::finder::commands_write::cmd_get;
use crate::finder::remote::remote_need_report;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::{node_router, parse_args, test_state_with_options, NodeState};
use crate::node_models::config_allow_downloads;
use crate::node_transport;
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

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

async fn spawn_coordinator(
    cfg: Config,
    state_dir: &Path,
) -> (String, Arc<EventBus>, tokio::task::JoinHandle<()>) {
    let usage = Arc::new(UsageDb::new(state_dir).unwrap());
    let holds = TaskHolds::new(&state_dir.join("locaility.db"), 3600, 60, 60, 60, 5).unwrap();
    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = Scheduler::new(Arc::clone(&cfg_arc), Controller::Static);
    let app_state = AppState::new(
        cfg_arc,
        sched,
        Controller::Static,
        usage,
        holds,
        Some(state_dir.join("config.json")),
    );
    let events = Arc::clone(&app_state.events);
    let app = crate::router(app_state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), events, handle)
}

async fn raw_http_status(addr: &str, req_text: &str) -> (u16, String) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(req_text.as_bytes()).await.unwrap();
    let _ = stream.flush().await;
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf).await;
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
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

#[test]
fn coordinator_admin_proxy_security_and_cli_mcp_end_to_end() {
    let _lock = lock_env();
    let fx = unique_temp_dir("locaility-coord-dl-fx");
    write_hf_fixtures(&fx);
    let hw = write_hardware_json(&fx, 200u64 * 1024 * 1024 * 1024);
    let _g1 = EnvGuard::set("LOCAILITY_HF_FIXTURES", &fx);
    let _g2 = EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);
    let _g3 = EnvGuard::set("TEST_COORD_ADMIN_59", "coord-admin-secret");
    let _g4 = EnvGuard::set("TEST_WORKER_TOK_59", "worker-tok-59");

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let worker_dir = unique_temp_dir("locaility-coord-dl-worker");
        let coord_dir = unique_temp_dir("locaility-coord-dl-coord");
        write_worker_config(&worker_dir, false);
        let worker_events = Arc::new(EventBus::new());
        let worker_state = test_state_with_options(
            worker_events,
            Some("worker-tok-59"),
            Some("w1"),
            worker_dir.clone(),
            false,
            true,
        );
        let (worker_url, worker_handle) = spawn_worker(worker_state).await;

        let mut cfg = Config::default();
        cfg.gateway.admin_token_env = "TEST_COORD_ADMIN_59".to_string();
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "w1".to_string(),
            NodeConfig {
                url: worker_url, uuid: None,
                token_env: "TEST_WORKER_TOK_59".to_string(),
                timeout_s: 15.0,
                tags: vec!["gpu".to_string()],
                models: Vec::new(),
                weight: 1.0,
                priority: 0,
                enabled: true,
                node_id: Some("w1".to_string()),
                allow_plaintext: true,
                ca_cert: None,
                signing_key_env: None,
            },
        );
        cfg.nodes = nodes;
        std::fs::write(
            coord_dir.join("config.json"),
            json!({
                "gateway": {"admin_token_env": "TEST_COORD_ADMIN_59"},
                "finder": {"disk_margin_gib": 1.0, "large_download_gib": 50.0},
                "slots": [{"name": "slot1", "role": "general", "memory_gib": 24.0}],
                "models": {}
            })
            .to_string(),
        )
        .unwrap();

        let (coord_url, coord_events, coord_handle) = spawn_coordinator(cfg, &coord_dir).await;
        let _gw_env = EnvGuard::set("LOCAILITY_GATEWAY_URL", &coord_url);
        let coord_addr = coord_url.trim_start_matches("http://");
        let admin_hdrs = vec![("authorization", "Bearer coord-admin-secret".to_string())];
        let mut coord_rx = coord_events.subscribe();

        // 1. Admin auth required on all 3 coordinator proxy endpoints.
        for (method, path, body) in [
            ("GET", "/admin/nodes/w1/models", Vec::new()),
            (
                "POST",
                "/admin/nodes/w1/download/plan",
                br#"{"repo":"acme/test-tool","capability":"speech-to-text"}"#.to_vec(),
            ),
            (
                "POST",
                "/admin/nodes/w1/download",
                br#"{"repo":"acme/test-tool","capability":"speech-to-text","confirmed":true}"#
                    .to_vec(),
            ),
        ] {
            let (st, _) = http_client::http_json_ca(
                method,
                &format!("{coord_url}{path}"),
                &[],
                body,
                5.0,
                None,
            )
            .await
            .unwrap();
            assert_eq!(st, 401, "{method} {path} without admin token must 401");
        }

        // 2. #53 security guards: bad Host (403), cross-site Origin (403), non-JSON Content-Type (415).
        let (st, raw) = raw_http_status(
            coord_addr,
            "GET /admin/nodes/w1/models HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer coord-admin-secret\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(st, 403, "bad Host must 403: {raw}");

        let (st, raw) = raw_http_status(
            coord_addr,
            "POST /admin/nodes/w1/download/plan HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nAuthorization: Bearer coord-admin-secret\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        )
        .await;
        assert_eq!(st, 403, "cross-site Origin must 403: {raw}");

        let (st, raw) = raw_http_status(
            coord_addr,
            "POST /admin/nodes/w1/download/plan HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: text/plain\r\nAuthorization: Bearer coord-admin-secret\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        )
        .await;
        assert_eq!(st, 415, "non-JSON Content-Type must 415: {raw}");

        // 3. Unknown node returns 404.
        let (st, body) =
            http_client::get_json(&format!("{coord_url}/admin/nodes/missing/models"), &admin_hdrs, 5.0)
                .await
                .unwrap();
        assert_eq!(st, 404);
        assert_eq!(body["error"]["code"].as_str(), Some("node_not_found"));

        // 4. Coordinator rejects unconfirmed download before hitting worker (400).
        let (st, body) = http_client::post_json(
            &format!("{coord_url}/admin/nodes/w1/download"),
            &admin_hdrs,
            &json!({"repo": "acme/test-tool", "capability": "speech-to-text"}),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(st, 400);
        assert_eq!(body["error"]["code"].as_str(), Some("confirmation_required"));

        // 5. Coordinator forwards confirmed download to opt-out worker -> 403 + events.
        let (st, body) = http_client::post_json(
            &format!("{coord_url}/admin/nodes/w1/download"),
            &admin_hdrs,
            &json!({"repo": "acme/test-tool", "capability": "speech-to-text", "confirmed": true}),
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(st, 403);
        assert_eq!(body["error"]["code"].as_str(), Some("downloads_disabled"));
        let ev1 = coord_rx.recv().await.unwrap();
        let ev2 = coord_rx.recv().await.unwrap();
        assert_eq!(ev1.event_type, DOWNLOAD_STARTED);
        assert_eq!(ev2.event_type, DOWNLOAD_FAILED);

        // 6. Remote need + CLI llm-find need --node w1 + llm-find get --node w1 (dry-run).
        let rep = remote_need_report(
            "w1",
            &["transcribe".to_string(), "audio".to_string()],
            &NeedOpts::default(),
            &coord_dir,
        )
        .await
        .unwrap();
        assert_eq!(rep.budget["node"].as_str(), Some("w1"));
        assert_eq!(rep.budget["allow_downloads"].as_bool(), Some(false));
        assert!(rep.resolved.contains(&"speech-to-text".to_string()));

        let rc_need = cmd_need(
            &[
                "transcribe".to_string(),
                "audio".to_string(),
                "--node".to_string(),
                "w1".to_string(),
                "--json".to_string(),
            ],
            &coord_dir,
        )
        .await
        .unwrap();
        assert_eq!(rc_need, 0);

        let rc_get = cmd_get(
            &[
                "acme/test-tool".to_string(),
                "--capability".to_string(),
                "speech-to-text".to_string(),
                "--node".to_string(),
                "w1".to_string(),
                "--json".to_string(),
            ],
            &coord_dir,
        )
        .await
        .unwrap();
        assert_eq!(rc_get, 0);

        // 7. MCP locaility_need & locaility_find_get with node AND backward-compatible without node.
        let need_remote = crate::mcp::handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "locaility_need",
                    "arguments": {"workload": "transcribe audio", "node": "w1"}
                }
            }),
            &coord_dir,
            None,
        )
        .await
        .unwrap();
        assert_eq!(need_remote["result"]["isError"].as_bool(), Some(false));
        let need_remote_txt = need_remote["result"]["content"][0]["text"].as_str().unwrap();
        let need_remote_val: Value = serde_json::from_str(need_remote_txt).unwrap();
        assert_eq!(need_remote_val["budget"]["node"].as_str(), Some("w1"));

        let need_local = crate::mcp::handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "locaility_need",
                    "arguments": {"workload": "transcribe audio"}
                }
            }),
            &coord_dir,
            None,
        )
        .await
        .unwrap();
        assert_eq!(need_local["result"]["isError"].as_bool(), Some(false));
        let need_local_val: Value =
            serde_json::from_str(need_local["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(need_local_val["budget"].get("node").is_none());

        let get_remote = crate::mcp::handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "locaility_find_get",
                    "arguments": {
                        "repo": "acme/test-tool",
                        "capability": "speech-to-text",
                        "node": "w1"
                    }
                }
            }),
            &coord_dir,
            None,
        )
        .await
        .unwrap();
        assert_eq!(get_remote["result"]["isError"].as_bool(), Some(false));
        let get_remote_val: Value =
            serde_json::from_str(get_remote["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(get_remote_val["node"].as_str(), Some("w1"));
        assert_eq!(get_remote_val["dry_run"].as_bool(), Some(true));
        assert_eq!(get_remote_val["downloaded"].as_bool(), Some(false));

        let get_local = crate::mcp::handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "locaility_find_get",
                    "arguments": {
                        "repo": "acme/test-tool",
                        "capability": "speech-to-text"
                    }
                }
            }),
            &coord_dir,
            None,
        )
        .await
        .unwrap();
        assert_eq!(get_local["result"]["isError"].as_bool(), Some(false));
        let get_local_val: Value =
            serde_json::from_str(get_local["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert!(get_local_val.get("node").is_none());
        assert_eq!(get_local_val["dry_run"].as_bool(), Some(true));

        coord_handle.abort();
        worker_handle.abort();
        let _ = std::fs::remove_dir_all(&worker_dir);
        let _ = std::fs::remove_dir_all(&coord_dir);
        let _ = std::fs::remove_dir_all(&fx);
    });
}
