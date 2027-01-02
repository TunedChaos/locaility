// crates/locaility-cli/src/mcp/cross_stack_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-stack unit tests covering CLI event/wait flag parsers, `locaility harness bridge`
//! CLI/completions/TUI helpers, and `locaility_config` / `locaility_need` / `locaility_find_get`
//! remote-node MCP tool forwarding.

use std::fs;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::net::TcpListener;

use crate::cli_ask::parse_ask_args;
use crate::cli_completions::render_completions;
use crate::cli_wait::parse_args as parse_wait_args;
use crate::harness::cmd_harness;
use crate::kit::test_env::unique_temp_dir;
use crate::mcp::{self, tools_config, tools_harness};
use crate::tui::facets_tui;

fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn wait_parse_args_collects_every_flag() {
    let args = parse_wait_args(
        &argv(&[
            "--for",
            "slot.open",
            "--for",
            "task.completed",
            "--model",
            "m",
            "--slot",
            "s1",
            "--node",
            "gpu-a",
            "--task",
            "t9",
            "--timeout",
            "2.5",
            "--since",
            "4",
            "--on-event",
            "echo hi",
            "--no-immediate",
            "--stream",
            "--json",
        ]),
        Some("pre-set".to_string()),
    )
    .expect("parse");
    assert_eq!(args.types, vec!["slot.open", "task.completed"]);
    assert_eq!(args.model.as_deref(), Some("m"));
    assert_eq!(args.slot.as_deref(), Some("s1"));
    assert_eq!(args.node.as_deref(), Some("gpu-a"));
    assert_eq!(args.task.as_deref(), Some("t9"));
    assert_eq!(args.timeout, Some(2.5));
    assert_eq!(args.since, Some(4));
    assert_eq!(args.on_event.as_deref(), Some("echo hi"));
    assert!(!args.immediate);
    assert!(args.stream);
    assert!(args.json);
    let args = parse_wait_args(&argv(&["--for", "done"]), None).expect("parse");
    assert!(args.immediate);
    assert!(args.timeout.is_none());
    assert!(args.since.is_none());
    assert!(args.slot.is_none());
    assert!(parse_wait_args(&argv(&["--since", "x"]), None).is_err());
    assert!(parse_wait_args(&argv(&["--bogus"]), None).is_err());
    assert!(parse_wait_args(&argv(&["--timeout"]), None).is_err());
}

#[test]
fn ask_parse_args_reads_event_flags() {
    let opts = parse_ask_args(&argv(&[
        "qwen4",
        "summarize this",
        "--notify-url",
        "https://coord.example.test/events/intake",
        "--on-done",
        "llm-use down",
        "--then",
        "reviewer",
        "tighten it",
        "--tag",
        "events",
        "--task",
        "t9",
        "--json",
    ]))
    .expect("parse");
    assert_eq!(opts.target, "qwen4");
    assert_eq!(opts.prompt.as_deref(), Some("summarize this"));
    assert_eq!(
        opts.notify_url.as_deref(),
        Some("https://coord.example.test/events/intake")
    );
    assert_eq!(opts.on_done.as_deref(), Some("llm-use down"));
    assert_eq!(
        opts.then_steps,
        vec![("reviewer".to_string(), "tighten it".to_string())]
    );
    assert_eq!(opts.tag.as_deref(), Some("events"));
    assert_eq!(opts.task.as_deref(), Some("t9"));
    assert!(opts.json_mode);
    let opts = parse_ask_args(&argv(&["qwen4", "hi"])).expect("parse");
    assert!(opts.notify_url.is_none());
    assert!(opts.on_done.is_none());
    assert!(opts.then_steps.is_empty());
    assert!(parse_ask_args(&argv(&["qwen4", "--notify-url"])).is_err());
    assert!(parse_ask_args(&argv(&["qwen4", "--bogus"])).is_err());
}

#[tokio::test]
async fn cli_harness_bridge_completions_mcp_and_tui_macro_domains_work_cleanly() {
    let dir = unique_temp_dir("locaility-cli-bridge-test");
    let dropins = dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    let mock_cfg = dir.join("mock-cecli-mcp.json");
    fs::write(
        dropins.join("mock-cecli.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "mock-cecli",
                "footprint": "test",
                "fit": "test",
                "binaries": ["sh"],
                "config_path": dir.join("cecli.yml").to_str().unwrap(),
                "mcp_config_path": mock_cfg.to_str().unwrap(),
                "wire_strategy": "yaml_aider",
                "mcp_format": "json_mcp_servers",
                "run_template": "sh {model} {prompt}",
                "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": false, "mcp": true, "custom_agents": false, "weak_tool_call_fallback": true}
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(!tools_harness::is_mutating_call(
        &json!({"action": "bridge_list"})
    ));
    assert!(!tools_harness::is_mutating_call(
        &json!({"action": "bridge_detect"})
    ));
    assert!(tools_harness::is_mutating_call(
        &json!({"action": "bridge_wire"})
    ));
    assert!(tools_harness::is_mutating_call(
        &json!({"action": "bridge_remove"})
    ));
    assert!(tools_harness::is_mutating_call(
        &json!({"action": "bridge_dismiss"})
    ));
    let mcp_det = tools_harness::call(
        "locaility_harness",
        &json!({"action": "bridge_detect"}),
        &dir,
    )
    .await
    .expect("locaility_harness bridge_detect response");
    assert_ne!(mcp_det["isError"], json!(true));

    assert_eq!(
        cmd_harness(&["bridge".into(), "list".into(), "--json".into()], &dir),
        0
    );
    assert_eq!(
        cmd_harness(&["bridge".into(), "detect".into(), "--json".into()], &dir),
        0
    );
    assert_eq!(
        cmd_harness(
            &[
                "bridge".into(),
                "wire".into(),
                "maya-mcp".into(),
                "--harness".into(),
                "mock-cecli".into()
            ],
            &dir
        ),
        2
    );
    assert_eq!(
        cmd_harness(
            &[
                "bridge".into(),
                "wire".into(),
                "maya-mcp".into(),
                "--harness".into(),
                "mock-cecli".into(),
                "--allow-commercial-addon".into()
            ],
            &dir
        ),
        0
    );
    let parsed: Value = serde_json::from_str(&fs::read_to_string(&mock_cfg).unwrap()).unwrap();
    assert!(parsed["mcpServers"]["maya"].is_object());

    assert_eq!(
        cmd_harness(
            &[
                "bridge".into(),
                "remove".into(),
                "maya-mcp".into(),
                "--harness".into(),
                "mock-cecli".into()
            ],
            &dir
        ),
        0
    );
    assert_eq!(
        cmd_harness(
            &["bridge".into(), "dismiss".into(), "blender-mcp".into()],
            &dir
        ),
        0
    );

    for shell in ["bash", "zsh", "fish", "powershell"] {
        let script = render_completions(shell).unwrap();
        assert!(
            script.contains("bridge"),
            "{shell} completion missing `harness bridge` subcommand"
        );
    }

    assert_eq!(
        facets_tui::facet_macro_domain_pill("spatial-3d/dcc/maya"),
        "3d-dcc"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("engineering/cad/parametric"),
        "engineering"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("code/game/unreal"),
        "game"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("code/security/reverse-engineering"),
        "security-re"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("office/document/ooxml"),
        "office"
    );
    assert_eq!(
        facets_tui::facet_macro_domain_pill("research/science/physics-quantum"),
        "science-data"
    );

    let defs_str = tools_harness::definitions().to_string();
    assert!(defs_str.contains("\"bridge_install\""));
    assert!(tools_harness::is_mutating_call(
        &json!({"action": "bridge_install"})
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mcp_remote_node_config_need_and_find_get_tools_forward_cleanly() {
    use axum::routing::post;

    let dir = unique_temp_dir("locaility-mcp-remote-fwd");
    let state_json = Arc::new(Mutex::new(json!({
        "node": "w1",
        "config": {
            "energy": {
                "cost_per_kwh": 0.14,
                "ups": { "nominal_watts": 810.0 }
            }
        }
    })));
    let st_get = Arc::clone(&state_json);
    let st_post = Arc::clone(&state_json);

    let app = Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route(
            "/control/state",
            get(move || {
                let s = Arc::clone(&st_get);
                async move { Json(s.lock().unwrap().clone()) }
            }),
        )
        .route(
            "/control/config",
            post(move |Json(body): Json<Value>| {
                let s = Arc::clone(&st_post);
                async move {
                    let mut g = s.lock().unwrap();
                    if let Some(rate) = body
                        .get("patch")
                        .and_then(|p| p.get("energy.cost_per_kwh"))
                        .cloned()
                    {
                        g["config"]["energy"]["cost_per_kwh"] = rate;
                    }
                    Json(json!({"ok": true, "dry_run": false, "state": g.clone()}))
                }
            }),
        )
        .route(
            "/admin/nodes/w1/models",
            get(|State(()): State<()>| async {
                Json(json!({
                    "node": "w1",
                    "allow_downloads": false,
                    "hardware": {
                        "os": "linux",
                        "arch": "x86_64",
                        "cpu": "Mock Worker CPU",
                        "cpu_count": 16,
                        "ram_total_bytes": 68_719_476_736_u64,
                        "ram_avail_bytes": 51_539_607_552_u64,
                        "disk_free_bytes": 214_748_364_800_u64,
                        "gpus": [{"index": 0, "vendor": "amd", "name": "RX 7900 XTX", "vram_total_mib": 24576}]
                    },
                    "models": [
                        {"name": "whisper", "installed": true, "capabilities": ["speech-to-text"]}
                    ]
                }))
            }),
        )
        .route(
            "/admin/nodes/w1/download/plan",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "node": "w1",
                    "dry_run": true,
                    "repo": body["repo"],
                    "capability": body["capability"],
                    "kind": "tool",
                    "name": "test-tool"
                }))
            }),
        )
        .with_state(());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "runtime": "static",
            "gateway": {
                "host": "127.0.0.1",
                "port": port,
                "admin_token_env": "LOCAILITY_TEST_MCP_FWD_UNSET"
            },
            "nodes": {
                "w1": {
                    "url": format!("http://127.0.0.1:{port}"),
                    "token_env": "LOCAILITY_TEST_MCP_W1_TOKEN"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let show_res = tools_config::call(
        "locaility_config",
        &json!({ "action": "node_show", "node": "w1" }),
        &dir,
    )
    .await
    .unwrap();
    assert_ne!(show_res.get("isError").and_then(Value::as_bool), Some(true));
    let show_parsed: Value =
        serde_json::from_str(show_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(show_parsed["node"], json!("w1"));

    let set_res = tools_config::call(
        "locaility_config",
        &json!({
            "action": "node_set",
            "node": "w1",
            "key": "energy.cost_per_kwh",
            "value": "0.31",
            "apply": true
        }),
        &dir,
    )
    .await
    .unwrap();
    assert_ne!(set_res.get("isError").and_then(Value::as_bool), Some(true));
    assert_eq!(
        state_json.lock().unwrap()["config"]["energy"]["cost_per_kwh"],
        json!(0.31)
    );

    let need_remote = mcp::handle_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "locaility_need",
                "arguments": {"workload": "transcribe audio", "node": "w1"}
            }
        }),
        &dir,
        None,
    )
    .await
    .unwrap();
    assert_eq!(need_remote["result"]["isError"].as_bool(), Some(false));
    let need_val: Value = serde_json::from_str(
        need_remote["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(need_val["budget"]["node"], json!("w1"));

    let get_remote = mcp::handle_request(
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
        &dir,
        None,
    )
    .await
    .unwrap();
    assert_eq!(get_remote["result"]["isError"].as_bool(), Some(false));
    let get_val: Value =
        serde_json::from_str(get_remote["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(get_val["node"], json!("w1"));
    assert_eq!(get_val["dry_run"], json!(true));

    srv.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn completions_and_tui_slots_tab_render_sharded_and_experimental_badges() {
    use crate::cli_top::Snapshot;
    use crate::tui::render::render_frame;
    use crate::tui::{TuiData, TuiState};

    for sh in ["bash", "zsh", "powershell"] {
        let script = render_completions(sh).unwrap();
        assert!(
            script.contains("--allow-experimental-distributed"),
            "{sh} completion missing --allow-experimental-distributed"
        );
    }

    let state = TuiState::default();
    let data = TuiData {
        top: Snapshot {
            health: Some(json!({ "status": "ok", "version": "0.42.0", "queued": 0 })),
            slots: Some(json!({
                "slots": [
                    {
                        "name": "cluster-sharded",
                        "uuid": "12345678-1234-4000-8000-1234567890ab",
                        "model": "giant-64l",
                        "state": "ready",
                        "execution_mode": "sharded",
                        "sharded": true,
                        "in_flight": 1,
                        "idle_for_s": 0,
                        "shard_plan": {
                            "runtime": "llamacpp",
                            "experimental": false,
                            "total_layers": 64,
                            "slices": [
                                { "node": "local", "layer_start": 0, "layer_end": 47, "share_pct": 75.0 },
                                { "node": "worker-a", "layer_start": 48, "layer_end": 63, "share_pct": 25.0 }
                            ]
                        }
                    },
                    {
                        "name": "sglang-exp",
                        "uuid": "87654321-1234-4000-8000-1234567890ab",
                        "model": "deepseek-exp",
                        "state": "ready",
                        "execution_mode": "sharded",
                        "sharded": true,
                        "in_flight": 0,
                        "idle_for_s": 12,
                        "shard_plan": {
                            "runtime": "sglang",
                            "experimental": true,
                            "slices": [
                                { "node": "local", "share_pct": 50.0 },
                                { "node": "worker-a", "share_pct": 50.0 }
                            ]
                        }
                    }
                ]
            })),
            queue: Some(json!({ "models": {} })),
            usage: None,
        },
        default_model: "auto".into(),
        top_model_challenger: None,
        configured_models: Vec::new(),
        model_facets: Default::default(),
        facet_leaders: Vec::new(),
        default_harness: "auto".into(),
        auto_pool: Vec::new(),
        recommended_harness: None,
        harnesses: Vec::new(),
        secret_names: Vec::new(),
    };

    let wide = render_frame(&state, &data, 100);
    assert!(wide.contains("[SHARDED]"));
    assert!(wide.contains("[SHARDED:EXP]"));
    assert!(wide.contains("local L0-47") && wide.contains("worker-a L48-63"));
    for line in wide.lines() {
        assert!(line.chars().count() <= 100);
    }
    let narrow = render_frame(&state, &data, 52);
    for line in narrow.lines() {
        assert!(line.chars().count() <= 52);
    }
}
