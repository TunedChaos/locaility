// crates/locaility-cli/src/mcp/tools_doctor.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP tool `locaility_doctor`: run deterministic install health checks,
//! detect hardware, report version sync, and check for kit updates.

use std::path::Path;

use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_doctor",
            "description": "Inspect this install: run deterministic doctor checks (version sync, runtime binary, GPUs, PATH links, download lock, SQLite WAL, rules drift, gateway health, hardware drift, systemd linger), detect hardware, report kit/installed versions, or check for available updates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["doctor", "detect", "version", "update_check"],
                        "description": "Operation: 'doctor' (default) runs all health checks; 'detect' returns live hardware info; 'version' returns kit, installed, and frozen interface versions; 'update_check' checks whether a newer release is available."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Optional; for action='update_check', force a fresh check instead of using today's cached check."
                    }
                },
                "additionalProperties": false
            }
        }
    ])
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    if name != "locaility_doctor" {
        return None;
    }
    let state = state_dir.to_path_buf();
    let args_owned = args.clone();
    let res = tokio::task::spawn_blocking(move || call_doctor(&args_owned, &state)).await;
    Some(match res {
        Ok(v) => v,
        Err(e) => tool_err(format!("doctor task failed: {e}")),
    })
}

fn call_doctor(args: &Value, state_dir: &Path) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("doctor");
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);

    match action {
        "doctor" => {
            let checks = crate::doctor::collect(state_dir);
            let status = crate::doctor::overall(&checks);
            let out = json!({
                "status": status,
                "checks": checks.iter().map(|c| json!({
                    "id": c.id,
                    "status": c.status,
                    "detail": c.detail,
                })).collect::<Vec<_>>(),
            });
            tool_ok(serde_json::to_string(&out).unwrap_or_default())
        }
        "detect" => match crate::hardware::detect_info() {
            Ok(info) => match serde_json::to_value(&info) {
                Ok(v) => tool_ok(v.to_string()),
                Err(e) => tool_err(format!("cannot serialize hardware info: {e}")),
            },
            Err(e) => tool_err(format!("hardware detection failed: {e}")),
        },
        "version" => {
            let kit = crate::version::kit_version(state_dir);
            let installed = crate::version::installed_version(state_dir);
            let out = json!({
                "kit": kit,
                "installed": installed,
                "interfaces": crate::schema::interface_versions_json(&kit),
            });
            tool_ok(serde_json::to_string(&out).unwrap_or_default())
        }
        "update_check" => {
            let mut res = crate::version::update_check_with_hook(
                state_dir,
                None,
                force,
                Some(crate::harness::intel_sync::maybe_trigger_weekly_intel_background),
            );
            crate::setup::enforce::annotate_update_check(state_dir, &mut res);
            tool_ok(serde_json::to_string(&res).unwrap_or_default())
        }
        other => tool_err(format!(
            "unknown action '{other}' (use doctor, detect, version, update_check)"
        )),
    }
}
