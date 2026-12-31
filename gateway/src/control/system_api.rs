// gateway/src/control/system_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `GET` and `POST /admin/control/system` handlers for host rules, lifecycle
//! hooks, harnesses, background services, and deterministic doctor checks.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::admin;
use crate::cli_kit;
use crate::control::locks::{compute_locks, matching_locks, LockScope};
use crate::control::staged::backup_and_write_config;
use crate::control::{
    config_and_state_dir_for, execution_locked_response, host_forbidden_response,
    is_host_privilege_allowed, parse_json_object, resolve_dry_run, scrub_home_paths, state_dir_for,
};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::events::GATEWAY_RELOADED;
use crate::harness::mcp_clients::{run_mcp_client_action, target_path, McpClientPlatform};
use crate::hooks::audit::audit_hooks_and_mcp;
use crate::hooks::install::{run_platform_action, HookPlatform};
use crate::runtime;
use crate::service::{execute_service_json, ServiceJsonReq};
use crate::state::AppState;

fn str_field(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn collect_system_snapshot(state_dir: &Path) -> Value {
    let cfg = cli_kit::load_config_json(state_dir);

    let platforms = match cli_kit::load_platforms(state_dir) {
        Ok(plats) => plats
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
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    let drift = match cli_kit::drift_check(state_dir) {
        Ok((checked, stale)) => json!({
            "checked": checked,
            "stale": stale,
            "clean": stale.is_empty(),
        }),
        Err(e) => json!({ "error": e }),
    };

    let mut hook_rows = Vec::new();
    for p in HookPlatform::all().iter().copied() {
        let detected = p.is_detected();
        let target = p.default_target();
        let status = if detected {
            run_platform_action(p, &target, "check", true)
                .unwrap_or_else(|e| json!({ "platform": p.id(), "status": "error", "error": e }))
        } else {
            json!({
                "platform": p.id(),
                "path": target.display().to_string(),
                "status": "not_detected",
            })
        };
        hook_rows.push(json!({
            "platform": p.id(),
            "detected": detected,
            "check": status,
        }));
    }

    let home = runtime::expand_home("~");
    let mut mcp_rows = Vec::new();
    for p in McpClientPlatform::all().iter().copied() {
        let detected = p.is_detected(&home);
        let status = if detected {
            run_mcp_client_action(p, &home, None, "check", false, true)
                .unwrap_or_else(|e| json!({ "platform": p.id(), "status": "error", "error": e }))
        } else {
            let (target, _) = target_path(p, &home, None);
            json!({
                "platform": p.id(),
                "path": target.display().to_string(),
                "status": "not_detected",
            })
        };
        mcp_rows.push(json!({
            "platform": p.id(),
            "detected": detected,
            "check": status,
        }));
    }
    let cursor_cli = runtime::which("cursor-agent").is_some() || runtime::which("cursor").is_some();
    let hooks_mcp_audit =
        serde_json::to_value(audit_hooks_and_mcp(&home, None, cursor_cli)).unwrap_or_default();

    let harnesses: Vec<Value> = crate::harness::detect_all(state_dir)
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "installed": d.installed,
                "binary": d.binary.as_ref().map(|b| b.display().to_string()),
            })
        })
        .collect();
    let active_harness = cfg.pointer("/harness/id").cloned().unwrap_or(Value::Null);

    let services = execute_service_json(
        &ServiceJsonReq {
            action: "status",
            target: "all",
            scope: "user",
            port: None,
            advertise_host: None,
            allow_downloads: false,
            enable_linger: false,
            dry_run: true,
        },
        state_dir,
    )
    .unwrap_or_else(|e| json!({ "error": e }));

    let checks = crate::doctor::collect(state_dir);
    let doctor = json!({
        "status": crate::doctor::overall(&checks),
        "checks": checks.iter().map(|c| json!({
            "id": c.id,
            "status": c.status,
            "detail": c.detail,
        })).collect::<Vec<_>>(),
    });

    json!({
        "rules": {
            "platforms": platforms,
            "drift": drift,
        },
        "hooks": hook_rows,
        "mcp_clients": mcp_rows,
        "hooks_mcp_audit": hooks_mcp_audit,
        "harnesses": {
            "active": active_harness,
            "detected": harnesses,
        },
        "services": services,
        "doctor": doctor,
    })
}

pub async fn get_system(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "host system inspection requires a valid admin token or a loopback client",
        );
    }
    let state_dir = match state_dir_for(&state) {
        Ok(dir) => dir,
        Err(resp) => return resp,
    };
    match tokio::task::spawn_blocking(move || collect_system_snapshot(&state_dir)).await {
        Ok(mut snap) => {
            scrub_home_paths(&mut snap);
            json_response(StatusCode::OK, &snap)
        }
        Err(e) => GatewayError::internal(format!("system snapshot failed: {e}")).into_response(),
    }
}

fn exec_rules_mutate(
    state_dir: &Path,
    platform: Option<&str>,
    project: Option<&Path>,
    dry_run: bool,
    remove: bool,
) -> Result<Value, String> {
    let plats = cli_kit::load_platforms(state_dir)?;
    let ids: Vec<String> = platform.map(|p| vec![p.to_string()]).unwrap_or_default();
    let selected = cli_kit::select_platforms(plats, &ids, false)?;
    let cfg = cli_kit::load_config_json(state_dir);
    let (level, rounds, send_backs) = cli_kit::saved_rules_choice(state_dir);
    let text = cli_kit::render_rules_for(state_dir, level, rounds, send_backs)?;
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
            crate::rules::remove_target_with_backup_dir(&target, dry_run, Some(&backup_dir))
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
                dry_run,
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
    Ok(json!({ "dry_run": dry_run, "results": results }))
}

fn exec_hooks_mutate(platform: Option<&str>, act: &str, dry_run: bool) -> Result<Value, String> {
    let selected: Vec<HookPlatform> = match platform {
        Some(raw) => match HookPlatform::parse(raw) {
            Some(p) => vec![p],
            None => {
                return Err(format!(
                "unknown hook platform '{raw}' (expected claude|antigravity|cursor|gemini|generic)"
            ))
            }
        },
        None => HookPlatform::all()
            .iter()
            .copied()
            .filter(|p| p.is_detected())
            .collect(),
    };
    let eff_dry_run = act == "check" || dry_run;
    let mut results = Vec::new();
    let mut ok = true;
    for p in selected {
        let target = p.default_target();
        match run_platform_action(p, &target, act, eff_dry_run) {
            Ok(res) => results.push(res),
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
    Ok(json!({
        "ok": ok,
        "action": act,
        "dry_run": eff_dry_run,
        "results": results,
    }))
}

fn exec_mcp_mutate(
    platform: Option<&str>,
    project: Option<&Path>,
    act: &str,
    acp: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let home = runtime::expand_home("~");
    let selected: Vec<McpClientPlatform> = match platform {
        Some(raw) => match McpClientPlatform::parse(raw) {
            Some(p) => vec![p],
            None => {
                return Err(format!(
                    "unknown MCP client platform '{raw}' (expected antigravity|claude|cursor|gemini|codex|opencode|copilot)"
                ))
            }
        },
        None => McpClientPlatform::all()
            .iter()
            .copied()
            .filter(|p| project.is_some() || p.is_detected(&home))
            .collect(),
    };
    let eff_dry_run = act == "check" || dry_run;
    let mut results = Vec::new();
    let mut ok = true;
    for p in selected {
        match run_mcp_client_action(p, &home, project, act, acp, eff_dry_run) {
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
                    "status": "error",
                    "error": e,
                }));
            }
        }
    }
    Ok(json!({
        "ok": ok,
        "action": act,
        "acp": acp,
        "dry_run": eff_dry_run,
        "results": results,
    }))
}

fn exec_harness_action(
    cfg_path: &Path,
    state_dir: &Path,
    harness_id: Option<&str>,
    dry_run: bool,
    save_selection: bool,
) -> Result<(Value, bool), String> {
    let cfg = cli_kit::load_config_json(state_dir);
    let hid = harness_id.or_else(|| {
        (!save_selection)
            .then(|| cfg.pointer("/harness/id").and_then(Value::as_str))
            .flatten()
    });
    let Some(hid) = hid else {
        return Err("'harness' argument is required".to_string());
    };
    let entries = crate::harness::load_harnesses(state_dir)?;
    let Some(entry) = entries.iter().find(|e| e.id == hid) else {
        return Err(format!("unknown harness '{hid}'"));
    };
    let res = crate::harness::wire::sync_harness_config(entry, &cfg, dry_run)?;
    let mut out = json!({
        "dry_run": dry_run,
        "harness": entry.id,
        "action": res.action,
        "path": res.path.display().to_string(),
        "backup": res.backup.map(|b| b.display().to_string()),
    });
    let mut wrote_cfg = false;
    if save_selection && !dry_run {
        let mut next = cfg;
        if let Some(obj) = next.as_object_mut() {
            obj.insert(
                "harness".into(),
                json!({ "id": entry.id, "config_path": entry.config_path }),
            );
        }
        backup_and_write_config(cfg_path, state_dir, next)?;
        wrote_cfg = true;
        out["saved"] = json!(true);
    }
    Ok((out, wrote_cfg))
}

pub async fn post_system(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "host system mutations require a valid admin token or a loopback client",
        );
    }
    let (cfg_path, state_dir) = match config_and_state_dir_for(&state) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let req = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Some(action) = req.get("action").and_then(Value::as_str).map(str::trim) else {
        return GatewayError::invalid_request("missing 'action' field").into_response();
    };
    let dry_run = resolve_dry_run(&req);

    if action == "service" {
        let svc_act = str_field(&req, "service_action").unwrap_or_else(|| "status".to_string());
        let target = str_field(&req, "target").unwrap_or_else(|| "gateway".to_string());
        let scope = str_field(&req, "scope").unwrap_or_else(|| "user".to_string());
        let eff_dry_run = if svc_act == "status" { false } else { dry_run };

        if !eff_dry_run
            && matches!(svc_act.as_str(), "restart" | "remove")
            && matches!(target.as_str(), "gateway" | "all" | "")
        {
            let active_locks = compute_locks(&state).await;
            let blocking_locks: Vec<_> = matching_locks(&[LockScope::Global], &active_locks)
                .into_iter()
                .cloned()
                .collect();
            if !blocking_locks.is_empty() {
                return execution_locked_response(&blocking_locks, None);
            }
        }

        let port = match req.get("port").and_then(Value::as_u64) {
            None => None,
            Some(p) => match u16::try_from(p) {
                Ok(v) => Some(v),
                Err(_) => {
                    return GatewayError::invalid_request(format!(
                        "port must be between 0 and 65535, got {p}"
                    ))
                    .into_response()
                }
            },
        };
        let adv = str_field(&req, "advertise_host");
        let allow_dl = req
            .get("allow_downloads")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let linger = req
            .get("enable_linger")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let res = tokio::task::spawn_blocking(move || {
            execute_service_json(
                &ServiceJsonReq {
                    action: &svc_act,
                    target: &target,
                    scope: &scope,
                    port,
                    advertise_host: adv.as_deref(),
                    allow_downloads: allow_dl,
                    enable_linger: linger,
                    dry_run: eff_dry_run,
                },
                &state_dir,
            )
        })
        .await;

        return match res {
            Ok(Ok(mut val)) => {
                scrub_home_paths(&mut val);
                json_response(StatusCode::OK, &val)
            }
            Ok(Err(e)) => GatewayError::invalid_request(e).into_response(),
            Err(e) => GatewayError::internal(format!("service task failed: {e}")).into_response(),
        };
    }

    let platform = str_field(&req, "platform");
    let project = str_field(&req, "project").map(PathBuf::from);
    let harness_id = str_field(&req, "harness");
    let acp = req.get("acp").and_then(Value::as_bool).unwrap_or(false);
    let act_owned = action.to_string();

    let blocking_res = tokio::task::spawn_blocking(move || -> Result<(Value, bool), String> {
        match act_owned.as_str() {
            "rules_install" => exec_rules_mutate(
                &state_dir,
                platform.as_deref(),
                project.as_deref(),
                dry_run,
                false,
            )
            .map(|v| (v, false)),
            "rules_remove" => exec_rules_mutate(
                &state_dir,
                platform.as_deref(),
                project.as_deref(),
                dry_run,
                true,
            )
            .map(|v| (v, false)),
            "rules_audit" => {
                let rep = crate::rules_audit::audit_rules(&state_dir, &Default::default())?;
                let v = serde_json::to_value(&rep)
                    .map_err(|e| format!("audit serialization failed: {e}"))?;
                Ok((v, false))
            }
            "hooks_check" => {
                exec_hooks_mutate(platform.as_deref(), "check", true).map(|v| (v, false))
            }
            "hooks_install" => {
                exec_hooks_mutate(platform.as_deref(), "install", dry_run).map(|v| (v, false))
            }
            "hooks_remove" => {
                exec_hooks_mutate(platform.as_deref(), "remove", dry_run).map(|v| (v, false))
            }
            "hooks_audit" => {
                let home = runtime::expand_home("~");
                let cursor_cli =
                    runtime::which("cursor-agent").is_some() || runtime::which("cursor").is_some();
                let rep = audit_hooks_and_mcp(&home, project.as_deref(), cursor_cli);
                let v = serde_json::to_value(&rep)
                    .map_err(|e| format!("hooks audit serialization failed: {e}"))?;
                Ok((v, false))
            }
            "mcp_check" => exec_mcp_mutate(
                platform.as_deref(),
                project.as_deref(),
                "check",
                acp,
                true,
            )
            .map(|v| (v, false)),
            "mcp_install" => exec_mcp_mutate(
                platform.as_deref(),
                project.as_deref(),
                "install",
                acp,
                dry_run,
            )
            .map(|v| (v, false)),
            "mcp_remove" => exec_mcp_mutate(
                platform.as_deref(),
                project.as_deref(),
                "remove",
                acp,
                dry_run,
            )
            .map(|v| (v, false)),
            "harness_select" => {
                exec_harness_action(&cfg_path, &state_dir, harness_id.as_deref(), dry_run, true)
            }
            "harness_sync_models" => {
                exec_harness_action(&cfg_path, &state_dir, harness_id.as_deref(), dry_run, false)
            }
            other => Err(format!(
                "unknown system action '{other}' (expected rules_install, rules_remove, rules_audit, hooks_check, hooks_install, hooks_remove, hooks_audit, mcp_check, mcp_install, mcp_remove, harness_select, harness_sync_models, service)"
            )),
        }
    })
    .await;

    match blocking_res {
        Ok(Ok((mut val, wrote_cfg))) => {
            if wrote_cfg {
                if let Ok(reload) = admin::reload_from_disk(&state).await {
                    val["reload"] = reload;
                    state
                        .events
                        .emit(GATEWAY_RELOADED, json!({ "source": "control_system" }));
                }
            }
            scrub_home_paths(&mut val);
            json_response(StatusCode::OK, &val)
        }
        Ok(Err(e)) => GatewayError::invalid_request(e).into_response(),
        Err(e) => GatewayError::internal(format!("system task failed: {e}")).into_response(),
    }
}
