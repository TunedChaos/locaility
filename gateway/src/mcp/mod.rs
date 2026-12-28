// gateway/src/mcp/mod.rs
//! Lightweight stdio MCP server (`locaility-gateway mcp` or `locaility-mcp`):
//! newline-delimited JSON-RPC 2.0 over stdin/stdout returning completion results
//! (and optional `notifications/progress` updates) so MCP agents can wait
//! reactively without polling or timers.
//!
//! Tool implementations live in `tools` (the nine core runtime tools) and
//! `finder_tools` (workload discovery and the native get pipeline).

mod finder_tools;
mod tools;
mod tools_plan;
mod tools_profile;

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::admin::VERSION;
use tools::tool_err;

const MCP_USAGE: &str = "locaility-gateway mcp: newline-delimited stdio MCP server.

  locaility-gateway mcp [--state-dir DIR]

Exposes locaility_status, locaility_list, locaility_pick, locaility_plan,
locaility_profile, locaility_run, locaility_ask, locaility_unload,
locaility_skip, locaility_usage, locaility_log_errors, locaility_need, and
locaility_find_get over stdio JSON-RPC 2.0.";

/// All tool definitions in advertising order: the core runtime tools, planning
/// tools, and finder tools.
fn all_definitions() -> Value {
    let mut defs = tools::definitions();
    if let Some(arr) = defs.as_array_mut() {
        if let Some(extra) = tools_plan::definitions().as_array() {
            arr.extend(extra.iter().cloned());
        }
        if let Some(extra) = tools_profile::definitions().as_array() {
            arr.extend(extra.iter().cloned());
        }
        if let Some(extra) = finder_tools::definitions().as_array() {
            arr.extend(extra.iter().cloned());
        }
    }
    defs
}

async fn call_tool(
    name: &str,
    args: &Value,
    state_dir: &Path,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
) -> Value {
    if let Some(res) = tools::call(name, args, state_dir, progress_tx).await {
        return res;
    }
    if let Some(res) = tools_plan::call(name, args, state_dir).await {
        return res;
    }
    if let Some(res) = tools_profile::call(name, args, state_dir).await {
        return res;
    }
    if let Some(res) = finder_tools::call(name, args, state_dir).await {
        return res;
    }
    tool_err(format!("unknown tool: {name}"))
}

pub async fn handle_request(
    req: &Value,
    state_dir: &Path,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("notifications/") || id.is_none() {
        return None;
    }
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    let body = match method {
        "initialize" => {
            let proto = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": proto,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "locaility", "version": VERSION}
                }
            })
        }
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"tools": all_definitions()}
        }),
        "tools/call" => {
            let tool = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let res = call_tool(tool, &args, state_dir, progress_tx).await;
            json!({"jsonrpc": "2.0", "id": id, "result": res})
        }
        other => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": format!("Method not found: {other}")}
        }),
    };
    Some(body)
}
pub async fn run(argv: Vec<String>, default_state_dir: PathBuf) -> i32 {
    let mut state_dir = default_state_dir;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "-h" | "--help" | "help" => {
                println!("{MCP_USAGE}");
                return 0;
            }
            "--state-dir" if i + 1 < argv.len() => {
                state_dir = PathBuf::from(&argv[i + 1]);
                i += 1;
            }
            other => {
                eprintln!("locaility-gateway mcp: unknown argument {other}");
                return 2;
            }
        }
        i += 1;
    }

    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            if !line.trim().is_empty() && line_tx.send(line).is_err() {
                break;
            }
        }
    });

    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    while let Some(raw) = line_rx.recv().await {
        let Ok(req) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let progress_token = req.pointer("/params/_meta/progressToken").cloned();
        let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel::<u64>();
        let tx_opt = progress_token.as_ref().map(|_| ptx);

        let fut = handle_request(&req, &state_dir, tx_opt);
        tokio::pin!(fut);
        let resp = loop {
            tokio::select! {
                r = &mut fut => break r,
                Some(elapsed) = prx.recv(), if progress_token.is_some() => {
                    let note = json!({
                        "jsonrpc": "2.0",
                        "method": "notifications/progress",
                        "params": {
                            "progressToken": progress_token,
                            "progress": elapsed,
                            "message": format!("running ({elapsed}s elapsed)")
                        }
                    });
                    let _ = writeln!(out, "{note}");
                    let _ = out.flush();
                }
            }
        };
        if let Some(msg) = resp {
            let _ = writeln!(out, "{msg}");
            let _ = out.flush();
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(names.contains(&"locaility_run"));
        assert!(names.contains(&"locaility_ask"));
        assert!(names.contains(&"locaility_pick"));
        assert!(names.contains(&"locaility_log_errors"));
        assert!(names.contains(&"locaility_need"));
        assert!(names.contains(&"locaility_find_get"));
        assert!(names.contains(&"locaility_plan"));
        assert!(names.contains(&"locaility_profile"));
    }

    #[test]
    fn handles_run_skip_usage_and_unknown_method() {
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
            serde_json::from_str(run_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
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

    /// locaility_list reports each model's inferred tier and locaility_pick
    /// resolves a task to the right tier. The config points the gateway at an
    /// unused port, so both tools take the gateway-down path and never touch the
    /// network. The model sources are synthetic test repos that carry the 7B/35B
    /// tier hint but are never in the local HF cache, so require_downloaded
    /// falls back to the full fitting pool and the pick is deterministic on any
    /// machine (a real, already-downloaded repo would otherwise win the pool).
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
            serde_json::from_str(list_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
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
            serde_json::from_str(pick_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(pick["model"], "small-7b");
        assert_eq!(pick["tier"], "small");
        assert_eq!(pick["node"], "local");
        assert_eq!(pick["slot"], "slot1");
        assert_eq!(pick["in_flight"], 0);
        assert_eq!(pick["max_concurrency"], 1);
        assert_eq!(pick["busy"], false);
        assert_eq!(pick["parallel_ready"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Write the Hugging Face fixtures both finder tools consume into `fx`, so
    /// the tests never touch the network. The caller owns the dir (unique via
    /// kit::test_env::unique_temp_dir) and points LOCAILITY_HF_FIXTURES at it
    /// under lock_env() + EnvGuard, so parallel tests never share files.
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

        // locaility_need: "transcribe ..." resolves to speech-to-text; the fixture
        // search feeds exactly one candidate.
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
        let need: Value =
            serde_json::from_str(need_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(need["resolved"], json!(["speech-to-text"]));
        let cands = need["candidates"]["speech-to-text"].as_array().unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0]["id"], "acme/whisper-tool");
        let _ = std::fs::remove_dir_all(&need_dir);

        // locaility_find_get: dry run against the fixture repo. The finder config
        // removes the disk margin so the guard cannot fail on a full CI disk.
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
        let got: Value =
            serde_json::from_str(get_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(got["code"], 0);
        assert_eq!(got["dry_run"], true);
        assert_eq!(got["kind"], "tool");
        assert_eq!(got["capability"], "speech-to-text");
        assert_eq!(got["files"], json!(["model.safetensors"]));
        assert!(got["commands"].as_array().unwrap().len() >= 2);
        let _ = std::fs::remove_dir_all(&get_dir);
        let _ = std::fs::remove_dir_all(&fx);
    }

    /// Issue #20: locaility_log_errors returns the error slice of a saved run
    /// log instead of the raw log, errors on a missing file, and answers a
    /// clean log with the last 20 lines.
    #[test]
    fn log_errors_slices_saved_log_missing_file_and_clean_tail() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-mcp-test-log-errors");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // A log with a Rust error block and a Python traceback slices cleanly.
        std::fs::write(
            dir.join("run.log"),
            "noise line\nerror[E0308]: mismatched types\n --> src/main.rs:3:5\nTraceback (most recent call last):\n  File \"app.py\", line 2, in <module>\nValueError: boom\n",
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
        let sliced: Value =
            serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(sliced["error_lines"], 5);
        assert!(sliced["errors"]
            .as_str()
            .unwrap()
            .contains("error[E0308]: mismatched types"));
        assert!(sliced["errors"]
            .as_str()
            .unwrap()
            .contains("ValueError: boom"));
        assert!(!sliced["errors"].as_str().unwrap().contains("noise line"));

        // A missing log file is an error result, not a panic.
        let missing = rt
            .block_on(handle_request(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 12,
                    "method": "tools/call",
                    "params": {
                        "name": "locaility_log_errors",
                        "arguments": {"path": dir.join("nope.log").display().to_string()}
                    }
                }),
                &dir,
                None,
            ))
            .unwrap();
        assert_eq!(missing["result"]["isError"], true);

        // A clean log reports no error lines plus the last 20 lines.
        std::fs::write(
            dir.join("clean.log"),
            "   Compiling foo\n    Finished dev\n",
        )
        .unwrap();
        let clean = rt
            .block_on(handle_request(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 13,
                    "method": "tools/call",
                    "params": {
                        "name": "locaility_log_errors",
                        "arguments": {"path": dir.join("clean.log").display().to_string()}
                    }
                }),
                &dir,
                None,
            ))
            .unwrap();
        assert_eq!(clean["result"]["isError"], false);
        let clean_data: Value =
            serde_json::from_str(clean["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(clean_data["error_lines"], 0);
        assert_eq!(clean_data["note"], "no error lines found");
        assert_eq!(
            clean_data["tail"],
            json!(["   Compiling foo", "    Finished dev"])
        );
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
                    "params": {
                        "name": "locaility_profile",
                        "arguments": {"action": "list"}
                    }
                }),
                &dir,
                None,
            ))
            .unwrap();
        assert_eq!(list_resp["result"]["isError"], false);
        let list_data: Value =
            serde_json::from_str(list_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(list_data["posture"], json!("balanced"));
        assert!(!list_data["local"].as_array().unwrap().is_empty());
        assert!(!list_data["cloud"].as_array().unwrap().is_empty());

        let show_resp = rt
            .block_on(handle_request(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 22,
                    "method": "tools/call",
                    "params": {
                        "name": "locaility_profile",
                        "arguments": {
                            "action": "show",
                            "model": "deepseek/deepseek-v4.1-flash-1214",
                            "posture": "quality"
                        }
                    }
                }),
                &dir,
                None,
            ))
            .unwrap();
        assert_eq!(show_resp["result"]["isError"], false);
        let show_data: Value =
            serde_json::from_str(show_resp["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(show_data["params"]["max_tokens"], json!(16384));
        assert_eq!(show_data["pricing"]["output_usd_per_1m"], json!(0.10));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
