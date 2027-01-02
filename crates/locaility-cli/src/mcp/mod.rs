// crates/locaility-cli/src/mcp/mod.rs
//! Lightweight stdio MCP server (`locaility-gateway mcp` or `locaility-mcp`):
//! newline-delimited JSON-RPC 2.0 over stdin/stdout returning completion results
//! (and optional `notifications/progress` updates) so MCP agents can wait
//! reactively without polling or timers.
//!
//! Tool implementations live in `tools` (core runtime), `tools_plan`,
//! `tools_profile`, `finder_tools`, `tools_doctor`, `tools_config`,
//! `tools_node`, `tools_rules`, and `tools_telemetry`.

mod finder_tools;
#[cfg(test)]
mod tests;
mod tools;
pub(crate) mod tools_config;
pub(crate) mod tools_coordinator;
mod tools_doctor;
pub(crate) mod tools_harness;
mod tools_node;
mod tools_plan;
mod tools_profile;
mod tools_rules;
pub(crate) mod tools_telemetry;
#[cfg(test)]
mod v013_tests;

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::admin::VERSION;
use tools::tool_err;

const CORE_ALWAYS_LOAD_TOOLS: &[&str] = &[
    "locaility_status",
    "locaility_list",
    "locaility_pick",
    "locaility_plan",
    "locaility_profile",
    "locaility_run",
    "locaility_ask",
    "locaility_unload",
    "locaility_skip",
    "locaility_log_errors",
    "locaility_wait",
];

#[derive(Debug, Clone, Default)]
pub struct McpSession {
    pub client_name: Option<String>,
}

impl McpSession {
    fn wants_claude_always_load(&self) -> bool {
        if std::env::var("LOCAILITY_MCP_ALWAYS_LOAD").as_deref() == Ok("0") {
            return false;
        }
        self.client_name
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case("claude-code"))
    }
}

const MCP_USAGE: &str = "locaility-gateway mcp: newline-delimited stdio MCP server.

  locaility-gateway mcp [--state-dir DIR] [--read-only]

Exposes the core runtime, planning, profile, finder, diagnostics, config,
service, node, rules, and telemetry tools over stdio JSON-RPC 2.0.
Pass --read-only (or gateway.mcp_read_only: true) to block mutating admin/download calls.";

/// All tool definitions in advertising order, attaching Claude Code
/// `_meta["anthropic/alwaysLoad"]: true` on core tools when negotiated.
fn all_definitions(always_load_meta: bool) -> Value {
    let mut defs = tools::definitions();
    if let Some(arr) = defs.as_array_mut() {
        for group in [
            tools_plan::definitions(),
            tools_profile::definitions(),
            finder_tools::definitions(),
            tools_doctor::definitions(),
            tools_config::definitions(),
            tools_coordinator::definitions(),
            tools_harness::definitions(),
            tools_node::definitions(),
            tools_rules::definitions(),
            tools_telemetry::definitions(),
        ] {
            if let Some(extra) = group.as_array() {
                arr.extend(extra.iter().cloned());
            }
        }
        if always_load_meta {
            for tool in arr.iter_mut() {
                let is_core = tool
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| CORE_ALWAYS_LOAD_TOOLS.contains(&n));
                if is_core {
                    if let Some(obj) = tool.as_object_mut() {
                        obj.insert("_meta".to_string(), json!({"anthropic/alwaysLoad": true}));
                    }
                }
            }
        }
    }
    defs
}

fn is_mutating_admin_or_download(name: &str, args: &Value) -> bool {
    if name == "locaility_find_get" && args.get("download").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if name == "locaility_harness" && tools_harness::is_mutating_call(args) {
        return true;
    }
    matches!(
        name,
        "locaility_config"
            | "locaility_service"
            | "locaility_node"
            | "locaility_rules"
            | "locaility_find_manage"
    ) && args.get("apply").and_then(Value::as_bool) == Some(true)
}

fn config_mcp_read_only(state_dir: &Path) -> bool {
    crate::cli_kit::load_config_json(state_dir)
        .pointer("/gateway/mcp_read_only")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

async fn call_tool(
    name: &str,
    args: &Value,
    state_dir: &Path,
    read_only: bool,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
) -> Value {
    if (read_only || config_mcp_read_only(state_dir)) && is_mutating_admin_or_download(name, args) {
        return tool_err(format!(
            "MCP server is running in read-only mode; mutating call to '{name}' rejected"
        ));
    }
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
    if let Some(res) = tools_doctor::call(name, args, state_dir).await {
        return res;
    }
    if let Some(res) = tools_config::call(name, args, state_dir).await {
        return res;
    }
    if let Some(res) = tools_coordinator::call(name, args, state_dir).await {
        return res;
    }
    if let Some(res) = tools_harness::call(name, args, state_dir).await {
        return res;
    }
    if let Some(res) = tools_node::call(name, args, state_dir).await {
        return res;
    }
    if let Some(res) = tools_rules::call(name, args, state_dir).await {
        return res;
    }
    if let Some(res) = tools_telemetry::call(name, args, state_dir).await {
        return res;
    }
    tool_err(format!("unknown tool: {name}"))
}

#[cfg(test)]
pub async fn handle_request(
    req: &Value,
    state_dir: &Path,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
) -> Option<Value> {
    handle_request_with_opts(req, state_dir, false, progress_tx).await
}

#[cfg(test)]
pub async fn handle_request_with_opts(
    req: &Value,
    state_dir: &Path,
    read_only: bool,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
) -> Option<Value> {
    let mut session = McpSession::default();
    handle_request_with_session(req, state_dir, read_only, &mut session, progress_tx).await
}

pub async fn handle_request_with_session(
    req: &Value,
    state_dir: &Path,
    read_only: bool,
    session: &mut McpSession,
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
            if let Some(client) = params
                .pointer("/clientInfo/name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                session.client_name = Some(client.to_string());
            }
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
            "result": {"tools": all_definitions(session.wants_claude_always_load())}
        }),
        "tools/call" => {
            let tool = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let res = call_tool(tool, &args, state_dir, read_only, progress_tx).await;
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
    let mut read_only = false;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "-h" | "--help" | "help" => {
                println!("{MCP_USAGE}");
                return 0;
            }
            "--read-only" => {
                read_only = true;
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
    let mut session = McpSession::default();
    while let Some(raw) = line_rx.recv().await {
        let Ok(req) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let progress_token = req.pointer("/params/_meta/progressToken").cloned();
        let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel::<u64>();
        let tx_opt = progress_token.as_ref().map(|_| ptx);

        let fut = handle_request_with_session(&req, &state_dir, read_only, &mut session, tx_opt);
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
    crate::harness::pty_session::global_session_manager().cancel_all_active();
    0
}

#[cfg(test)]
#[path = "cross_stack_tests.rs"]
mod cross_stack_tests;
#[cfg(test)]
#[path = "pty_session_security_tests.rs"]
mod pty_session_security_tests;
