// crates/locaility-cli/src/mcp/tools.rs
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
use crate::http_client;
use crate::runtime::{self, NativeRuntime};
use crate::selector::{self, PickRequest, Tier};
use crate::strategy::{self, PlanRequest};
use crate::strategy_history;
use crate::usage::UsageDb;

#[path = "tools_ops.rs"]
mod ops;

#[path = "tools_schema.rs"]
mod tools_schema;
pub(super) use tools_schema::definitions;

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
    let urgency = args
        .get("urgency")
        .and_then(Value::as_str)
        .and_then(crate::config::RequestUrgency::parse);
    let max_latency_s = args
        .get("max_latency_s")
        .and_then(Value::as_f64)
        .filter(|&v| v.is_finite() && v > 0.0);
    let optimize = args
        .get("optimize")
        .and_then(Value::as_str)
        .and_then(crate::config::OptimizationProfile::parse);
    let harness_req = args.get("harness").and_then(Value::as_str);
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
            urgency,
            max_latency_s,
            optimize,
            ..PlanRequest::default()
        };
        return match strategy::select_plan(&cfg, &snaps, &runtime::is_downloaded, &plan_req) {
            Ok(mut plan) => {
                crate::harness::auto_select::enrich_plan_steps(
                    &mut plan,
                    &cfg,
                    &snaps,
                    state_dir,
                    harness_req,
                );
                let serialized = serde_json::to_value(&plan).unwrap_or_default();
                let bypass = serialized
                    .get("cloud_bypass")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                crate::hooks::eval::record_pick_plan(
                    state_dir,
                    bypass,
                    crate::hooks::eval::extract_planned_steps(&serialized),
                );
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
        urgency,
        max_latency_s,
        optimize,
        disable_downtier: false,
        facet: prompt_sig
            .as_ref()
            .map(|s| s.inferred_facet.clone())
            .filter(|f| f != "general"),
        required_modalities: prompt_sig
            .as_ref()
            .map(|s| {
                s.required_modalities
                    .iter()
                    .filter_map(|m| crate::facets::Modality::parse(m))
                    .collect()
            })
            .unwrap_or_default(),
        strict_modality_gate: prompt_sig.as_ref().is_some_and(|s| s.strict_modality_gate),
    };
    let bctx = selector::BanditContext {
        state_dir: Some(state_dir.to_path_buf()),
        ..selector::BanditContext::default()
    };
    match selector::select_model_with_bandit(&cfg, &snaps, &runtime::is_downloaded, &req, &bctx) {
        Ok(mut pick) => {
            crate::harness::auto_select::attach_harness_to_pick(
                &mut pick,
                &cfg,
                &snaps,
                state_dir,
                harness_req,
                req.task.as_deref(),
                prompt.as_deref(),
                false,
            );
            let serialized = serde_json::to_value(&pick).unwrap_or_default();
            let bypass = serialized
                .get("cloud_bypass")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            crate::hooks::eval::record_pick_plan(
                state_dir,
                bypass,
                crate::hooks::eval::extract_planned_steps(&serialized),
            );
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
        cwd: args
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(runtime::expand_home),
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
        "locaility_log_errors" => ops::call_log_errors(args, state_dir),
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
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        std::env::var("LOCAILITY_AGENT")
                            .ok()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    }),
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
                optimize: args
                    .get("optimize")
                    .and_then(Value::as_str)
                    .and_then(crate::config::OptimizationProfile::parse),
                down: args.get("down").and_then(Value::as_bool).unwrap_or(false),
            };
            match ask_single(state_dir, params).await {
                Ok(ans) => tool_ok(ans),
                Err(e) => tool_err(e),
            }
        }
        "locaility_unload" => ops::call_unload(args, state_dir).await,
        "locaility_skip" => {
            let db = match UsageDb::new(state_dir) {
                Ok(d) => d,
                Err(e) => return Some(tool_err(e)),
            };
            let env_agent = std::env::var("LOCAILITY_AGENT")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let agent = args
                .get("agent")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(env_agent.as_deref())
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
        "locaility_wait" => super::tools_plan::call_wait(args, state_dir).await,
        _ => return None,
    };
    Some(res)
}
