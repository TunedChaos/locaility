// gateway/src/mcp/tools.rs
//! The ten core runtime MCP tools: status, list, pick, run, ask, unload, skip,
//! usage, log-errors, and wait.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use crate::cli_ask::{ask_single, SingleAskParams};
use crate::cli_run::{default_log_path, default_token_env, execute_run, fire_callbacks, RunOpts};
use crate::cli_usage::cmd_skip;
use crate::cli_use::{admin_headers, collect_slot_snapshots, gateway_is_up, gateway_url};
use crate::config::Config;
use crate::error_slice;
use crate::http_client;
use crate::runtime::{self, NativeRuntime};
use crate::selector::{self, PickRequest, Tier};
use crate::strategy::{self, PlanRequest};
use crate::strategy_history;
use crate::usage::UsageDb;

/// Largest tail of a log file that locaility_log_errors reads (2 MiB).
const LOG_ERRORS_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Tail lines included when the log holds no error lines.
const LOG_ERRORS_TAIL_LINES: usize = 20;

pub(super) fn definitions() -> Value {
    json!([
        {
            "name": "locaility_status",
            "description": "Inspect runtime, gateway URL, loaded model slots, and active request queue.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "locaility_list",
            "description": "List configured local models, tier, download state, and where each is currently loaded.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "locaility_pick",
            "description": "Pick the best configured local model or multi-step strategy (single, chain, parallel) for a prompt/task considering tier, context window, historical performance, and swap cost.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "Task or workload hint (e.g. triage, log, summarize, writing, code, reasoning)."},
                    "tier": {"type": "string", "enum": ["small", "medium", "large"]},
                    "allow_swap": {"type": "boolean", "description": "Allow evicting a larger warm model in an occupied slot (default false)."},
                    "prompt": {"type": "string", "description": "Optional prompt text used to estimate context size and complexity."},
                    "min_context": {"type": "integer", "description": "Optional minimum context window required (tokens)."},
                    "plan": {"type": "boolean", "description": "Return a full multi-step StrategyPlan (single_small, single_large, chain, or parallel)."},
                    "allow_chain": {"type": "boolean", "description": "Allow multi-model draft->critique->revise chain plans when swap cost is justified."},
                    "subtasks": {"type": "array", "items": {"type": "string"}, "description": "Optional independent subtask hints for parallel fan-out planning."}
                }
            }
        },
        {
            "name": "locaility_run",
            "description": "Unload loaded local models (unless keep_loaded=true), run a resource-intensive command (build, test, container, media, data, or compute job) niced, capture combined output to a log file, fire optional webhooks/hooks, and return structured completion status without polling.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "Executable and arguments to run."},
                    "log_path": {"type": "string", "description": "Optional log path (default <state-dir>/logs/last-run.log)."},
                    "keep_loaded": {"type": "boolean", "description": "Keep local models warm instead of unloading first (default false)."},
                    "nice": {"type": "integer", "description": "Unix nice level (default 10; 0 disables nice)."},
                    "tail": {"type": "integer", "description": "Tail lines included in completion result (default 40)."},
                    "errors_only": {"type": "boolean", "description": "On failure, include sliced error lines (error_slice) instead of relying on the raw tail."},
                    "notify_url": {"type": "string", "description": "Optional webhook URL POSTed on completion."},
                    "notify_token_env": {"type": "string", "description": "Env var holding bearer token for notify_url."},
                    "on_done": {"type": "string", "description": "Optional shell command run on completion."}
                },
                "required": ["command"]
            }
        },
        {
            "name": "locaility_ask",
            "description": "Send a prompt (or a concurrent multi-node `subtasks` DAG/batch) to configured local models and return cleaned output(s).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "model": {"type": "string", "description": "Configured model name, 'auto', or 'auto:<task>' (optional when `subtasks` is provided)."},
                    "prompt": {"type": "string", "description": "Prompt text (or shared task context when `subtasks` is provided)."},
                    "subtasks": {"type": "array", "description": "Optional concurrent DAG/batch subtasks across 1..N nodes (objects with id, prompt, role, tier, model, node, slot, strict_pin, depends_on, or '[id=]role:prompt' strings)."},
                    "task_id": {"type": "string", "description": "Optional batch task id when `subtasks` is provided."},
                    "fail_fast": {"type": "boolean", "description": "Abort remaining batch siblings immediately on first failure (default false: settle independent siblings, skip dependents)."},
                    "allow_lan_stage": {"type": "boolean"},
                    "allow_tier_downgrade": {"type": "boolean"},
                    "node": {"type": "string", "description": "Optional target node name (X-LOCAILITY-Node)."},
                    "slot": {"type": "string", "description": "Optional target slot name (X-LOCAILITY-Slot)."},
                    "strict_pin": {"type": "boolean", "description": "Fail fast with 503 if target node/slot is unavailable instead of failing over."},
                    "system": {"type": "string"},
                    "files": {"type": "array", "items": {"type": "string"}},
                    "max_tokens": {"type": "integer"},
                    "temp": {"type": "number"},
                    "json_mode": {"type": "boolean"},
                    "tag": {"type": "string"},
                    "task": {"type": "string"},
                    "tier": {"type": "string", "enum": ["small", "medium", "large"]},
                    "agent": {"type": "string", "description": "Calling-agent name for usage tagging; defaults to locaility-mcp."},
                    "allow_swap": {"type": "boolean"},
                    "down": {"type": "boolean", "description": "Unload models and stop backends after answering."}
                }
            }
        },
        {
            "name": "locaility_unload",
            "description": "Unload one local model or all models (and optionally stop local backends while keeping the gateway running).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "model": {"type": "string"},
                    "all": {"type": "boolean"},
                    "down": {"type": "boolean"}
                }
            }
        },
        {
            "name": "locaility_skip",
            "description": "Record a non-local model skip in the SQLite usage database.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": {"type": "string"},
                    "reason": {"type": "string", "enum": ["trivial", "live-call", "voice", "current-facts", "model-unavailable", "other"]},
                    "tag": {"type": "string"}
                },
                "required": ["agent", "reason"]
            }
        },
        {
            "name": "locaility_usage",
            "description": "Return local vs skipped usage report from locaility.db.",
            "inputSchema": {
                "type": "object",
                "properties": {"days": {"type": "integer", "description": "Lookback days (default 7)."}}
            }
        },
        {
            "name": "locaility_log_errors",
            "description": "Return the error slice (error_slice) of a saved run log instead of the raw log. Defaults to the log written by llm-use run (<state-dir>/logs/last-run.log); reads at most the last 2 MiB. When the log holds no error lines, says so and includes the last 20 lines.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Log file path (default <state-dir>/logs/last-run.log)."}
                }
            }
        },
        {
            "name": "locaility_wait",
            "description": "Block until a gateway event matches the filter (event types, model, slot, node, task id) or the server-side wait timeout expires. Returns the matched event JSON, or a timeout notice. Use instead of polling for task completion (issue #34).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "for": {"type": "array", "items": {"type": "string"}, "description": "Event types to wait for (e.g. task.completed, task.failed, task.cancelled). Empty waits for the gateway default (slot open/idle, queue drained)."},
                    "types": {"type": "string", "description": "Comma-separated event types; alternative to `for`."},
                    "model": {"type": "string", "description": "Only match events for this model."},
                    "slot": {"type": "string", "description": "Only match events for this slot."},
                    "node": {"type": "string", "description": "Only match events from this node."},
                    "task_id": {"type": "string", "description": "Only match events for this task id."},
                    "since": {"type": "integer", "description": "Only match events after this sequence number."},
                    "timeout_s": {"type": "number", "description": "Server-side wait timeout in seconds (default 60, clamped server-side)."},
                    "immediate": {"type": "boolean", "description": "Check current state before waiting (default true)."}
                }
            }
        }
    ])
}
pub(super) fn tool_ok(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": false})
}

pub(super) fn tool_err(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": true})
}

async fn call_status(state_dir: &Path) -> Value {
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let up = rt.running() && rt.healthy().await;
    let gw = gateway_is_up(&cfg).await;
    if gw {
        let slots = http_client::get_json(
            &format!("{}/admin/slots", gateway_url(&cfg)),
            &admin_headers(&cfg),
            10.0,
        )
        .await
        .map(|(_, v)| v.get("slots").cloned().unwrap_or(json!([])))
        .unwrap_or(json!([]));
        let queue = http_client::get_json(
            &format!("{}/admin/queue", gateway_url(&cfg)),
            &admin_headers(&cfg),
            10.0,
        )
        .await
        .map(|(_, v)| v)
        .unwrap_or(json!({}));
        return tool_ok(
            json!({
                "runtime": cfg.runtime,
                "runtime_up": up,
                "gateway_url": format!("{}/v1", gateway_url(&cfg)),
                "slots": slots,
                "queue": queue,
            })
            .to_string(),
        );
    }
    let held = if up {
        rt.assignments().await
    } else {
        BTreeMap::new()
    };
    let slots: Vec<Value> = runtime::slots_or_default(&cfg)
        .into_iter()
        .map(|s| {
            json!({
                "name": s.name,
                "role": s.role,
                "memory_gib": s.memory_gib,
                "max_concurrency": s.max_concurrency,
                "model": held.get(&s.name).cloned(),
            })
        })
        .collect();
    tool_ok(
        json!({
            "runtime": cfg.runtime,
            "runtime_up": up,
            "gateway_url": Value::Null,
            "endpoint": format!("{}/v1", rt.base_url()),
            "slots": slots,
        })
        .to_string(),
    )
}

async fn call_list(state_dir: &Path) -> Value {
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let gw = gateway_is_up(&cfg).await;
    let mut loaded: BTreeMap<String, String> = BTreeMap::new();
    if gw {
        if let Ok((200..=299, body)) = http_client::get_json(
            &format!("{}/admin/slots", gateway_url(&cfg)),
            &admin_headers(&cfg),
            10.0,
        )
        .await
        {
            if let Some(arr) = body.get("slots").and_then(Value::as_array) {
                for s in arr {
                    if let (Some(m), Some(sn)) = (
                        s.get("model").and_then(Value::as_str),
                        s.get("name").and_then(Value::as_str),
                    ) {
                        loaded.insert(m.to_string(), sn.to_string());
                    }
                }
            }
        }
    } else if rt.running() {
        for (s, m) in rt.assignments().await {
            loaded.insert(m, s);
        }
    }
    let models: Vec<Value> = cfg
        .models
        .iter()
        .map(|(name, m)| {
            json!({
                "name": name,
                "tier": selector::infer_tier(name, m).as_str(),
                "loaded_slot": loaded.get(name).cloned(),
                "downloaded": runtime::is_downloaded(m),
                "memory_gib": m.memory_gib,
                "context": m.context,
                "roles": m.roles,
                "tags": m.tags,
            })
        })
        .collect();
    tool_ok(json!({"models": models}).to_string())
}

async fn call_pick(args: &Value, state_dir: &Path) -> Value {
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let gw = gateway_is_up(&cfg).await;
    let snaps = collect_slot_snapshots(&cfg, &rt, gw).await;
    let tier = match args.get("tier").and_then(Value::as_str) {
        Some(raw) => match Tier::parse(raw) {
            Some(t) => Some(t),
            None => return tool_err(format!("invalid tier '{raw}'")),
        },
        None => None,
    };
    let history = strategy_history::load_model_perf_from_state_dir(state_dir);
    let task = args.get("task").and_then(Value::as_str).map(str::to_string);
    let prompt = args
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::to_string);
    let min_context = args
        .get("min_context")
        .and_then(Value::as_u64)
        .map(|v| v as usize);
    let allow_swap = args
        .get("allow_swap")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let allow_chain = args
        .get("allow_chain")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let want_plan = args.get("plan").and_then(Value::as_bool).unwrap_or(false);
    let subtasks: Vec<String> = args
        .get("subtasks")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if want_plan || allow_chain || !subtasks.is_empty() {
        let plan_req = PlanRequest {
            task,
            prompt: prompt.unwrap_or_default(),
            tier,
            min_context,
            allow_swap,
            allow_chain,
            require_downloaded: true,
            subtasks,
            history: Some(history),
            ..PlanRequest::default()
        };
        return match strategy::select_plan(&cfg, &snaps, &runtime::is_downloaded, &plan_req) {
            Ok(plan) => {
                let serialized = serde_json::to_value(&plan).unwrap_or_default();
                let bypass = serialized
                    .get("cloud_bypass")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                crate::hooks::eval::record_pick_consultation(state_dir, bypass);
                tool_ok(serialized.to_string())
            }
            Err(e) => tool_err(e),
        };
    }
    let prompt_sig = prompt
        .as_deref()
        .map(|p| strategy::analyze_prompt(p, None, task.as_deref(), None, None, None));
    let req = PickRequest {
        task: task.or_else(|| prompt_sig.as_ref().map(|s| s.inferred_task.clone())),
        tier: tier.or_else(|| prompt_sig.as_ref().map(|s| s.inferred_tier)),
        allow_swap,
        require_downloaded: true,
        memory_budget_gib: None,
        min_context: min_context.or_else(|| prompt_sig.as_ref().map(|s| s.min_context_tokens)),
        history: Some(history),
    };
    match selector::select_model(&cfg, &snaps, &runtime::is_downloaded, &req) {
        Ok(pick) => {
            let serialized = serde_json::to_value(&pick).unwrap_or_default();
            let bypass = serialized
                .get("cloud_bypass")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            crate::hooks::eval::record_pick_consultation(state_dir, bypass);
            tool_ok(serialized.to_string())
        }
        Err(e) => tool_err(e),
    }
}

async fn call_run(
    args: &Value,
    state_dir: &Path,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
) -> Value {
    let cmd: Vec<String> = args
        .get("command")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if cmd.is_empty() {
        return tool_err("command must be a non-empty string array".to_string());
    }
    let opts = RunOpts {
        log_path: args
            .get("log_path")
            .and_then(Value::as_str)
            .map(runtime::expand_home)
            .unwrap_or_else(|| default_log_path(state_dir)),
        keep_loaded: args
            .get("keep_loaded")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        nice: args.get("nice").and_then(Value::as_i64).unwrap_or(10) as i32,
        tail: args.get("tail").and_then(Value::as_u64).unwrap_or(40) as usize,
        json: true,
        errors_only: args
            .get("errors_only")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        notify_url: args
            .get("notify_url")
            .and_then(Value::as_str)
            .map(str::to_string),
        notify_token_env: args
            .get("notify_token_env")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(default_token_env),
        notify_include_tail: args
            .get("notify_include_tail")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        on_done: args
            .get("on_done")
            .and_then(Value::as_str)
            .map(str::to_string),
        cmd,
    };
    match execute_run(&opts, state_dir, progress_tx).await {
        Ok(res) => {
            fire_callbacks(&opts, &res).await;
            let text = serde_json::to_string(&res).unwrap_or_default();
            json!({"content": [{"type": "text", "text": text}], "isError": res.exit_code != 0})
        }
        Err((_, msg)) => tool_err(msg),
    }
}

async fn call_unload(args: &Value, state_dir: &Path) -> Value {
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let model = args.get("model").and_then(Value::as_str);
    let stop_backends = args.get("down").and_then(Value::as_bool).unwrap_or(false);
    let gw = gateway_is_up(&cfg).await;
    if gw {
        let body = if stop_backends || model.is_none() {
            json!({"all": true})
        } else {
            json!({"model": model})
        };
        let _ = http_client::post_json(
            &format!("{}/admin/unload", gateway_url(&cfg)),
            &admin_headers(&cfg),
            &body,
            1800.0,
        )
        .await;
    } else {
        for (s, m) in rt.assignments().await {
            if stop_backends || model.is_none() || model == Some(m.as_str()) {
                let _ = rt.unload_slot(Some(&m), &s).await;
            }
        }
    }
    if stop_backends {
        rt.down();
    }
    tool_ok(
        json!({"unloaded": model.unwrap_or("all"), "backends_stopped": stop_backends}).to_string(),
    )
}

/// Read at most the last `cap` bytes of a file, dropping a possibly truncated
/// first line so the slicer never starts mid-line.
fn read_log_tail(path: &Path, cap: u64) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.seek(SeekFrom::End(0))?;
    let start = len.saturating_sub(cap);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    if start > 0 {
        if let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            buf.drain(..=nl);
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// locaility_log_errors: the error slice of a saved run log (default the log
/// written by llm-use run) instead of the raw log.
fn call_log_errors(args: &Value, state_dir: &Path) -> Value {
    let path = match args.get("path").and_then(Value::as_str) {
        Some(p) => runtime::expand_home(p),
        None => default_log_path(state_dir),
    };
    let text = match read_log_tail(&path, LOG_ERRORS_MAX_BYTES) {
        Ok(t) => t,
        Err(e) => return tool_err(format!("cannot read log {}: {e}", path.display())),
    };
    let path_str = path.display().to_string();
    let errors = error_slice::extract_errors(&text);
    if errors.is_empty() {
        let lines: Vec<&str> = text.lines().collect();
        let from = lines.len().saturating_sub(LOG_ERRORS_TAIL_LINES);
        let tail: Vec<&str> = lines[from..].to_vec();
        return tool_ok(
            json!({"path": path_str, "error_lines": 0, "note": "no error lines found", "tail": tail})
                .to_string(),
        );
    }
    tool_ok(
        json!({"path": path_str, "error_lines": errors.len(), "errors": errors.join("\n")})
            .to_string(),
    )
}

/// Dispatch one of the ten core tools. Returns None when `name` belongs to another
/// module (the finder tools), so the caller can try those before giving up.
pub(super) async fn call(
    name: &str,
    args: &Value,
    state_dir: &Path,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<u64>>,
) -> Option<Value> {
    let res = match name {
        "locaility_status" => call_status(state_dir).await,
        "locaility_list" => call_list(state_dir).await,
        "locaility_pick" => call_pick(args, state_dir).await,
        "locaility_run" => call_run(args, state_dir, progress_tx).await,
        "locaility_log_errors" => call_log_errors(args, state_dir),
        "locaility_ask" => {
            if args
                .get("subtasks")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
            {
                return Some(crate::cli_ask::dag::mcp_ask_dag(args, state_dir).await);
            }
            let model = args.get("model").and_then(Value::as_str).unwrap_or("");
            let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("");
            if model.is_empty() || prompt.trim().is_empty() {
                return Some(tool_err(
                    "model and prompt are required (or provide non-empty subtasks)".to_string(),
                ));
            }
            let params = SingleAskParams {
                model: model.to_string(),
                prompt: prompt.to_string(),
                system: args
                    .get("system")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                files: args
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                max_tokens: args.get("max_tokens").and_then(Value::as_u64),
                temp: args.get("temp").and_then(Value::as_f64),
                json_mode: args
                    .get("json_mode")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                tag: args.get("tag").and_then(Value::as_str).map(str::to_string),
                task: args.get("task").and_then(Value::as_str).map(str::to_string),
                tier: args
                    .get("tier")
                    .and_then(Value::as_str)
                    .and_then(Tier::parse),
                agent: args
                    .get("agent")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                node: args.get("node").and_then(Value::as_str).map(str::to_string),
                slot: args.get("slot").and_then(Value::as_str).map(str::to_string),
                strict_pin: args
                    .get("strict_pin")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                allow_swap: args
                    .get("allow_swap")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                down: args.get("down").and_then(Value::as_bool).unwrap_or(false),
            };
            match ask_single(state_dir, params).await {
                Ok(ans) => tool_ok(ans),
                Err(e) => tool_err(e),
            }
        }
        "locaility_unload" => call_unload(args, state_dir).await,
        "locaility_skip" => {
            let db = match UsageDb::new(state_dir) {
                Ok(d) => d,
                Err(e) => return Some(tool_err(e)),
            };
            let agent = args
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("other");
            let mut argv = vec![
                "--agent".into(),
                agent.into(),
                "--reason".into(),
                reason.into(),
            ];
            if let Some(t) = args.get("tag").and_then(Value::as_str) {
                argv.push("--tag".into());
                argv.push(t.into());
            }
            cmd_skip(&argv, &db);
            tool_ok(json!({"recorded": true, "agent": agent, "reason": reason}).to_string())
        }
        "locaility_usage" => {
            let db = match UsageDb::new(state_dir) {
                Ok(d) => d,
                Err(e) => return Some(tool_err(e)),
            };
            let days = args.get("days").and_then(Value::as_i64).unwrap_or(7);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let report = db.report(Some((now - days * 86_400) as f64), "model").await;
            tool_ok(report.to_string())
        }
        "locaility_wait" => call_wait(args, state_dir).await,
        _ => return None,
    };
    Some(res)
}

/// Block on GET /events/wait until a matching event arrives or the server-side
/// wait times out (issue #34). Returns the matched event JSON, or a timeout
/// notice. Replaces client-side polling for task completion.
async fn call_wait(args: &Value, state_dir: &Path) -> Value {
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    if !gateway_is_up(&cfg).await {
        return tool_err("gateway is not up; start it with llm-use".to_string());
    }
    // `for` (array) and `types` (string or array) both feed the type filter.
    let mut types: Vec<String> = Vec::new();
    for key in ["for", "types"] {
        match args.get(key) {
            Some(Value::Array(items)) => {
                types.extend(items.iter().filter_map(Value::as_str).map(str::to_string))
            }
            Some(Value::String(s)) => types.extend(
                s.split(',')
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string),
            ),
            _ => {}
        }
    }
    let mut query: Vec<String> = Vec::new();
    if !types.is_empty() {
        query.push(format!(
            "types={}",
            http_client::url_encode_component(&types.join(","))
        ));
    }
    for (key, val) in [
        ("model", args.get("model")),
        ("slot", args.get("slot")),
        ("node", args.get("node")),
        ("task_id", args.get("task_id")),
    ] {
        if let Some(v) = val.and_then(Value::as_str) {
            query.push(format!("{key}={}", http_client::url_encode_component(v)));
        }
    }
    if let Some(seq) = args.get("since").and_then(Value::as_u64) {
        query.push(format!("since={seq}"));
    }
    let timeout = args
        .get("timeout_s")
        .and_then(Value::as_f64)
        .unwrap_or(60.0);
    query.push(format!("timeout_s={timeout}"));
    let immediate = args
        .get("immediate")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    query.push(format!("immediate={immediate}"));
    let url = format!("{}/events/wait?{}", gateway_url(&cfg), query.join("&"));
    // Wait past the server-side timeout so its JSON reply always arrives.
    match http_client::get_json(&url, &admin_headers(&cfg), timeout + 10.0).await {
        Ok((code, mut body)) if (200..300).contains(&code) => {
            if body.pointer("/event/type").and_then(Value::as_str)
                == Some(crate::events::TASK_CANCELLED)
            {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("do_not_resubmit".to_string(), json!(true));
                    obj.insert(
                        "notice".to_string(),
                        json!(crate::error::CANCELLED_PROMPT_MESSAGE),
                    );
                }
            }
            tool_ok(body.to_string())
        }
        Ok((code, _)) => tool_err(format!("gateway wait returned HTTP {code}")),
        Err(e) => tool_err(format!("wait failed: {e}")),
    }
}
