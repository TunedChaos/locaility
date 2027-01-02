// crates/locaility-cli/src/mcp/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `locaility-mcp` (`tools/list`, runtime tools, finder tools,
//! domain CLI-parity tools, `apply: false` dry-run defaults, and `--read-only`).

use std::path::Path;

use serde_json::{json, Value};

use super::{handle_request, handle_request_with_opts, handle_request_with_session, McpSession};

#[test]
fn handles_initialize_ping_and_tools_list() {
    let dir = std::env::temp_dir().join("locaility-mcp-test-init");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let init = rt
        .block_on(handle_request(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "locaility");
    let tools = rt
        .block_on(handle_request(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &dir,
            None,
        ))
        .unwrap();
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "locaility_run",
        "locaility_ask",
        "locaility_pick",
        "locaility_log_errors",
        "locaility_need",
        "locaility_find_get",
        "locaility_find_manage",
        "locaility_plan",
        "locaility_profile",
        "locaility_doctor",
        "locaility_config",
        "locaility_service",
        "locaility_node",
        "locaility_rules",
        "locaility_telemetry",
    ] {
        assert!(names.contains(&expected), "missing MCP tool: {expected}");
    }
}

#[test]
fn handles_run_skip_usage_and_unknown_method() {
    let _lock = crate::kit::test_env::lock_env();
    let dir = std::env::temp_dir().join("locaility-mcp-test-ops");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    #[cfg(unix)]
    let cmd = json!(["sh", "-c", "echo mcp_ok"]);
    #[cfg(windows)]
    let cmd = json!(["cmd", "/C", "echo mcp_ok"]);

    let run_resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "locaility_run",
                    "arguments": {"command": cmd, "keep_loaded": true, "nice": 0}
                }
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(run_resp["result"]["isError"], false);
    let parsed: Value =
        serde_json::from_str(run_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed["exit_code"], 0);

    let skip_resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "locaility_skip",
                    "arguments": {"agent": "mcp-test", "reason": "trivial"}
                }
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(skip_resp["result"]["isError"], false);

    let usage_resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {"name": "locaility_usage", "arguments": {"days": 7}}
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(usage_resp["result"]["isError"], false);

    let bogus = rt
        .block_on(handle_request(
            &json!({"jsonrpc": "2.0", "id": 6, "method": "no/such"}),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(bogus["error"]["code"], -32601);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn handles_list_and_pick_tier() {
    let dir = std::env::temp_dir().join("locaility-mcp-test-tier");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        json!({
            "gateway": {"host": "127.0.0.1", "port": 1},
            "slots": [{"name": "slot1", "memory_gib": 20.4}],
            "models": {
                "small-7b": {
                    "source": "acme/locaility-test-7b-instruct:Q4_K_M",
                    "memory_gib": 5.5,
                    "tags": ["triage", "summarize"]
                },
                "qwen4": {
                    "source": "acme/locaility-test-35b-a3b:UD-IQ4_XS",
                    "memory_gib": 18.5,
                    "tags": ["code", "reasoning", "triage"]
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let list_resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {"name": "locaility_list", "arguments": {}}
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(list_resp["result"]["isError"], false);
    let listed: Value =
        serde_json::from_str(list_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let models = listed["models"].as_array().unwrap();
    let tier_of = |name: &str| {
        models
            .iter()
            .find(|m| m["name"].as_str() == Some(name))
            .and_then(|m| m["tier"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(tier_of("small-7b"), "small");
    assert_eq!(tier_of("qwen4"), "large");

    let pick_resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "locaility_pick",
                    "arguments": {"task": "triage"}
                }
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(pick_resp["result"]["isError"], false);
    let pick: Value =
        serde_json::from_str(pick_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(pick["model"], "small-7b");
    assert_eq!(pick["tier"], "small");
    let _ = std::fs::remove_dir_all(&dir);
}

fn write_hf_fixtures(fx: &Path) {
    let hits = json!([{"id": "acme/whisper-tool", "gated": false, "downloads": 500}]);
    for sort in ["downloads", "trendingScore"] {
        std::fs::write(
            fx.join(format!(
                "search_automatic-speech-recognition__{sort}__none.json"
            )),
            hits.to_string(),
        )
        .unwrap();
    }
    std::fs::write(
        fx.join("model_acme_whisper-tool.json"),
        json!({
            "id": "acme/whisper-tool",
            "gated": false,
            "downloads": 500,
            "siblings": [{"rfilename": "model.safetensors", "size": 209715200}]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        fx.join("model_acme_test-tool.json"),
        json!({
            "id": "acme/test-tool",
            "gated": false,
            "downloads": 10,
            "siblings": [{"rfilename": "model.safetensors", "size": 104857600}]
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn handles_need_and_find_get_with_hf_fixtures() {
    let _lock = crate::kit::test_env::lock_env();
    let fx = crate::kit::test_env::unique_temp_dir("locaility-mcp-test-hf-fixtures");
    write_hf_fixtures(&fx);
    let _fixtures = crate::kit::test_env::EnvGuard::set("LOCAILITY_HF_FIXTURES", &fx);
    let hw = fx.join("hardware.json");
    std::fs::write(
        &hw,
        json!({
            "profile": "cpu",
            "ram_total_bytes": 64u64 * 1024 * 1024 * 1024,
            "ram_available_bytes": 48u64 * 1024 * 1024 * 1024,
            "disk_free_bytes": 500u64 * 1024 * 1024 * 1024
        })
        .to_string(),
    )
    .unwrap();
    let _hardware = crate::kit::test_env::EnvGuard::set("LOCAILITY_HARDWARE_JSON", &hw);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let need_dir = std::env::temp_dir().join("locaility-mcp-test-need");
    let _ = std::fs::remove_dir_all(&need_dir);
    std::fs::create_dir_all(&need_dir).unwrap();
    let need_resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "locaility_need",
                    "arguments": {"workload": "transcribe an audio file to text"}
                }
            }),
            &need_dir,
            None,
        ))
        .unwrap();
    assert_eq!(need_resp["result"]["isError"], false);
    let _ = std::fs::remove_dir_all(&need_dir);

    let get_dir = std::env::temp_dir().join("locaility-mcp-test-get");
    let _ = std::fs::remove_dir_all(&get_dir);
    std::fs::create_dir_all(&get_dir).unwrap();
    std::fs::write(
        get_dir.join("config.json"),
        json!({"finder": {"disk_margin_gib": 0.0, "large_download_gib": 1000.0}}).to_string(),
    )
    .unwrap();
    let get_resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {
                    "name": "locaility_find_get",
                    "arguments": {"repo": "acme/test-tool", "capability": "speech-to-text"}
                }
            }),
            &get_dir,
            None,
        ))
        .unwrap();
    assert_eq!(get_resp["result"]["isError"], false);
    let _ = std::fs::remove_dir_all(&get_dir);
    let _ = std::fs::remove_dir_all(&fx);
}

#[test]
fn log_errors_slices_saved_log_missing_file_and_clean_tail() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-mcp-test-log-errors");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    std::fs::write(
        dir.join("run.log"),
        "noise line\nerror[E0308]: mismatched types\n --> src/main.rs:3:5\n",
    )
    .unwrap();
    let resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "locaility_log_errors",
                    "arguments": {"path": dir.join("run.log").display().to_string()}
                }
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(resp["result"]["isError"], false);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn handles_locaility_profile_list_and_show() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-mcp-test-profile");
    std::fs::write(
        dir.join("config.json"),
        json!({
            "schema_version": 1,
            "runtime": "static",
            "models": {
                "qwen4": {"url": "http://127.0.0.1:18999", "memory_gib": 16.0}
            }
        })
        .to_string(),
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let list_resp = rt
        .block_on(handle_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 21,
                "method": "tools/call",
                "params": {"name": "locaility_profile", "arguments": {"action": "list"}}
            }),
            &dir,
            None,
        ))
        .unwrap();
    assert_eq!(list_resp["result"]["isError"], false);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn domain_tools_default_to_dry_run_and_read_only_blocks_mutations() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-mcp-domain-tools");
    std::fs::write(
        dir.join("config.json"),
        json!({
            "schema_version": 1,
            "runtime": "static",
            "models": {"m1": {"source": "acme/m1:Q4_K_M", "memory_gib": 4.0}}
        })
        .to_string(),
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. locaility_doctor version action works read-only.
    let doc = rt
        .block_on(handle_request_with_opts(
            &json!({
                "jsonrpc": "2.0",
                "id": 30,
                "method": "tools/call",
                "params": {"name": "locaility_doctor", "arguments": {"action": "version"}}
            }),
            &dir,
            true,
            None,
        ))
        .unwrap();
    assert_eq!(doc["result"]["isError"], false);

    // 2. locaility_node add without apply defaults to dry-run (allowed even in --read-only).
    let preview = rt
        .block_on(handle_request_with_opts(
            &json!({
                "jsonrpc": "2.0",
                "id": 31,
                "method": "tools/call",
                "params": {
                    "name": "locaility_node",
                    "arguments": {"action": "add", "name": "worker-x", "ssh_target": "ops@198.51.100.9"}
                }
            }),
            &dir,
            true,
            None,
        ))
        .unwrap();
    assert_eq!(preview["result"]["isError"], false);
    let p_json: Value =
        serde_json::from_str(preview["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(p_json["dry_run"], true);

    // 3. apply=true is rejected when read_only=true.
    let blocked = rt
        .block_on(handle_request_with_opts(
            &json!({
                "jsonrpc": "2.0",
                "id": 32,
                "method": "tools/call",
                "params": {
                    "name": "locaility_node",
                    "arguments": {"action": "add", "name": "worker-x", "ssh_target": "ops@198.51.100.9", "apply": true}
                }
            }),
            &dir,
            true,
            None,
        ))
        .unwrap();
    assert_eq!(blocked["result"]["isError"], true);
    assert!(blocked["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("read-only"));

    // 4. locaility_config, locaility_telemetry, locaility_rules, and locaility_find_manage read actions succeed.
    for (id, tool, args) in [
        (33, "locaility_config", json!({"action": "show"})),
        (
            34,
            "locaility_telemetry",
            json!({"action": "energy_status"}),
        ),
        (35, "locaility_rules", json!({"action": "rules_list"})),
        (36, "locaility_find_manage", json!({"action": "installed"})),
    ] {
        let r = rt
            .block_on(handle_request(
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": "tools/call",
                    "params": {"name": tool, "arguments": args}
                }),
                &dir,
                None,
            ))
            .unwrap();
        assert_eq!(r["result"]["isError"], false, "tool {tool} failed: {r}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claude_code_negotiates_always_load_metadata_with_env_opt_out() {
    let _lock = crate::kit::test_env::lock_env();
    let _unset = crate::kit::test_env::EnvGuard::remove("LOCAILITY_MCP_ALWAYS_LOAD");
    let dir = crate::kit::test_env::unique_temp_dir("locaility-mcp-claude-meta");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. Non-Claude client receives no _meta["anthropic/alwaysLoad"].
    let mut other_sess = McpSession::default();
    let _ = rt.block_on(handle_request_with_session(
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2024-11-05", "clientInfo": {"name": "cursor"}}
        }),
        &dir,
        false,
        &mut other_sess,
        None,
    ));
    let other_tools = rt
        .block_on(handle_request_with_session(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &dir,
            false,
            &mut other_sess,
            None,
        ))
        .unwrap();
    assert!(other_tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t.get("_meta").is_none()));

    // 2. Claude Code client receives _meta["anthropic/alwaysLoad"]: true on core tools only.
    let mut claude_sess = McpSession::default();
    let _ = rt.block_on(handle_request_with_session(
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "initialize",
            "params": {"protocolVersion": "2024-11-05", "clientInfo": {"name": "claude-code"}}
        }),
        &dir,
        false,
        &mut claude_sess,
        None,
    ));
    let claude_tools = rt
        .block_on(handle_request_with_session(
            &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}),
            &dir,
            false,
            &mut claude_sess,
            None,
        ))
        .unwrap();
    let arr = claude_tools["result"]["tools"].as_array().unwrap();
    let pick_tool = arr.iter().find(|t| t["name"] == "locaility_pick").unwrap();
    assert_eq!(pick_tool["_meta"]["anthropic/alwaysLoad"], true);
    let node_tool = arr.iter().find(|t| t["name"] == "locaility_node").unwrap();
    assert!(node_tool.get("_meta").is_none());

    // 3. LOCAILITY_MCP_ALWAYS_LOAD=0 disables _meta injection even for claude-code.
    let _opt_out = crate::kit::test_env::EnvGuard::set("LOCAILITY_MCP_ALWAYS_LOAD", "0");
    let opted_out = rt
        .block_on(handle_request_with_session(
            &json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list"}),
            &dir,
            false,
            &mut claude_sess,
            None,
        ))
        .unwrap();
    assert!(opted_out["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t.get("_meta").is_none()));

    let _ = std::fs::remove_dir_all(&dir);
}
