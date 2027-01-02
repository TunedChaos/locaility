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
                    "include": {"type": "array", "items": {"type": "string"}, "description": "Tool recipe: exact repo files to download (default: weight files)."},
                    "revision": {"type": "string", "description": "Optional pinned git commit SHA or tag on Hugging Face (recommended when router.discovery.require_pinned_revision is enabled)."},
                    "runtime": {"type": "string", "description": "Optional managed runtime engine override (e.g. 'whispercpp', 'sdcpp', 'piper', 'llamacpp', 'vllm')."},
                    "adapter_of": {"type": "string", "description": "Optional base model alias (or '<org>/<repo>') when registering a hot-mounted GGUF LoRA adapter."},
                    "lora_scale": {"type": "number", "description": "Optional positive LoRA scaling factor (> 0.0) when adapter_of is set."},
                    "allow_unverified_org": {"type": "boolean", "description": "Explicitly allow downloading from a Hugging Face namespace outside router.discovery.trusted_hf_orgs after user approval (default false)."},
                    "accept_license": {"type": "boolean", "description": "Acknowledge upstream model license, attribution duties, and user compliance responsibility for non-permissive/community-threshold/non-commercial models after user approval (default false)."},
                    "reinstall_venv": {"type": "boolean", "description": "Rebuild an existing tool virtualenv cleanly with --clear when download=true (default false)."}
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
        },
        {
            "name": "locaility_find_manage",
            "description": "Mirror llm-find local inventory and cleanup commands: inspect finder status, installed models, capability catalog, pending quiet-hours downloads, local GGUF/registry facet harvesting, unused-model prune recommendations, or remove a configured model entry. Mutating actions (harvest, prune, remove) default to dry-run (apply=false); ask the user before setting apply=true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["status", "installed", "caps", "pending", "harvest", "repair_tools", "prune", "remove"],
                        "description": "Operation to perform (default: 'status')."
                    },
                    "name": {
                        "type": "string",
                        "description": "Configured model name (required for action='remove'; optional filter for action='harvest')."
                    },
                    "remote": {
                        "type": "boolean",
                        "description": "For action='harvest': also query allowlisted Hugging Face model-card metadata (default: false)."
                    },
                    "window_days": {
                        "type": "integer",
                        "description": "Usage lookback window in days for action='prune'."
                    },
                    "min_requests": {
                        "type": "integer",
                        "description": "Minimum request threshold for action='prune'."
                    },
                    "apply": {
                        "type": "boolean",
                        "description": "false (default) returns a dry-run preview; true updates config.json after user approval."
                    }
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
        "locaility_find_manage" => Some(call_find_manage(args, state_dir).await),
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
        revision: args
            .get("revision")
            .and_then(Value::as_str)
            .map(str::to_string),
        allow_unverified_org: args
            .get("allow_unverified_org")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        accept_license: args
            .get("accept_license")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allow_tty_prompt: false,
        runtime: args
            .get("runtime")
            .and_then(Value::as_str)
            .map(str::to_string),
        adapter_of: args
            .get("adapter_of")
            .and_then(Value::as_str)
            .map(str::to_string),
        lora_scale: args.get("lora_scale").and_then(Value::as_f64),
        reinstall_venv: args
            .get("reinstall_venv")
            .and_then(Value::as_bool)
            .unwrap_or(false),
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
        seed_priors: true,
    };
    match discover_challengers(&opts, state_dir).await {
        Ok(report) => tool_ok(serde_json::to_string(&report).unwrap_or_default()),
        Err(e) => tool_err(e.msg),
    }
}

async fn call_find_manage(args: &Value, state_dir: &Path) -> Value {
    let state = state_dir.to_path_buf();
    let args_owned = args.clone();
    tokio::task::spawn_blocking(move || exec_find_manage(&args_owned, &state))
        .await
        .unwrap_or_else(|e| tool_err(format!("find_manage task failed: {e}")))
}

fn exec_find_manage(args: &Value, state_dir: &Path) -> Value {
    use crate::finder::actions::{
        load_state_config, machine_state, normalized_models_map, pending_rows,
        save_config_with_backup,
    };
    use crate::finder::hf::{is_model_downloaded, load_catalog, model_caps};
    use crate::finder::prune::{parse_models_cleanup_config, plan_prune, query_model_usage};

    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status");
    let apply = args.get("apply").and_then(Value::as_bool).unwrap_or(false);
    let mut cfg = load_state_config(state_dir);

    match action {
        "status" => {
            let st = machine_state(&cfg, state_dir, None);
            tool_ok(serde_json::to_string(&st).unwrap_or_default())
        }
        "installed" => {
            let rows: Vec<Value> = normalized_models_map(&cfg)
                .into_iter()
                .map(|(name, spec)| {
                    let caps: Vec<String> = model_caps(&spec).into_iter().collect();
                    json!({
                        "name": name,
                        "source": spec.get("source"),
                        "memory_gib": spec.get("memory_gib"),
                        "downloaded": is_model_downloaded(&spec),
                        "capabilities": caps,
                    })
                })
                .collect();
            tool_ok(serde_json::to_string(&json!({"models": rows})).unwrap_or_default())
        }
        "caps" => match load_catalog(state_dir) {
            Ok((caps, _)) => tool_ok(serde_json::to_string(&caps).unwrap_or_default()),
            Err(e) => tool_err(e.msg),
        },
        "pending" => match pending_rows(state_dir) {
            Ok(rows) => {
                tool_ok(serde_json::to_string(&json!({"pending": rows})).unwrap_or_default())
            }
            Err(e) => tool_err(e.msg),
        },
        "harvest" => {
            let opts = crate::finder::harvest_cmd::HarvestOpts {
                target_model: args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                apply,
                remote: args.get("remote").and_then(Value::as_bool).unwrap_or(false),
            };
            match crate::finder::harvest_cmd::plan_and_apply_harvest(state_dir, &opts) {
                Ok(rep) => tool_ok(serde_json::to_string(&rep).unwrap_or_default()),
                Err(e) => tool_err(e.msg),
            }
        }
        "repair_tools" => {
            let filter_tool = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let hw = crate::hardware::detect_info().unwrap_or_default();
            if !apply {
                match crate::finder::tool_repair::plan_tool_repairs(state_dir, filter_tool, &hw) {
                    Ok(rows) => tool_ok(
                        serde_json::to_string(&json!({
                            "dry_run": true,
                            "action": "repair_tools",
                            "detected_backend": crate::finder::tool_recipe::classify_pytorch_backend(&hw),
                            "tools": rows,
                        }))
                        .unwrap_or_default(),
                    ),
                    Err(e) => tool_err(e.msg),
                }
            } else {
                let mut cli_args = vec!["--yes".to_string(), "--json".to_string()];
                if let Some(t) = filter_tool {
                    cli_args.push("--tool".to_string());
                    cli_args.push(t.to_string());
                }
                match crate::finder::tool_repair::cmd_repair_tools(&cli_args, state_dir) {
                    Ok(0) => tool_ok(
                        serde_json::to_string(&json!({
                            "dry_run": false,
                            "action": "repair_tools",
                            "repaired": true,
                        }))
                        .unwrap_or_default(),
                    ),
                    Ok(rc) => tool_err(format!("repair_tools exited with status {rc}")),
                    Err(e) => tool_err(e.msg),
                }
            }
        }
        "prune" => {
            let cc = parse_models_cleanup_config(&cfg);
            let win = args
                .get("window_days")
                .and_then(Value::as_u64)
                .unwrap_or(cc.window_days);
            let min_req = args.get("min_requests").and_then(Value::as_u64);
            let now_s = crate::monitor::now_epoch();
            let usage = query_model_usage(state_dir, win, now_s);
            let report = plan_prune(&cfg, &usage, Some(win), min_req);
            let mut removed = Vec::new();
            if apply {
                if let Some(models_obj) = cfg.get_mut("models").and_then(Value::as_object_mut) {
                    for cand in report.candidates.iter().filter(|c| c.removable) {
                        if models_obj.remove(&cand.name).is_some() {
                            removed.push(cand.name.clone());
                        }
                    }
                }
                if !removed.is_empty() {
                    if let Err(e) = save_config_with_backup(state_dir, &cfg) {
                        return tool_err(e.msg);
                    }
                }
            }
            tool_ok(
                serde_json::to_string(&json!({
                    "dry_run": !apply,
                    "removed": removed,
                    "report": report,
                }))
                .unwrap_or_default(),
            )
        }
        "remove" => {
            let Some(name) = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return tool_err("action='remove' requires a non-empty 'name'".to_string());
            };
            let exists = cfg
                .get("models")
                .and_then(Value::as_object)
                .is_some_and(|m| m.contains_key(name));
            if !exists {
                return tool_err(format!("model '{name}' is not configured"));
            }
            if apply {
                if let Some(models_obj) = cfg.get_mut("models").and_then(Value::as_object_mut) {
                    models_obj.remove(name);
                }
                if let Err(e) = save_config_with_backup(state_dir, &cfg) {
                    return tool_err(e.msg);
                }
            }
            tool_ok(
                serde_json::to_string(&json!({
                    "dry_run": !apply,
                    "action": "remove",
                    "name": name,
                    "removed": apply,
                }))
                .unwrap_or_default(),
            )
        }
        other => tool_err(format!("unknown action '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_get_schema_documents_piper_runtime() {
        let defs = definitions();
        let find_get = defs
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "locaility_find_get")
            .unwrap();
        let rt_desc = find_get["inputSchema"]["properties"]["runtime"]["description"]
            .as_str()
            .unwrap();
        assert!(
            rt_desc.contains("piper"),
            "runtime schema description must mention piper, got: {rt_desc}"
        );
    }

    #[test]
    fn mcp_schemas_expose_reinstall_venv_and_find_manage_executes_repair_tools_dry_run() {
        let defs = definitions();
        let find_get = defs
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "locaility_find_get")
            .unwrap();
        assert!(
            find_get["inputSchema"]["properties"]
                .get("reinstall_venv")
                .is_some(),
            "locaility_find_get inputSchema must declare reinstall_venv"
        );

        let find_manage = defs
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == "locaility_find_manage")
            .unwrap();
        let actions = find_manage["inputSchema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(
            actions.iter().any(|v| v.as_str() == Some("repair_tools")),
            "locaility_find_manage action enum must include repair_tools"
        );

        let dir = crate::kit::test_env::unique_temp_dir("locaility-mcp-repair-tools");
        std::fs::write(
            dir.join("config.json"),
            serde_json::json!({"schema_version": 1, "tools": {}}).to_string(),
        )
        .unwrap();
        let out = exec_find_manage(
            &serde_json::json!({"action": "repair_tools", "apply": false}),
            &dir,
        );
        assert_ne!(
            out.get("isError").and_then(Value::as_bool),
            Some(true),
            "locaility_find_manage repair_tools dry-run failed: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
