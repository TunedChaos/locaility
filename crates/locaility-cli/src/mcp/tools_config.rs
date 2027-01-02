// crates/locaility-cli/src/mcp/tools_config.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP tools `locaility_config` and `locaility_service`: inspect and update
//! progressive setup features, user preferences, profile registry sync, gateway
//! hot-reload, and background gateway/node service units. Mutating actions
//! default to dry-run (`apply: false`) and never write to stdout.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};
use crate::kit;

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_config",
            "description": "Inspect and update LocAIlity setup, preferences, profile overrides/sync, and gateway hot-reload. Mutating actions default to dry-run (apply=false); ask the user for explicit approval before setting apply=true.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "show",
                            "pending_options",
                            "setup_set",
                            "setup_mark",
                            "setup_ack",
                            "configure_set",
                            "configure_keep_defaults",
                            "profile_set",
                            "profile_unset",
                            "profile_sync",
                            "router_show",
                            "router_set",
                            "node_show",
                            "node_set",
                            "reload"
                        ],
                        "description": "Operation to perform (default: show)."
                    },
                    "node": {
                        "type": "string",
                        "description": "Optional remote worker node name for action='node_show', 'node_set', or 'show' (omit or 'local' for coordinator)."
                    },
                    "key": {
                        "type": "string",
                        "description": "Option id for setup_set, feature id for setup_mark, preference id for configure_set, model pattern for profile_set/profile_unset, or router field key for router_set (e.g. cost_profile, enabled, proxy_cloud_bypass_action, exploration_max_tier, discovery.inspect_gguf_templates)."
                    },
                    "value": {
                        "type": "string",
                        "description": "Value string for setup_set, configure_set, or router_set, or JSON profile object string for profile_set."
                    },
                    "status": {
                        "type": "string",
                        "enum": ["configured", "skipped"],
                        "description": "Feature status for action=setup_mark."
                    },
                    "platform": {
                        "type": "string",
                        "description": "Optional agent platform or topology filter for preferences (e.g. agents, grokbot, openclaw, letta, hermes for persistent individual-agent scope; hybrid, antigravity, factory, goose for dual agent+project scope; or codex, claude, gemini, grok for project scope)."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Force profile registry sync even when cache is fresh (action=profile_sync)."
                    },
                    "apply": {
                        "type": "boolean",
                        "description": "false (default) returns a dry-run preview; true writes changes after user approval."
                    }
                }
            }
        },
        {
            "name": "locaility_service",
            "description": "Inspect and manage LocAIlity background services (systemd user/system units on Linux, launchd agents on macOS) for locaility-gateway and locaility-node, plus systemd user linger checks. Mutating actions default to dry-run (apply=false).",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["status", "linger", "install", "remove", "restart"],
                        "description": "Operation to perform (default: status)."
                    },
                    "target": {
                        "type": "string",
                        "enum": ["gateway", "node", "all"],
                        "description": "Target service unit (default: gateway)."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["user", "system"],
                        "description": "Service scope (default: user; system is Linux-only and requires root)."
                    },
                    "port": {
                        "type": "integer",
                        "description": "Node listen port for install (default: 18770)."
                    },
                    "advertise_host": {
                        "type": "string",
                        "description": "Advertised host/IP for locaility-node install."
                    },
                    "allow_downloads": {
                        "type": "boolean",
                        "description": "Pass --allow-downloads to locaility-node unit."
                    },
                    "enable_linger": {
                        "type": "boolean",
                        "description": "Run loginctl enable-linger on Linux user install or action=linger."
                    },
                    "apply": {
                        "type": "boolean",
                        "description": "false (default) returns a dry-run preview; true executes after user approval."
                    }
                }
            }
        }
    ])
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    let state = state_dir.to_path_buf();
    let args_owned = args.clone();
    match name {
        "locaility_config" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("show");
            let remote_node = str_arg(args, "node").filter(|n| *n != "local");
            if action == "node_show" || (action == "show" && remote_node.is_some()) {
                let Some(node_name) = remote_node else {
                    return Some(tool_err(
                        "action='node_show' requires a non-empty remote 'node' name".to_string(),
                    ));
                };
                let res =
                    crate::control::remote_node_exec::mcp_node_show(state_dir, node_name).await;
                return Some(match res {
                    Ok(v) => ok_json(v),
                    Err(e) => tool_err(e),
                });
            }
            if action == "node_set" {
                let Some(node_name) = remote_node else {
                    return Some(tool_err(
                        "action='node_set' requires a non-empty remote 'node' name".to_string(),
                    ));
                };
                let key_opt = str_arg(args, "key");
                let raw_val = args.get("value").and_then(Value::as_str).unwrap_or("");
                let apply = flag(args, "apply");
                let res = crate::control::remote_node_exec::mcp_node_set(
                    state_dir, node_name, key_opt, raw_val, apply,
                )
                .await;
                return Some(match res {
                    Ok(v) => ok_json(v),
                    Err(e) => tool_err(e),
                });
            }
            Some(
                tokio::task::spawn_blocking(move || call_config(&args_owned, &state))
                    .await
                    .unwrap_or_else(|e| tool_err(format!("config task failed: {e}"))),
            )
        }
        "locaility_service" => Some(
            tokio::task::spawn_blocking(move || call_service(&args_owned, &state))
                .await
                .unwrap_or_else(|e| tool_err(format!("service task failed: {e}"))),
        ),
        _ => None,
    }
}

fn ok_json(v: Value) -> Value {
    tool_ok(serde_json::to_string(&v).unwrap_or_default())
}

fn str_arg<'a>(args: &'a Value, field: &str) -> Option<&'a str> {
    args.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn flag(args: &Value, field: &str) -> bool {
    args.get(field).and_then(Value::as_bool).unwrap_or(false)
}

fn save_cfg(state_dir: &Path, cfg: &Value) -> Result<(), String> {
    let mut stamped = cfg.clone();
    crate::schema::stamp_config_schema_version(&mut stamped);
    let mut body = serde_json::to_string_pretty(&stamped)
        .map_err(|e| format!("cannot encode config.json: {e}"))?;
    body.push('\n');
    let _ = crate::version::backup_config(state_dir);
    fs::create_dir_all(state_dir).map_err(|e| format!("cannot create state dir: {e}"))?;
    let path = state_dir.join("config.json");
    kit::atomic_write(&path, body.as_bytes(), None)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn call_config(args: &Value, state_dir: &Path) -> Value {
    let action = args.get("action").and_then(Value::as_str).unwrap_or("show");
    let apply = flag(args, "apply");
    let platform = str_arg(args, "platform");
    let mut cfg = crate::cli_kit::load_config_json(state_dir);

    match action {
        "show" => ok_json(json!({
            "setup": crate::setup::inspect(state_dir, &cfg),
            "preferences": crate::setup::preferences::status_json(state_dir, &cfg, platform),
        })),
        "pending_options" => ok_json(json!({
            "setup_options": crate::setup::options::build_prompt_payload(
                &crate::setup::options::unseen_options(state_dir, &cfg)
            ),
            "preferences": crate::setup::preferences::prompt_payload(state_dir, &cfg, platform),
        })),
        "setup_set" => {
            let Some(key) = str_arg(args, "key") else {
                return tool_err("action='setup_set' requires a non-empty 'key'".to_string());
            };
            let value = args.get("value").and_then(Value::as_str).unwrap_or("");
            match crate::setup::options::apply_option_setting(&mut cfg, key, value) {
                Ok(written) => {
                    if apply {
                        if let Err(e) = save_cfg(state_dir, &cfg) {
                            return tool_err(e);
                        }
                        if let Err(e) =
                            crate::setup::options::mark_option_seen(state_dir, &cfg, key)
                        {
                            return tool_err(e);
                        }
                    }
                    ok_json(json!({"dry_run": !apply, "key": key, "applied_value": written}))
                }
                Err(e) => tool_err(e),
            }
        }
        "setup_mark" => {
            let Some(key) = str_arg(args, "key") else {
                return tool_err("action='setup_mark' requires a non-empty 'key'".to_string());
            };
            let status = args
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("configured");
            if !crate::setup::MARK_STATUSES.contains(&status) {
                return tool_err(format!("invalid status '{status}'"));
            }
            if !crate::setup::FEATURE_IDS.contains(&key) {
                return tool_err(format!("unknown setup feature '{key}'"));
            }
            cfg["setup"][key] = json!(status);
            if apply {
                if let Err(e) = save_cfg(state_dir, &cfg) {
                    return tool_err(e);
                }
            }
            ok_json(json!({"dry_run": !apply, "key": key, "status": status}))
        }
        "setup_ack" => {
            if apply {
                if let Err(e) = crate::setup::options::mark_all_seen(state_dir, &cfg) {
                    return tool_err(e);
                }
            }
            ok_json(json!({"dry_run": !apply, "action": "setup_ack", "acked": apply}))
        }
        "configure_set" => {
            let Some(key) = str_arg(args, "key") else {
                return tool_err("action='configure_set' requires a non-empty 'key'".to_string());
            };
            let value = args.get("value").and_then(Value::as_str).unwrap_or("");
            match crate::setup::preferences::set_pref(state_dir, &mut cfg, key, value, !apply) {
                Ok(written) => {
                    if apply {
                        if let Err(e) = save_cfg(state_dir, &cfg) {
                            return tool_err(e);
                        }
                    }
                    ok_json(json!({"dry_run": !apply, "key": key, "applied_value": written}))
                }
                Err(e) => tool_err(e),
            }
        }
        "configure_keep_defaults" => {
            match crate::setup::preferences::keep_defaults(state_dir, &mut cfg, platform, !apply) {
                Ok(kept) => {
                    if apply {
                        if let Err(e) = save_cfg(state_dir, &cfg) {
                            return tool_err(e);
                        }
                    }
                    ok_json(json!({"dry_run": !apply, "kept": kept}))
                }
                Err(e) => tool_err(e),
            }
        }
        "profile_set" => {
            let Some(pattern) = str_arg(args, "key") else {
                return tool_err("action='profile_set' requires 'key' (model pattern)".to_string());
            };
            let Some(raw_spec) = str_arg(args, "value") else {
                return tool_err("action='profile_set' requires JSON object 'value'".to_string());
            };
            let parsed_val: Value = match serde_json::from_str(raw_spec) {
                Ok(v) => v,
                Err(e) => return tool_err(format!("invalid profile JSON: {e}")),
            };
            let Some(param_map) = parsed_val.as_object() else {
                return tool_err("profile 'value' must be a JSON object".to_string());
            };
            if !apply {
                return ok_json(
                    json!({"dry_run": true, "action": "profile_set", "pattern": pattern}),
                );
            }
            match crate::profiles::cli::write_user_profile_override(
                state_dir, pattern, None, None, param_map, None, None,
            ) {
                Ok(changed) => ok_json(
                    json!({"dry_run": false, "action": "profile_set", "pattern": pattern, "changed": changed}),
                ),
                Err(e) => tool_err(e),
            }
        }
        "profile_unset" => {
            let Some(pattern) = str_arg(args, "key") else {
                return tool_err(
                    "action='profile_unset' requires 'key' (model pattern)".to_string(),
                );
            };
            let existed = cfg
                .get_mut("model_profiles")
                .and_then(Value::as_object_mut)
                .is_some_and(|m| m.remove(pattern).is_some());
            if apply && existed {
                if let Err(e) = save_cfg(state_dir, &cfg) {
                    return tool_err(e);
                }
            }
            ok_json(
                json!({"dry_run": !apply, "action": "profile_unset", "pattern": pattern, "removed": existed}),
            )
        }
        "profile_sync" => {
            if !apply {
                return ok_json(json!({"dry_run": true, "action": "profile_sync"}));
            }
            match crate::profiles::sync::sync_if_due(state_dir, flag(args, "force"), false) {
                Ok(report) => ok_json(
                    json!({"dry_run": false, "action": "profile_sync", "outcome": format!("{report:?}")}),
                ),
                Err(e) => tool_err(e),
            }
        }
        "router_show" => {
            let eff = effective_router_from_cfg(&cfg);
            ok_json(json!({
                "router": eff,
                "raw_router": cfg.get("router").cloned().unwrap_or(Value::Null),
            }))
        }
        "router_set" => {
            let Some(raw_key) = str_arg(args, "key") else {
                return tool_err("action='router_set' requires a non-empty 'key'".to_string());
            };
            let raw_val = args.get("value").and_then(Value::as_str).unwrap_or("");
            match apply_router_key_setting(&mut cfg, raw_key, raw_val) {
                Ok((norm_key, written)) => {
                    if apply {
                        if let Err(e) = save_cfg(state_dir, &cfg) {
                            return tool_err(e);
                        }
                    }
                    ok_json(json!({
                        "dry_run": !apply,
                        "action": "router_set",
                        "key": norm_key,
                        "applied_value": written,
                        "router": effective_router_from_cfg(&cfg),
                    }))
                }
                Err(e) => tool_err(e),
            }
        }
        "reload" => {
            if !apply {
                return ok_json(json!({"dry_run": true, "action": "reload"}));
            }
            let reloaded = crate::node::cli::crud::reload_local_gateway(state_dir);
            ok_json(json!({"dry_run": false, "action": "reload", "reloaded": reloaded}))
        }
        other => tool_err(format!("unknown action '{other}'")),
    }
}

fn call_service(args: &Value, state_dir: &Path) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status");
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("gateway");
    let scope = args.get("scope").and_then(Value::as_str).unwrap_or("user");
    let port = match args.get("port").and_then(Value::as_u64) {
        None => None,
        Some(p) => match u16::try_from(p) {
            Ok(v) => Some(v),
            Err(_) => return tool_err(format!("port must be between 0 and 65535, got {p}")),
        },
    };
    let advertise_host = str_arg(args, "advertise_host");
    let allow_downloads = flag(args, "allow_downloads");
    let enable_linger = flag(args, "enable_linger");
    let dry_run = action != "status" && !flag(args, "apply");

    match crate::service::execute_service_json(
        &crate::service::ServiceJsonReq {
            action,
            target,
            scope,
            port,
            advertise_host,
            allow_downloads,
            enable_linger,
            dry_run,
        },
        state_dir,
    ) {
        Ok(v) => ok_json(v),
        Err(e) => tool_err(e),
    }
}

fn effective_router_from_cfg(cfg: &Value) -> crate::config::RouterConfig {
    crate::config_normalize::normalize_router_config(
        cfg.get("router"),
        cfg.pointer("/gateway/router"),
    )
}

fn parse_router_bool(key: &str, raw: &str) -> Result<Value, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(json!(true)),
        "false" | "0" | "no" | "off" => Ok(json!(false)),
        other => Err(format!(
            "router key '{key}' expects boolean (true or false), got '{other}'"
        )),
    }
}

fn parse_router_f64(key: &str, raw: &str, min: f64, max: f64) -> Result<Value, String> {
    let n: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("router key '{key}' expects a number, got '{raw}'"))?;
    if !n.is_finite() || n < min || n > max {
        return Err(format!(
            "router key '{key}' must be in {min}..={max}, got '{raw}'"
        ));
    }
    Ok(json!(n))
}

fn parse_router_str_list(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(json!([]));
    }
    if trimmed.starts_with('[') {
        let arr: Vec<String> =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON string array: {e}"))?;
        let cleaned: Vec<String> = arr
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        return Ok(json!(cleaned));
    }
    let items: Vec<String> = trimmed
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    Ok(json!(items))
}

fn apply_router_key_setting(
    cfg: &mut Value,
    raw_key: &str,
    raw_val: &str,
) -> Result<(String, Value), String> {
    let short = raw_key
        .trim()
        .strip_prefix("router.")
        .unwrap_or_else(|| raw_key.trim());
    let parsed = match short {
        "enabled"
        | "cloud_bypass_enabled"
        | "discovery.require_pinned_revision"
        | "discovery.inspect_gguf_templates"
        | "discovery.strict_stage_gguf_header" => parse_router_bool(short, raw_val)?,
        "cost_profile" => {
            let Some(cp) = crate::config::CostProfile::parse(raw_val) else {
                return Err(format!(
                    "router key 'cost_profile' expects cheapest, balanced, or fastest; got '{raw_val}'"
                ));
            };
            serde_json::to_value(cp).unwrap_or_else(|_| json!("balanced"))
        }
        "proxy_cloud_bypass_action" => {
            let Some(act) = crate::config::ProxyCloudBypassAction::parse(raw_val) else {
                return Err(format!(
                    "router key 'proxy_cloud_bypass_action' expects headers_only or reject; got '{raw_val}'"
                ));
            };
            serde_json::to_value(act).unwrap_or_else(|_| json!("headers_only"))
        }
        "exploration_max_tier" => {
            let Some(tier) = crate::selector::Tier::parse(raw_val) else {
                return Err(format!(
                    "router key 'exploration_max_tier' expects small, medium, or large; got '{raw_val}'"
                ));
            };
            json!(tier.as_str())
        }
        "prior_strength" => parse_router_f64(short, raw_val, 1.0, 50.0)?,
        "max_effective_samples" => parse_router_f64(short, raw_val, 10.0, 10_000.0)?,
        "ewma_alpha" => parse_router_f64(short, raw_val, 0.01, 1.0)?,
        "min_mature_samples" => parse_router_f64(short, raw_val, 5.0, 100.0)?,
        "exploration_budget_ratio" => parse_router_f64(short, raw_val, 0.0, 0.50)?,
        "default_kwh_usd" => parse_router_f64(short, raw_val, 0.0, 5.0)?,
        "min_bypass_samples" => {
            let n: u64 = raw_val
                .trim()
                .parse()
                .map_err(|_| format!("router key '{short}' expects an integer, got '{raw_val}'"))?;
            if !(1..=1_000).contains(&n) {
                return Err(format!(
                    "router key '{short}' must be in 1..=1000, got '{n}'"
                ));
            }
            json!(n)
        }
        "discovery.trusted_hf_orgs" | "discovery.allowed_mirror_hosts" => {
            parse_router_str_list(raw_val)?
        }
        other => {
            return Err(format!(
                "unknown router key '{other}' (expected enabled, cost_profile, prior_strength, max_effective_samples, ewma_alpha, min_mature_samples, min_bypass_samples, cloud_bypass_enabled, proxy_cloud_bypass_action, exploration_max_tier, exploration_budget_ratio, default_kwh_usd, discovery.require_pinned_revision, discovery.inspect_gguf_templates, discovery.strict_stage_gguf_header, discovery.trusted_hf_orgs, discovery.allowed_mirror_hosts)"
            ))
        }
    };
    let full_key = format!("router.{short}");
    let root = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json root must be an object".to_string())?;
    let router_obj = root
        .entry("router".to_string())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "'router' section in config.json is not an object".to_string())?;
    if let Some(disc_field) = short.strip_prefix("discovery.") {
        let disc_obj = router_obj
            .entry("discovery".to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| {
                "'router.discovery' section in config.json is not an object".to_string()
            })?;
        disc_obj.insert(disc_field.to_string(), parsed.clone());
    } else {
        router_obj.insert(short.to_string(), parsed.clone());
    }
    Ok((full_key, parsed))
}
