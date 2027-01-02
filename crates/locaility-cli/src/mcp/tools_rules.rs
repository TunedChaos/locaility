// crates/locaility-cli/src/mcp/tools_rules.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! MCP tool `locaility_rules`: inspect and manage agent platform rules,
//! native lifecycle hooks, and the local harness catalog.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::tools::{tool_err, tool_ok};
use crate::cli_kit;
use crate::harness::mcp_clients::{run_mcp_client_action, McpClientPlatform};
use crate::hooks::install::{run_platform_action, HookPlatform};
use crate::hooks::subagent_profiles::{run_subagent_profiles_action, SubagentProfilePlatform};
use crate::runtime;

pub fn definitions() -> Value {
    json!([
        {
            "name": "locaility_rules",
            "description": "Inspect and manage agent platform rules files, native lifecycle hook wiring, and local agent harnesses. Mutating actions default to dry-run (apply=false); ask the user for explicit approval before setting apply=true.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "rules_list",
                            "rules_check",
                            "rules_audit",
                            "rules_install",
                            "rules_remove",
                            "hooks_check",
                            "hooks_install",
                            "hooks_remove",
                            "hooks_audit",
                            "mcp_check",
                            "mcp_install",
                            "mcp_remove",
                            "harness_list",
                            "harness_select",
                            "harness_sync_models"
                        ],
                        "description": "Operation to perform (default: 'rules_list')."
                    },
                    "platform": {
                        "type": "string",
                        "description": "Optional platform id (rules/mcp actions) or hook platform: claude, antigravity, cursor, gemini, opencode, generic, git."
                    },
                    "project": {
                        "type": "string",
                        "description": "Optional project directory path for rules_install or rules_remove."
                    },
                    "harness": {
                        "type": "string",
                        "description": "Harness id (required for harness_select and harness_sync_models)."
                    },
                    "acp": {
                        "type": "boolean",
                        "description": "Optional ACP-safe MCP entry flag for mcp_install or mcp_check (default false)."
                    },
                    "apply": {
                        "type": "boolean",
                        "description": "false (default) returns a dry-run preview; true writes changes after user approval."
                    }
                }
            }
        }
    ])
}

pub async fn call(name: &str, args: &Value, state_dir: &Path) -> Option<Value> {
    if name != "locaility_rules" {
        return None;
    }
    let state = state_dir.to_path_buf();
    let args_owned = args.clone();
    Some(
        tokio::task::spawn_blocking(move || call_rules(&args_owned, &state))
            .await
            .unwrap_or_else(|e| tool_err(format!("rules task failed: {e}"))),
    )
}

fn call_rules(args: &Value, state_dir: &Path) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("rules_list");
    let platform = args
        .get("platform")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let apply = args.get("apply").and_then(Value::as_bool).unwrap_or(false);
    let acp = args.get("acp").and_then(Value::as_bool).unwrap_or(false);
    match action {
        "rules_list" => rules_list(state_dir),
        "rules_check" => rules_check(state_dir),
        "rules_audit" => rules_audit(state_dir),
        "rules_install" => rules_mutate(state_dir, platform, project.as_deref(), apply, false),
        "rules_remove" => rules_mutate(state_dir, platform, project.as_deref(), apply, true),
        "hooks_check" => hooks_action(platform, project.as_deref(), state_dir, "check", apply),
        "hooks_install" => hooks_action(platform, project.as_deref(), state_dir, "install", apply),
        "hooks_remove" => hooks_action(platform, project.as_deref(), state_dir, "remove", apply),
        "hooks_audit" => hooks_mcp_audit(project.as_deref()),
        "mcp_check" => mcp_action(platform, project.as_deref(), "check", acp, apply),
        "mcp_install" => mcp_action(platform, project.as_deref(), "install", acp, apply),
        "mcp_remove" => mcp_action(platform, project.as_deref(), "remove", acp, apply),
        "harness_list" => harness_list(state_dir),
        "harness_select" => harness_action(state_dir, args, apply, true),
        "harness_sync_models" => harness_action(state_dir, args, apply, false),
        other => tool_err(format!("unknown action '{other}'")),
    }
}

fn rules_list(state_dir: &Path) -> Value {
    let plats = match cli_kit::load_platforms(state_dir) {
        Ok(p) => p,
        Err(e) => return tool_err(e),
    };
    let rows: Vec<Value> = plats
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "detected": cli_kit::is_detected(p),
                "target": p.target,
                "format": p.format,
            })
        })
        .collect();
    tool_ok(serde_json::to_string(&json!({"platforms": rows})).unwrap_or_default())
}

fn rules_check(state_dir: &Path) -> Value {
    match cli_kit::drift_check(state_dir) {
        Ok((checked, stale)) => tool_ok(
            serde_json::to_string(&json!({
                "checked": checked,
                "stale": stale,
                "clean": stale.is_empty(),
            }))
            .unwrap_or_default(),
        ),
        Err(e) => tool_err(e),
    }
}

fn rules_audit(state_dir: &Path) -> Value {
    match crate::rules_audit::audit_rules(state_dir, &Default::default()) {
        Ok(report) => match serde_json::to_value(&report) {
            Ok(v) => tool_ok(v.to_string()),
            Err(e) => tool_err(format!("audit serialization failed: {e}")),
        },
        Err(e) => tool_err(e),
    }
}

fn rules_mutate(
    state_dir: &Path,
    platform: Option<&str>,
    project: Option<&Path>,
    apply: bool,
    remove: bool,
) -> Value {
    let plats = match cli_kit::load_platforms(state_dir) {
        Ok(p) => p,
        Err(e) => return tool_err(e),
    };
    let ids: Vec<String> = platform.map(|p| vec![p.to_string()]).unwrap_or_default();
    let selected = match cli_kit::select_platforms(plats, &ids, false) {
        Ok(s) => s,
        Err(e) => return tool_err(e),
    };
    let cfg = cli_kit::load_config_json(state_dir);
    let (level, rounds, send_backs) = cli_kit::saved_rules_choice(state_dir);
    let text = match cli_kit::render_rules_for(state_dir, level, rounds, send_backs) {
        Ok(t) => t,
        Err(e) => return tool_err(e),
    };
    let backup_dir = crate::cli_rules::rule_backup_dir(state_dir);
    let mut results = Vec::new();
    for p in &selected {
        let Some((target, fmt)) = cli_kit::rule_target(p, project) else {
            continue;
        };
        let mut row = json!({
            "platform": p.id,
            "path": target.display().to_string(),
        });
        let outcome = if remove {
            crate::rules::remove_target_with_backup_dir(&target, !apply, Some(&backup_dir))
        } else {
            let Some((role, expected_text)) =
                cli_kit::rules_text_for_platform(p, &text, &cfg, &[], &[])
            else {
                continue;
            };
            row["role"] = json!(role);
            crate::rules::write_target_with_backup_dir(
                &target,
                expected_text,
                &fmt,
                !apply,
                Some(&backup_dir),
            )
        };
        match outcome {
            Ok(res) => row["action"] = json!(res.action),
            Err(e) => {
                row["action"] = json!("error");
                row["error"] = json!(e);
            }
        }
        results.push(row);
    }
    tool_ok(
        serde_json::to_string(&json!({"dry_run": !apply, "results": results})).unwrap_or_default(),
    )
}

fn hooks_action(
    platform: Option<&str>,
    project: Option<&Path>,
    state_dir: &Path,
    act: &str,
    apply: bool,
) -> Value {
    let dry_run = act == "check" || !apply;
    if platform.is_some_and(|raw| raw.trim().eq_ignore_ascii_case("git")) {
        return match crate::hooks::git_hook::run_git_hook_action(
            project, None, state_dir, act, dry_run,
        ) {
            Ok(res) => tool_ok(
                serde_json::to_string(&json!({
                    "ok": act != "check" || res["status"].as_str() == Some("ok"),
                    "action": act,
                    "dry_run": dry_run,
                    "results": [res],
                }))
                .unwrap_or_default(),
            ),
            Err(e) => tool_err(e),
        };
    }
    let (selected, selected_profiles): (Vec<HookPlatform>, Vec<SubagentProfilePlatform>) =
        match platform {
            Some(raw) if raw.trim().eq_ignore_ascii_case("opencode") => {
                (Vec::new(), vec![SubagentProfilePlatform::Opencode])
            }
            Some(raw) => match HookPlatform::parse(raw) {
                Some(p) => (
                    vec![p],
                    SubagentProfilePlatform::parse(raw).into_iter().collect(),
                ),
                None => {
                    return tool_err(format!(
                    "unknown hook platform '{raw}' (expected claude|antigravity|cursor|gemini|opencode|generic|git)"
                ))
                }
            },
            None => (
                HookPlatform::all()
                    .iter()
                    .copied()
                    .filter(|p| p.is_detected())
                    .collect(),
                SubagentProfilePlatform::all()
                    .iter()
                    .copied()
                    .filter(|p| p.is_detected(None))
                    .collect(),
            ),
        };
    let mut results = Vec::new();
    let mut ok = true;
    for p in selected {
        let target = p.target_for(project);
        match run_platform_action(p, &target, act, dry_run) {
            Ok(res) => {
                if act == "check" && res["status"].as_str() != Some("ok") {
                    ok = false;
                }
                results.push(res);
            }
            Err(e) => {
                ok = false;
                results.push(json!({
                    "platform": p.id(),
                    "path": target.display().to_string(),
                    "status": "error",
                    "error": e,
                }));
            }
        }
    }
    for sp in selected_profiles {
        let agents_dir = sp.agents_dir(project, None);
        match run_subagent_profiles_action(sp, &agents_dir, act, dry_run) {
            Ok(items) => {
                for item in items {
                    if act == "check"
                        && !matches!(item["status"].as_str(), Some("ok" | "preserved_user_file"))
                    {
                        ok = false;
                    }
                    results.push(item);
                }
            }
            Err(e) => {
                ok = false;
                results.push(json!({
                    "kind": "subagent_profile",
                    "platform": sp.id(),
                    "path": agents_dir.display().to_string(),
                    "status": "error",
                    "error": e,
                }));
            }
        }
    }
    tool_ok(
        serde_json::to_string(&json!({
            "ok": ok,
            "action": act,
            "dry_run": dry_run,
            "results": results,
        }))
        .unwrap_or_default(),
    )
}

fn hooks_mcp_audit(project: Option<&Path>) -> Value {
    let home = runtime::expand_home("~");
    let cursor_cli = runtime::which("cursor-agent").is_some() || runtime::which("cursor").is_some();
    let rep = crate::hooks::audit::audit_hooks_and_mcp(&home, project, cursor_cli);
    match serde_json::to_value(&rep) {
        Ok(v) => tool_ok(v.to_string()),
        Err(e) => tool_err(format!("hooks audit serialization failed: {e}")),
    }
}

fn mcp_action(
    platform: Option<&str>,
    project: Option<&Path>,
    act: &str,
    acp: bool,
    apply: bool,
) -> Value {
    let home = runtime::expand_home("~");
    let selected: Vec<McpClientPlatform> = match platform {
        Some(raw) => match McpClientPlatform::parse(raw) {
            Some(p) => vec![p],
            None => return tool_err(format!("unknown MCP client platform '{raw}'")),
        },
        None => McpClientPlatform::all()
            .iter()
            .copied()
            .filter(|p| project.is_some() || p.is_detected(&home))
            .collect(),
    };
    let dry_run = act == "check" || !apply;
    let mut results = Vec::new();
    let mut ok = true;
    for p in selected {
        match run_mcp_client_action(p, &home, project, act, acp, dry_run) {
            Ok(res) => {
                if act == "check" && res["status"].as_str() != Some("ok") {
                    ok = false;
                }
                results.push(res);
            }
            Err(e) => {
                ok = false;
                results.push(json!({"platform": p.id(), "status": "error", "error": e}));
            }
        }
    }
    tool_ok(
        serde_json::to_string(&json!({
            "ok": ok,
            "action": act,
            "dry_run": dry_run,
            "results": results,
        }))
        .unwrap_or_default(),
    )
}

fn harness_list(state_dir: &Path) -> Value {
    let detected = crate::harness::detect_all(state_dir);
    let rows: Vec<Value> = detected
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "installed": d.installed,
                "binary": d.binary.as_ref().map(|b| b.display().to_string()),
            })
        })
        .collect();
    tool_ok(serde_json::to_string(&json!({"harnesses": rows})).unwrap_or_default())
}

fn harness_action(state_dir: &Path, args: &Value, apply: bool, save: bool) -> Value {
    let cfg = cli_kit::load_config_json(state_dir);
    let hid = args
        .get("harness")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (!save)
                .then(|| cfg.pointer("/harness/id").and_then(Value::as_str))
                .flatten()
        });
    let Some(hid) = hid else {
        return tool_err("harness argument is required".to_string());
    };
    let entries = match crate::harness::load_harnesses(state_dir) {
        Ok(e) => e,
        Err(e) => return tool_err(e),
    };
    let Some(entry) = entries.iter().find(|e| e.id == hid) else {
        return tool_err(format!("unknown harness '{hid}'"));
    };
    let dry_run = !apply;
    match crate::harness::wire::sync_harness_config(entry, &cfg, dry_run) {
        Ok(res) => {
            let mut out = json!({
                "dry_run": dry_run,
                "harness": entry.id,
                "action": res.action,
                "path": res.path.display().to_string(),
                "backup": res.backup.map(|b| b.display().to_string()),
            });
            if save && apply {
                let mut next = cfg;
                if let Some(obj) = next.as_object_mut() {
                    obj.insert(
                        "harness".into(),
                        json!({"id": entry.id, "config_path": entry.config_path}),
                    );
                    crate::schema::stamp_config_schema_version(&mut next);
                    let _ = crate::version::backup_config(state_dir);
                    let path = state_dir.join("config.json");
                    let rendered = format!(
                        "{}\n",
                        serde_json::to_string_pretty(&next).unwrap_or_default()
                    );
                    out["saved"] =
                        json!(crate::kit::atomic_write(&path, rendered.as_bytes(), None).is_ok());
                }
            }
            tool_ok(out.to_string())
        }
        Err(e) => tool_err(e),
    }
}
