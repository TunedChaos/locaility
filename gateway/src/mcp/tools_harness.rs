// gateway/src/mcp/tools_harness.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP tool `locaility_harness`: catalog listing, recommendations, write-only
//! secret name discovery, and interactive PTY harness installation (`install_start`
//! gated by `PreToolUse` `force_ask`, `install_status`, `install_input` via
//! `InputSource::Agent` + blind `secret_ref`, and `install_cancel`).

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};
use crate::cli_kit::load_config_json;
use crate::harness::auto_select::resolve_auto_harness_pool;
use crate::harness::prereqs::check_prereqs;
use crate::harness::pty_prompts::InputSource;
use crate::harness::pty_session::{
    global_session_manager, SendInputReq, SessionStatus, StartSessionOpts,
};
use crate::harness::recommend::{recommend_harness, RecommendReq};
use crate::harness::{detect_all, load_catalog, wire};
use crate::secrets_store::{detect_backends, list_vault_entries};

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_harness",
            "description": "Inspect local coding harnesses, get hardware- and third-party-backed harness recommendations, list stored secret_ref names (never values), and drive interactive PTY harness installations (install_start prompts the user for approval first; install_status polls output/prompts; install_input answers routine/user-confirmed prompts or injects a blind secret_ref; OS sudo prompts remain human-only).",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "list",
                            "recommend",
                            "dismiss_recommendation",
                            "secret_names",
                            "install_start",
                            "install_status",
                            "install_input",
                            "install_cancel",
                            "bridge_list",
                            "bridge_detect",
                            "bridge_wire",
                            "bridge_install",
                            "bridge_remove",
                            "bridge_dismiss"
                        ],
                        "description": "Operation to perform (default: list)."
                    },
                    "harness": {
                        "type": "string",
                        "description": "Target harness ID for install_start, bridge_wire, or bridge_remove."
                    },
                    "bridge": {
                        "type": "string",
                        "description": "Companion tool-bridge ID (e.g. blender-mcp, maya-mcp, houdini-mcp, godot-mcp) for bridge_wire, bridge_remove, or bridge_dismiss."
                    },
                    "allow_commercial_addon": {
                        "type": "boolean",
                        "description": "Explicitly acknowledge manual commercial DCC host listener setup when wiring commercial bridges (default: false)."
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "Preview companion bridge config edits without writing files (default: false)."
                    },
                    "verify_bridge": {
                        "type": "boolean",
                        "description": "Enable or disable closed-loop headless companion bridge and local VLM render_critic verification (default: auto in hands-off auto mode)."
                    },
                    "max_verify_rounds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 5,
                        "description": "Maximum closed-loop headless bridge + VLM critic repair rounds (default: 3)."
                    },
                    "install_prereqs": {
                        "type": "boolean",
                        "description": "Approve Stage 1 prerequisite runtime installation when starting an install (default: false)."
                    },
                    "auto_answer_routine": {
                        "type": "boolean",
                        "description": "Automatically answer safe routine installer prompts (telemetry=no, user-space PATH=yes, skip post-install cloud login; default: true)."
                    },
                    "accept_license": {
                        "type": "boolean",
                        "description": "Acknowledge and accept restricted/proprietary third-party harness license and Terms of Service for action=install_start (default: false)."
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Active PTY session ID for install_status, install_input, or install_cancel."
                    },
                    "since_seq": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Return transcript chunks with seq > since_seq (default: 0)."
                    },
                    "wait_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 5000,
                        "description": "Optional bounded wait in ms on install_status until new prompt or completion arrives (default: 250)."
                    },
                    "input": {
                        "type": "string",
                        "description": "Non-secret text reply for install_input (never pass API keys or sudo passwords here)."
                    },
                    "secret_ref": {
                        "type": "string",
                        "description": "Blind stored secret name (from action=secret_names) to inject into a SecretToken prompt without exposing secret bytes."
                    },
                    "need": {
                        "type": "string",
                        "description": "Optional task description for action=recommend."
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional model hint for action=recommend."
                    },
                    "open_source_only": {
                        "type": "boolean",
                        "description": "Restrict action=recommend to permissive/copyleft open-source harnesses."
                    },
                    "reset": {
                        "type": "boolean",
                        "description": "Clear dismissed harness recommendations when action=dismiss_recommendation."
                    }
                }
            }
        }
    ])
}

pub fn is_mutating_call(args: &Value) -> bool {
    matches!(
        args.get("action").and_then(Value::as_str).unwrap_or("list"),
        "install_start"
            | "install_input"
            | "install_cancel"
            | "dismiss_recommendation"
            | "bridge_wire"
            | "bridge_install"
            | "bridge_remove"
            | "bridge_dismiss"
    )
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    if name != "locaility_harness" {
        return None;
    }
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim();
    let sd = state_dir.to_path_buf();
    let args_owned = args.clone();
    let action_owned = action.to_string();

    let res = tokio::task::spawn_blocking(move || match action_owned.as_str() {
        "list" => {
            let cfg = load_config_json(&sd);
            let gw_base = wire::gateway_base_url(&cfg);
            let detected = detect_all(&sd);
            let catalog = load_catalog(&sd).unwrap_or_default();
            let pool = resolve_auto_harness_pool(&sd, &cfg);
            let pool_ids: Vec<String> = pool.eligible.iter().map(|e| e.id.clone()).collect();
            let rows: Vec<Value> = catalog
                .harnesses
                .iter()
                .map(|e| {
                    let installed = detected.iter().any(|d| d.id == e.id && d.installed);
                    let prereqs = check_prereqs(Some(&e.id), &e.prereqs);
                    let req_consent =
                        crate::licensing::consent::harness_requires_explicit_consent(e);
                    json!({
                        "id": e.id,
                        "name": e.display_name(),
                        "tier": e.tier,
                        "installed": installed,
                        "wired": wire::is_wired(e, &gw_base),
                        "in_auto_pool": pool_ids.contains(&e.id),
                        "missing_prereqs": prereqs.missing,
                        "any_requires_sudo": prereqs.any_requires_sudo,
                        "installable": e.effective_install_cmd().is_some(),
                        "licensing": e.licensing,
                        "requires_explicit_consent": req_consent,
                    })
                })
                .collect();
            Ok(json!({
                "active": cfg.pointer("/harness/id").cloned().unwrap_or(json!("auto")),
                "auto_pool": pool_ids,
                "harnesses": rows,
            }))
        }
        "recommend" => {
            let cfg = load_config_json(&sd);
            let req = RecommendReq {
                need: args_owned
                    .get("need")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                model_hint: args_owned
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                open_source_only: args_owned
                    .get("open_source_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                ..RecommendReq::default()
            };
            serde_json::to_value(recommend_harness(&sd, &cfg, &req)).map_err(|e| e.to_string())
        }
        "secret_names" => Ok(json!({
            "backends": detect_backends(&sd),
            "secrets": list_vault_entries(&sd),
        })),
        "dismiss_recommendation" => {
            let hid = args_owned.get("harness").and_then(Value::as_str);
            let reset = args_owned
                .get("reset")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let list =
                crate::harness::upgrade_advisor::dismiss_harness_recommendation(&sd, hid, reset)?;
            Ok(json!({"ok": true, "dismissed_recommendations": list}))
        }
        "install_start" => {
            let hid = args_owned
                .get("harness")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "'harness' ID is required for install_start".to_string())?;
            let install_prereqs = args_owned
                .get("install_prereqs")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let auto_answer_routine = args_owned
                .get("auto_answer_routine")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let accept_license = args_owned
                .get("accept_license")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let snap = global_session_manager().start_session(
                &sd,
                StartSessionOpts {
                    harness_id: hid.to_string(),
                    install_prereqs,
                    auto_answer_routine,
                    accept_license,
                },
            )?;
            serde_json::to_value(snap).map_err(|e| e.to_string())
        }
        "install_status" => {
            let sid = args_owned
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "'session_id' is required for install_status".to_string())?;
            let since_seq = args_owned
                .get("since_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let wait_ms = args_owned
                .get("wait_ms")
                .and_then(Value::as_u64)
                .unwrap_or(250)
                .min(5000);
            let deadline = Instant::now() + Duration::from_millis(wait_ms);
            loop {
                let snap = global_session_manager().status(sid, since_seq)?;
                if !snap.chunks.is_empty()
                    || snap.status != SessionStatus::Running
                    || Instant::now() >= deadline
                {
                    break serde_json::to_value(snap).map_err(|e| e.to_string());
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        "install_input" => {
            let sid = args_owned
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "'session_id' is required for install_input".to_string())?;
            let text = args_owned
                .get("input")
                .and_then(Value::as_str)
                .map(str::to_string);
            let secret_ref = args_owned
                .get("secret_ref")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let snap = global_session_manager().send_input(
                &sd,
                sid,
                SendInputReq {
                    source: InputSource::Agent,
                    text,
                    secret_ref,
                    ephemeral_secret: false,
                },
            )?;
            serde_json::to_value(snap).map_err(|e| e.to_string())
        }
        "install_cancel" => {
            let sid = args_owned
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "'session_id' is required for install_cancel".to_string())?;
            let snap = global_session_manager().cancel(sid)?;
            serde_json::to_value(snap).map_err(|e| e.to_string())
        }
        "bridge_list" | "bridge_detect" | "bridge_wire" | "bridge_install" | "bridge_remove"
        | "bridge_dismiss" => {
            let dry_run = if matches!(
                action_owned.as_str(),
                "bridge_wire" | "bridge_install" | "bridge_remove"
            ) {
                crate::control::resolve_dry_run(&args_owned)
            } else {
                args_owned
                    .get("dry_run")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            match crate::control::system_bridges::handle_system_bridges_post(
                &action_owned,
                &args_owned,
                &sd,
                dry_run,
            ) {
                Some(Ok((val, _))) => Ok(val),
                Some(Err(e)) => Err(e),
                None => Err(format!("unhandled bridge action '{action_owned}'")),
            }
        }
        other => Err(format!("unknown locaility_harness action '{other}'")),
    })
    .await;

    match res {
        Ok(Ok(val)) => Some(tool_ok(
            serde_json::to_string_pretty(&val).unwrap_or_default(),
        )),
        Ok(Err(msg)) => Some(tool_err(msg)),
        Err(join_err) => Some(tool_err(format!("harness task panicked: {join_err}"))),
    }
}
