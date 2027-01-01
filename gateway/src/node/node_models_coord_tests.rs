// gateway/src/node/node_models_coord_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end coordinator admin proxy security, CLI (`llm-find --node`), and
//! MCP (`locaility_need` / `locaility_find_get`) remote worker model tests.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::{spawn_worker, write_hardware_json, write_hf_fixtures, write_worker_config};
use crate::config::{Config, NodeConfig};
use crate::controller::Controller;
use crate::events::{EventBus, DOWNLOAD_FAILED, DOWNLOAD_STARTED};
use crate::finder::commands::{cmd_need, NeedOpts};
use crate::finder::commands_write::cmd_get;
use crate::finder::remote::remote_need_report;
use crate::http_client;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::node::test_state_with_options;
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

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
                url: worker_url,
                uuid: None,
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

        let (st, body) = http_client::get_json(
            &format!("{coord_url}/admin/nodes/missing/models"),
            &admin_hdrs,
            5.0,
        )
        .await
        .unwrap();
        assert_eq!(st, 404);
        assert_eq!(body["error"]["code"].as_str(), Some("node_not_found"));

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
