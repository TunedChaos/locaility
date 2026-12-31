// gateway/src/mcp/tools_plan.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP planning tool `locaility_plan` (issues #30 and #48).

use std::path::Path;

use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};
use crate::cli_use::{admin_headers, collect_slot_snapshots, gateway_is_up, gateway_url};
use crate::config::Config;
use crate::http_client;
use crate::placement::{compute_placement, PlacementRequest};
use crate::runtime::{self, NativeRuntime};
use crate::selector::Tier;
use crate::strategy::{select_plan, PlanRequest};
use crate::strategy_history::load_model_perf_from_state_dir;

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_plan",
            "description": "Compute a hardware-aware local execution strategy or dynamic per-subtask model placement plan (single-device GPU/CPU split, multi-node split, LAN staging plan, or download approval notice). Optionally apply non-disruptive temporary placements or release leases.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["placement", "strategy"],
                        "description": "Plan type: 'placement' (default, per-subtask GPU/CPU & multi-node placement via /admin/plan) or 'strategy' (single/chain/parallel strategy selection)"
                    },
                    "task_id": { "type": "string", "description": "Optional task id for temporary placement leases or release" },
                    "task": { "type": "string", "description": "Task description or role hint" },
                    "prompt": { "type": "string", "description": "Prompt text for complexity and context-window analysis (strategy mode)" },
                    "tier": { "type": "string", "enum": ["small", "medium", "large"] },
                    "min_context": { "type": "integer", "description": "Minimum required context window in tokens" },
                    "subtasks": {
                        "type": "array",
                        "description": "Subtasks (objects with id/role/model/preferred_device/preferred_node in placement mode, or strings in strategy mode)"
                    },
                    "allow_swap": { "type": "boolean" },
                    "allow_chain": { "type": "boolean" },
                    "allow_lan_stage": { "type": "boolean" },
                    "apply": { "type": "boolean", "description": "Apply safe non-disruptive loads on idle/empty slots (placement mode)" },
                    "release": { "type": "boolean", "description": "Release temporary placement leases for task_id" },
                    "ttl_s": { "type": "integer", "description": "Lease TTL in seconds when apply=true" },
                    "overrides": { "type": "object", "description": "Optional orchestrator overrides (max_parallel, prefer_split, allow_swap, allow_lan_stage)" }
                }
            }
        }
    ])
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    if name != "locaility_plan" {
        return None;
    }
    Some(call_plan(args, state_dir).await)
}

async fn call_plan(args: &Value, state_dir: &Path) -> Value {
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let gw = gateway_is_up(&cfg).await;

    if args.get("release").and_then(Value::as_bool) == Some(true) {
        let Some(tid) = args
            .get("task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return tool_err("release=true requires non-empty task_id".to_string());
        };
        if !gw {
            return tool_err("gateway is not running; cannot release placement lease".to_string());
        }
        let url = format!(
            "{}/admin/plan/{}/release",
            gateway_url(&cfg),
            http_client::url_encode_component(tid)
        );
        return match http_client::post_json(&url, &admin_headers(&cfg), &json!({}), 30.0).await {
            Ok((200..=299, resp)) => tool_ok(resp.to_string()),
            Ok((s, resp)) => tool_err(format!("HTTP {s}: {resp}")),
            Err(e) => tool_err(e),
        };
    }

    let mode = args
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("placement");

    if mode == "strategy" {
        let snaps = collect_slot_snapshots(&cfg, &rt, gw).await;
        let history = load_model_perf_from_state_dir(state_dir);
        let tier = match args.get("tier").and_then(Value::as_str) {
            Some(raw) => match Tier::parse(raw) {
                Some(t) => Some(t),
                None => return tool_err(format!("invalid tier '{raw}'")),
            },
            None => None,
        };
        let subtasks: Vec<String> = args
            .get("subtasks")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| {
                        v.as_str()
                            .map(str::to_string)
                            .or_else(|| v.get("task").and_then(Value::as_str).map(str::to_string))
                            .or_else(|| v.get("role").and_then(Value::as_str).map(str::to_string))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let req = PlanRequest {
            task: args.get("task").and_then(Value::as_str).map(str::to_string),
            tier,
            prompt: args
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            min_context: args
                .get("min_context")
                .and_then(Value::as_u64)
                .map(|v| v as usize),
            allow_swap: args
                .get("allow_swap")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            allow_chain: args
                .get("allow_chain")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            require_downloaded: true,
            subtasks,
            step: None,
            steps_declared: None,
            memory_budget_gib: None,
            history: (!history.is_empty()).then_some(history),
        };
        return match select_plan(&cfg, &snaps, &runtime::is_downloaded, &req) {
            Ok(plan) => {
                let val = serde_json::to_value(&plan).unwrap_or_default();
                let bypass = val
                    .get("cloud_bypass")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                crate::hooks::eval::record_pick_consultation(state_dir, bypass);
                tool_ok(val.to_string())
            }
            Err(e) => tool_err(e),
        };
    }

    // Placement mode (default): prefer live gateway /admin/plan when available.
    if gw {
        let url = format!("{}/admin/plan", gateway_url(&cfg));
        return match http_client::post_json(&url, &admin_headers(&cfg), args, 60.0).await {
            Ok((200..=299, resp)) => {
                let bypass = resp
                    .get("cloud_bypass")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                crate::hooks::eval::record_pick_consultation(state_dir, bypass);
                tool_ok(resp.to_string())
            }
            Ok((s, resp)) => tool_err(format!("HTTP {s}: {resp}")),
            Err(e) => tool_err(e),
        };
    }

    let req: PlacementRequest = match serde_json::from_value(args.clone()) {
        Ok(r) => r,
        Err(e) => return tool_err(format!("invalid placement request: {e}")),
    };
    if req.apply {
        return tool_err("apply=true requires a running gateway".to_string());
    }
    let snaps = collect_slot_snapshots(&cfg, &rt, false).await;
    match compute_placement(&cfg, &snaps, &[], &req) {
        Ok(plan) => {
            crate::hooks::eval::record_pick_consultation(state_dir, false);
            tool_ok(serde_json::to_string(&plan).unwrap_or_default())
        }
        Err(e) => tool_err(e),
    }
}
