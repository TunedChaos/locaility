// gateway/src/mcp/finder_tools.rs
//! Finder MCP tools: `locaility_need` (workload discovery) and `locaility_find_get`
//! (the native `llm-find get` pipeline). Both return structured JSON instead of
//! printing, so they never pollute the stdio JSON-RPC stream.

use std::path::Path;

use serde_json::{json, Value};

use crate::finder::challengers::{discover_challengers, ChallengerOpts};
use crate::finder::commands::{need_report, NeedOpts};
use crate::finder::get::{execute_get_json, GetRequest};
use crate::mcp::tools::{tool_err, tool_ok};

pub(super) fn definitions() -> Value {
    json!([
        {
            "name": "locaility_need",
            "description": "Resolve a workload description to capabilities and rank Hugging Face model/tool candidates that fit this machine. Returns resolved capabilities, who already covers each one, and scored candidates with sizes and fit flags.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workload": {"type": "string", "description": "Plain-language description of the workload (e.g. 'transcribe meeting audio', 'summarize long documents')."},
                    "node": {"type": "string", "description": "Optional remote worker node name (as configured in nodes) to evaluate candidates against instead of this machine."},
                    "max_gb": {"type": "number", "description": "Override the memory budget in GiB."},
                    "limit": {"type": "integer", "description": "Max candidates per capability (default 8)."},
                    "all": {"type": "boolean", "description": "Include capabilities that are already covered (default false)."},
                    "gated": {"type": "boolean", "description": "Include gated repos in results (default false; gated downloads stay blocked)."}
                },
                "required": ["workload"],
                "additionalProperties": false
            }
        },
        {
            "name": "locaility_find_get",
            "description": "Run the llm-find get pipeline for one Hugging Face repo: memory/disk/quiet-hours guards, then (with download=true) the download with verification and registration in the config. Dry run by default; always ask the user for explicit approval (presenting target node name, download size, memory estimate vs slot budget, and free disk space) before setting download=true, regardless of model size. Pass optional node to plan or trigger an explicitly approved download on a remote locaility-node worker.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": {"type": "string", "description": "Hugging Face repo id (e.g. 'bartowski/Llama-3.2-3B-Instruct-GGUF')."},
                    "capability": {"type": "string", "description": "Capability key from locaility_need or llm-find caps (e.g. 'code', 'speech-to-text')."},
                    "node": {"type": "string", "description": "Optional remote worker node name (omitting preserves local behavior). Worker downloads require opt-in (--allow-downloads) and explicit user approval."},
                    "name": {"type": "string", "description": "Config name override (default derived from the repo)."},
                    "quant": {"type": "string", "description": "gguf quant label (default: best fitting)."},
                    "slot": {"type": "string", "description": "Restrict fit checks to one configured slot."},
                    "max_gb": {"type": "number", "description": "Override the memory budget in GiB."},
                    "download": {"type": "boolean", "description": "Actually download and register (default false = dry run)."},
                    "now": {"type": "boolean", "description": "Bypass the quiet-hours block for large downloads."},
                    "schedule": {"type": "boolean", "description": "Queue for the quiet-hours window instead of downloading now."},
                    "agent": {"type": "string", "description": "Agent name recorded with the download."},
                    "pip": {"type": "string", "description": "Tool recipe: pip packages (default from the capability recipe)."},
                    "python": {"type": "string", "description": "Tool recipe: Python version (default python3; the recipe value when uv is available)."},
                    "run": {"type": "string", "description": "Tool recipe: run command recorded in the config entry."},
                    "include": {"type": "array", "items": {"type": "string"}, "description": "Tool recipe: exact repo files to download (default: weight files)."}
                },
                "required": ["repo", "capability"],
                "additionalProperties": false
            }
        },
        {
            "name": "locaility_challengers",
            "description": "Discover external challenger models (Hugging Face, Ollama, public benchmark leaderboards) that may outperform installed incumbents for a role while fitting slot memory and disk budgets. Read-only: returns download size, estimated memory, free disk space, local bench history, and dry-run/bench commands. Always ask the user before downloading and promote only after winning locaility bench.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "role": {"type": "string", "description": "Optional role to evaluate (e.g. 'code', 'triage', 'writing', 'reasoning'). Defaults to configured roles."},
                    "source": {"type": "string", "description": "External sources to query: 'all' (default), 'hf', 'ollama', 'leaderboard', or comma-separated list."},
                    "node": {"type": "string", "description": "Optional remote worker node name to evaluate candidates against."},
                    "limit": {"type": "integer", "description": "Max challenger candidates per role (default 5)."},
                    "max_gb": {"type": "number", "description": "Override slot memory budget in GiB."}
                },
                "additionalProperties": false
            }
        }
    ])
}

/// Dispatch a finder tool. Returns None when `name` belongs to another module.
pub(super) async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    match name {
        "locaility_need" => Some(call_need(args, state_dir).await),
        "locaility_find_get" => Some(call_find_get(args, state_dir).await),
        "locaility_challengers" => Some(call_challengers(args, state_dir).await),
        _ => None,
    }
}

async fn call_need(args: &Value, state_dir: &Path) -> Value {
    let workload = match args.get("workload").and_then(Value::as_str) {
        Some(w) if !w.trim().is_empty() => w.to_string(),
        _ => return tool_err("workload is required".to_string()),
    };
    let words: Vec<String> = workload.split_whitespace().map(str::to_string).collect();
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(8) as usize;
    let opts = NeedOpts {
        max_gb: args.get("max_gb").and_then(Value::as_f64),
        all: args.get("all").and_then(Value::as_bool).unwrap_or(false),
        gated: args.get("gated").and_then(Value::as_bool).unwrap_or(false),
    };
    let node = args
        .get("node")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(node_name) = node {
        return match crate::finder::remote::remote_need_report(&node_name, &words, &opts, state_dir)
            .await
        {
            Ok(mut report) => {
                for rows in report.candidates.values_mut() {
                    rows.truncate(limit);
                }
                tool_ok(serde_json::to_string(&report).unwrap_or_default())
            }
            Err(e) => tool_err(e.msg),
        };
    }
    // need_report does blocking Hugging Face I/O; keep the async runtime responsive.
    let state_dir = state_dir.to_path_buf();
    let res = tokio::task::spawn_blocking(move || need_report(&words, &opts, &state_dir)).await;
    match res {
        Ok(Ok(mut report)) => {
            for rows in report.candidates.values_mut() {
                rows.truncate(limit);
            }
            tool_ok(serde_json::to_string(&report).unwrap_or_default())
        }
        Ok(Err(e)) => tool_err(e.msg),
        Err(e) => tool_err(format!("need task failed: {e}")),
    }
}

async fn call_find_get(args: &Value, state_dir: &Path) -> Value {
    let repo = match args.get("repo").and_then(Value::as_str) {
        Some(r) if !r.trim().is_empty() => r.to_string(),
        _ => return tool_err("repo is required".to_string()),
    };
    let capability = match args.get("capability").and_then(Value::as_str) {
        Some(c) if !c.trim().is_empty() => c.to_string(),
        _ => return tool_err("capability is required".to_string()),
    };
    let includes: Vec<String> = match args.get("include") {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) => s.split_whitespace().map(str::to_string).collect(),
        _ => Vec::new(),
    };
    let agent = args
        .get("agent")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            std::env::var("LOCAILITY_AGENT")
                .ok()
                .filter(|s| !s.is_empty())
        });
    let req = GetRequest {
        repo,
        capability,
        quant: args
            .get("quant")
            .and_then(Value::as_str)
            .map(str::to_string),
        name: args.get("name").and_then(Value::as_str).map(str::to_string),
        ctx: args.get("ctx").and_then(Value::as_u64).map(|v| v as usize),
        slot: args.get("slot").and_then(Value::as_str).map(str::to_string),
        agent,
        download: args
            .get("download")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        now: args.get("now").and_then(Value::as_bool).unwrap_or(false),
        schedule: args
            .get("schedule")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        yes: args.get("yes").and_then(Value::as_bool).unwrap_or(false),
        max_gb: args.get("max_gb").and_then(Value::as_f64),
        includes,
        pip: args.get("pip").and_then(Value::as_str).map(str::to_string),
        python: args
            .get("python")
            .and_then(Value::as_str)
            .unwrap_or("python3")
            .to_string(),
        run: args.get("run").and_then(Value::as_str).map(str::to_string),
    };
    let node = args
        .get("node")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(node_name) = node {
        return match crate::finder::remote::remote_get_json(&node_name, &req, state_dir).await {
            Ok((status, mut result)) => {
                let code = if status >= 400 && result.get("error").is_some() {
                    result
                        .get("error")
                        .and_then(|e| e.get("exit_code"))
                        .and_then(Value::as_i64)
                        .unwrap_or(1)
                } else {
                    result.get("code").and_then(Value::as_i64).unwrap_or(0)
                };
                if result.is_object() {
                    result["code"] = json!(code);
                    result["http_status"] = json!(status);
                }
                json!({
                    "content": [{"type": "text", "text": result.to_string()}],
                    "isError": status >= 400 || code != 0,
                })
            }
            Err(e) => tool_err(e.msg),
        };
    }
    match execute_get_json(req, state_dir).await {
        Ok((code, mut result)) => {
            result["code"] = json!(code);
            json!({
                "content": [{"type": "text", "text": result.to_string()}],
                "isError": code != 0,
            })
        }
        Err(e) => tool_err(e.msg),
    }
}

async fn call_challengers(args: &Value, state_dir: &Path) -> Value {
    let opts = ChallengerOpts {
        role: args
            .get("role")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        source: args
            .get("source")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("all")
            .to_string(),
        node: args
            .get("node")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        limit: args.get("limit").and_then(Value::as_u64).unwrap_or(5) as usize,
        max_gb: args.get("max_gb").and_then(Value::as_f64),
    };
    match discover_challengers(&opts, state_dir).await {
        Ok(report) => tool_ok(serde_json::to_string(&report).unwrap_or_default()),
        Err(e) => tool_err(e.msg),
    }
}
