// gateway/src/mcp/tools_config.rs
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
                            "reload"
                        ],
                        "description": "Operation to perform (default: show)."
                    },
                    "key": {
                        "type": "string",
                        "description": "Option id for setup_set, feature id for setup_mark, preference id for configure_set, or model pattern for profile_set/profile_unset."
                    },
                    "value": {
                        "type": "string",
                        "description": "Value string for setup_set or configure_set, or JSON profile object string for profile_set."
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
        "locaility_config" => Some(
            tokio::task::spawn_blocking(move || call_config(&args_owned, &state))
                .await
                .unwrap_or_else(|e| tool_err(format!("config task failed: {e}"))),
        ),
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
