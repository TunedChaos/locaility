// crates/locaility-cli/src/mcp/tools_profile.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP tool `locaility_profile`: inspect per-model inference parameter profiles,
//! quirk hints, avoid_tasks, and pricing for local and cloud models.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};
use crate::config::Config;
use crate::profiles::{Catalog, ProfilePosture};

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_profile",
            "description": "Inspect effective per-model parameter profiles (max_tokens, temperature, reasoning_effort, max_rounds, pricing, quirk notes, and avoid_tasks) for configured local models and catalog cloud models.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "show"],
                        "description": "Operation: 'list' (default) returns summary rows for local and cloud models; 'show' returns the full resolved profile with layer provenance for one model."
                    },
                    "model": {
                        "type": "string",
                        "description": "Local model alias or cloud model ID (required when action='show')."
                    },
                    "task": {
                        "type": "string",
                        "description": "Optional task hint (e.g. coding, hard, triage, review, security_audit, reasoning, writing)."
                    },
                    "posture": {
                        "type": "string",
                        "enum": ["eco", "balanced", "quality"],
                        "description": "Optional optimization posture override."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["all", "local", "cloud"],
                        "description": "Filter for action='list' (default: all)."
                    }
                }
            }
        }
    ])
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    if name != "locaility_profile" {
        return None;
    }
    Some(call_profile(args, state_dir))
}

fn call_profile(args: &Value, state_dir: &Path) -> Value {
    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let action = args.get("action").and_then(Value::as_str).unwrap_or("list");
    let task = args
        .get("task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let posture_override = match args.get("posture").and_then(Value::as_str) {
        Some(raw) => match ProfilePosture::parse(raw) {
            Some(p) => Some(p),
            None => {
                return tool_err(format!(
                    "invalid posture '{raw}' (use eco, balanced, quality)"
                ))
            }
        },
        None => None,
    };

    if action == "show" {
        let Some(model) = args
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return tool_err("action='show' requires a non-empty 'model' argument".to_string());
        };
        let resolved = crate::profiles::resolve_for_config(
            &cfg,
            Some(state_dir),
            model,
            task,
            posture_override,
            None,
        );
        return tool_ok(serde_json::to_string(&resolved).unwrap_or_default());
    }

    let kind_filter = args.get("kind").and_then(Value::as_str).unwrap_or("all");
    let active_posture = posture_override
        .or_else(|| {
            cfg.profile_posture
                .as_deref()
                .and_then(ProfilePosture::parse)
        })
        .unwrap_or_default();
    let catalog = Catalog::load(Some(state_dir));

    let mut local_rows = Vec::new();
    if kind_filter != "cloud" {
        for name in cfg.models.keys() {
            let r = crate::profiles::resolve_for_config(
                &cfg,
                Some(state_dir),
                name,
                task,
                posture_override,
                None,
            );
            local_rows.push(compact_row(name, &r, cfg.gateway.task_fix_round_cap));
        }
    }

    let mut cloud_rows = Vec::new();
    if kind_filter != "local" {
        let mut names: BTreeSet<String> = BTreeSet::new();
        for (pat, spec) in catalog.entries() {
            if spec.kind.as_deref() == Some("cloud") {
                names.insert(pat.clone());
            }
        }
        for (pat, spec) in &cfg.model_profiles {
            if spec.kind.as_deref() == Some("cloud") || !cfg.models.contains_key(pat) {
                names.insert(pat.clone());
            }
        }
        for pat in names {
            let probe = pat.trim_end_matches('*');
            let r = crate::profiles::resolve_for_config(
                &cfg,
                Some(state_dir),
                probe,
                task,
                posture_override,
                None,
            );
            if r.kind.as_deref() == Some("local") && !cfg.model_profiles.contains_key(&pat) {
                continue;
            }
            cloud_rows.push(compact_row(&pat, &r, cfg.gateway.task_fix_round_cap));
        }
    }

    let out = json!({
        "posture": active_posture.as_str(),
        "global_max_rounds": cfg.gateway.task_fix_round_cap,
        "local": local_rows,
        "cloud": cloud_rows,
    });
    tool_ok(serde_json::to_string(&out).unwrap_or_default())
}

fn compact_row(name: &str, r: &crate::profiles::ResolvedProfile, global_cap: i64) -> Value {
    json!({
        "model": name,
        "matched_pattern": r.matched_pattern,
        "provider": r.provider,
        "thinking_model": r.thinking_model,
        "policy": r.policy.as_str(),
        "max_tokens": r.params.max_tokens,
        "temperature": r.params.temperature,
        "reasoning_effort": r.params.reasoning_effort,
        "max_rounds": r.effective_max_rounds(global_cap),
        "pricing": r.pricing,
        "avoid_tasks": r.avoid_tasks,
        "notes": r.notes,
    })
}
