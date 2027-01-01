// gateway/src/node_control_ops.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authenticated, HMAC-signature-guarded `/control/models` and `/control/system`
//! handlers for `locaility-node` (model inventory, unused-model prune/remove,
//! and sanitized worker `locaility-node` service + `doctor` diagnostics).

use std::collections::BTreeSet;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::control::config_diff::validate_candidate_config;
use crate::control::locks::ExecutionLock;
use crate::control::staged::{backup_and_write_config, remove_models_from_value};
use crate::control::{execution_locked_response, parse_json_object, resolve_dry_run};
use crate::error::GatewayError;
use crate::finder::actions::{load_state_config, normalized_models_map, pending_rows};
use crate::finder::hf::{is_model_downloaded, load_catalog, model_caps};
use crate::finder::prune::{parse_models_cleanup_config, plan_prune, query_model_usage};
use crate::node::NodeState;
use crate::node_control::{auth_and_read, compute_worker_locks, read_config_json, scrubbed_reply};
use crate::service::{execute_service_json, ServiceJsonReq};

async fn loaded_model_locks(state: &NodeState, targets: &BTreeSet<String>) -> Vec<ExecutionLock> {
    let mut blocking: Vec<ExecutionLock> = compute_worker_locks(state)
        .await
        .into_iter()
        .filter(|l| {
            l.scope == "model"
                && l.target
                    .as_ref()
                    .is_some_and(|t| targets.contains(t.as_str()))
        })
        .collect();
    let assignments = state.rt.lock().await.assignments().await;
    for (slot_name, model_name) in assignments {
        if targets.contains(&model_name)
            && !blocking
                .iter()
                .any(|l| l.scope == "model" && l.target.as_deref() == Some(model_name.as_str()))
        {
            blocking.push(ExecutionLock {
                scope: "model".into(),
                target: Some(model_name.clone()),
                reason: format!(
                    "model '{model_name}' is currently loaded in worker slot '{slot_name}'"
                ),
                running: 0,
                queued: 0,
                holds: 1,
            });
        }
    }
    blocking
}

pub(crate) async fn control_get_models(
    State(state): State<NodeState>,
    req: Request<Body>,
) -> Response {
    let (query, _) = match auth_and_read(&state, req, "/control/models", false).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let view = query
        .as_deref()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("view=")))
        .unwrap_or("inventory")
        .to_string();
    if !matches!(view.as_str(), "inventory" | "prune") {
        return GatewayError::invalid_request(format!(
            "unknown models view '{view}' (expected 'inventory' or 'prune')"
        ))
        .into_response();
    }
    let state_dir = state.state_dir.clone();
    let assignments = state.rt.lock().await.assignments().await;
    let payload = tokio::task::spawn_blocking(move || {
        let cfg = load_state_config(&state_dir);
        if view == "prune" {
            let cc = parse_models_cleanup_config(&cfg);
            let now_s = crate::monitor::now_epoch();
            let usage = query_model_usage(&state_dir, cc.window_days, now_s);
            let report = plan_prune(&cfg, &usage, Some(cc.window_days), None);
            return json!({ "view": "prune", "report": report });
        }
        let models: Vec<Value> = normalized_models_map(&cfg)
            .into_iter()
            .map(|(name, spec)| {
                let caps: Vec<String> = model_caps(&spec).into_iter().collect();
                let slot = assignments
                    .iter()
                    .find_map(|(s, m)| (m == &name).then(|| s.clone()));
                json!({
                    "name": name,
                    "source": spec.get("source"),
                    "memory_gib": spec.get("memory_gib"),
                    "downloaded": is_model_downloaded(&spec),
                    "capabilities": caps,
                    "loaded": slot.is_some(),
                    "slot": slot,
                })
            })
            .collect();
        let pending = pending_rows(&state_dir).unwrap_or_default();
        let caps = load_catalog(&state_dir).map(|(c, _)| c).unwrap_or_default();
        json!({ "view": "inventory", "models": models, "pending": pending, "caps": caps })
    })
    .await;
    match payload {
        Ok(val) => scrubbed_reply(&state, StatusCode::OK, val),
        Err(e) => {
            GatewayError::internal(format!("worker models query failed: {e}")).into_response()
        }
    }
}

pub(crate) async fn control_post_models(
    State(state): State<NodeState>,
    req: Request<Body>,
) -> Response {
    let (_, body) = match auth_and_read(&state, req, "/control/models", true).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let req_json = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let action = req_json
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    match action {
        "prune_plan" | "prune" => {
            let dry_run = action == "prune_plan" || resolve_dry_run(&req_json);
            let state_dir = state.state_dir.clone();
            let win = req_json.get("window_days").and_then(Value::as_u64);
            let min_req = req_json.get("min_requests").and_then(Value::as_u64);
            let rep = match tokio::task::spawn_blocking(move || {
                let cfg = load_state_config(&state_dir);
                let cc = parse_models_cleanup_config(&cfg);
                let eff_win = win.unwrap_or(cc.window_days);
                let usage = query_model_usage(&state_dir, eff_win, crate::monitor::now_epoch());
                plan_prune(&cfg, &usage, Some(eff_win), min_req)
            })
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    return GatewayError::internal(format!("prune plan failed: {e}"))
                        .into_response()
                }
            };
            let targets: BTreeSet<String> = rep
                .candidates
                .iter()
                .filter(|c| c.removable)
                .map(|c| c.name.clone())
                .collect();
            let blocking = loaded_model_locks(&state, &targets).await;
            if dry_run {
                let target_list: Vec<String> = targets.into_iter().collect();
                return scrubbed_reply(
                    &state,
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "dry_run": true,
                        "action": action,
                        "targets": target_list,
                        "blocking_locks": blocking,
                        "report": rep,
                    }),
                );
            }
            if targets.is_empty() {
                let (rpc_files, rpc_bytes) = if !state.rpc.has_active_session().await {
                    crate::node_rpc::prune_rpc_cache(&state.state_dir).unwrap_or((0, 0))
                } else {
                    (0, 0)
                };
                return scrubbed_reply(
                    &state,
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "applied": true,
                        "removed": [],
                        "rpc_cache_removed_files": rpc_files,
                        "rpc_cache_reclaimed_bytes": rpc_bytes,
                        "report": rep
                    }),
                );
            }
            if !blocking.is_empty() {
                return execution_locked_response(&blocking, None);
            }
            let (rpc_files, rpc_bytes) = if !state.rpc.has_active_session().await {
                crate::node_rpc::prune_rpc_cache(&state.state_dir).unwrap_or((0, 0))
            } else {
                (0, 0)
            };
            let mut cfg = match read_config_json(&state.config_path) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            if let Err(e) = remove_models_from_value(&mut cfg, &targets) {
                return GatewayError::invalid_request(e).into_response();
            }
            let parsed = match validate_candidate_config(&cfg) {
                Ok(c) => c,
                Err(e) => return GatewayError::invalid_request(e).into_response(),
            };
            if let Err(e) = backup_and_write_config(&state.config_path, &state.state_dir, cfg) {
                return GatewayError::internal(e).into_response();
            }
            state.rt.lock().await.cfg = parsed;
            let removed_list: Vec<String> = targets.into_iter().collect();
            scrubbed_reply(
                &state,
                StatusCode::OK,
                json!({
                    "ok": true,
                    "applied": true,
                    "removed": removed_list,
                    "rpc_cache_removed_files": rpc_files,
                    "rpc_cache_reclaimed_bytes": rpc_bytes,
                    "report": rep,
                }),
            )
        }
        "remove" => {
            let dry_run = resolve_dry_run(&req_json);
            let mut targets: BTreeSet<String> = req_json
                .get("models")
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
            if let Some(single) = req_json
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                targets.insert(single.to_string());
            }
            if targets.is_empty() {
                return GatewayError::invalid_request(
                    "specify 'name' or a non-empty 'models' array",
                )
                .into_response();
            }
            let blocking = loaded_model_locks(&state, &targets).await;
            let names: Vec<String> = targets.iter().cloned().collect();
            if dry_run {
                return scrubbed_reply(
                    &state,
                    StatusCode::OK,
                    json!({ "dry_run": true, "models": names, "blocking_locks": blocking }),
                );
            }
            if !blocking.is_empty() {
                return execution_locked_response(&blocking, None);
            }
            let mut cfg = match read_config_json(&state.config_path) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            if let Err(e) = remove_models_from_value(&mut cfg, &targets) {
                return GatewayError::invalid_request(e).into_response();
            }
            let parsed = match validate_candidate_config(&cfg) {
                Ok(c) => c,
                Err(e) => return GatewayError::invalid_request(e).into_response(),
            };
            if let Err(e) = backup_and_write_config(&state.config_path, &state.state_dir, cfg) {
                return GatewayError::internal(e).into_response();
            }
            state.rt.lock().await.cfg = parsed;
            scrubbed_reply(
                &state,
                StatusCode::OK,
                json!({ "ok": true, "applied": true, "removed": names }),
            )
        }
        other => GatewayError::invalid_request(format!(
            "unsupported worker models action '{other}' (expected 'prune', 'prune_plan', or 'remove')"
        ))
        .into_response(),
    }
}

pub(crate) fn normalize_worker_services_result(scope: &str, res: Result<Value, String>) -> Value {
    res.unwrap_or_else(|e| json!({ "scope": scope, "units": [], "error": e }))
}

pub(crate) async fn control_get_system(
    State(state): State<NodeState>,
    req: Request<Body>,
) -> Response {
    let (query, _) = match auth_and_read(&state, req, "/control/system", false).await {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let scope = if query
        .as_deref()
        .is_some_and(|q| q.split('&').any(|kv| kv == "scope=system"))
    {
        "system"
    } else {
        "user"
    };
    let state_dir = state.state_dir.clone();
    let payload = tokio::task::spawn_blocking(move || {
        let services = normalize_worker_services_result(
            scope,
            execute_service_json(
                &ServiceJsonReq {
                    action: "status",
                    target: "node",
                    scope,
                    port: None,
                    advertise_host: None,
                    allow_downloads: false,
                    enable_linger: false,
                    dry_run: true,
                },
                &state_dir,
            ),
        );
        let checks = crate::doctor::collect(&state_dir);
        let doctor = json!({
            "status": crate::doctor::overall(&checks),
            "checks": checks.iter().map(|c| json!({
                "id": c.id,
                "status": c.status,
                "detail": c.detail,
            })).collect::<Vec<_>>(),
        });
        json!({
            "scope": "worker",
            "services": services,
            "doctor": doctor,
        })
    })
    .await;
    match payload {
        Ok(val) => scrubbed_reply(&state, StatusCode::OK, val),
        Err(e) => {
            GatewayError::internal(format!("worker system probe failed: {e}")).into_response()
        }
    }
}

pub(crate) async fn control_get_db(State(state): State<NodeState>, req: Request<Body>) -> Response {
    if let Err(resp) = auth_and_read(&state, req, "/control/db", false).await {
        return resp;
    }
    let state_dir = state.state_dir.clone();
    let res = tokio::task::spawn_blocking(move || crate::db_ops::inspect_status(&state_dir)).await;
    match res {
        Ok(Ok(status)) => scrubbed_reply(
            &state,
            StatusCode::OK,
            json!({ "scope": "worker", "status": status }),
        ),
        Ok(Err(e)) => scrubbed_reply(
            &state,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": { "code": "internal_error", "type": "gateway", "message": e } }),
        ),
        Err(e) => scrubbed_reply(
            &state,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": { "code": "internal_error", "type": "gateway", "message": format!("worker db inspect failed: {e}") } }),
        ),
    }
}

pub(crate) async fn control_post_db(
    State(state): State<NodeState>,
    req: Request<Body>,
) -> Response {
    let (_, body) = match auth_and_read(&state, req, "/control/db", true).await {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let req_json = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Some(action) = req_json
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
    else {
        return GatewayError::invalid_request("missing 'action' field").into_response();
    };
    if !matches!(action, "backup" | "compact" | "reset") {
        return GatewayError::invalid_request(format!(
            "unsupported worker db action '{action}' (expected 'backup', 'compact', or 'reset')"
        ))
        .into_response();
    }
    let dry_run = if matches!(action, "backup" | "compact")
        && req_json.get("dry_run").is_none()
        && req_json.get("apply").is_none()
    {
        false
    } else {
        resolve_dry_run(&req_json)
    };
    let locks = compute_worker_locks(&state).await;
    if dry_run {
        return scrubbed_reply(
            &state,
            StatusCode::OK,
            json!({
                "ok": true,
                "dry_run": true,
                "scope": "worker",
                "action": action,
                "blocking_locks": locks,
            }),
        );
    }
    if action == "reset" && !locks.is_empty() {
        return execution_locked_response(&locks, None);
    }
    if action == "reset" {
        state.rt.lock().await.down();
        state.energy.clear_ups_gate();
    }

    let state_dir = state.state_dir.clone();
    let cfg_path = state.config_path.clone();
    let act_owned = action.to_string();
    let backup_flag = req_json
        .get("backup")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let seed_priors = req_json
        .get("seed_priors")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let include_queue = req_json
        .get("include_queue")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let outcome = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let cfg = crate::config::Config::load(&cfg_path).unwrap_or_default();
        match act_owned.as_str() {
            "backup" => {
                let receipt = crate::db_ops::backup_databases(&state_dir, None)?;
                Ok(json!({ "ok": true, "applied": true, "action": "backup", "receipt": receipt }))
            }
            "compact" => {
                let status = crate::db_ops::compact_databases(&state_dir, &cfg.storage, None)?;
                Ok(json!({ "ok": true, "applied": true, "action": "compact", "status": status }))
            }
            "reset" => {
                let opts = crate::db_ops::DbResetOptions {
                    backup: backup_flag,
                    seed_priors,
                    include_queue,
                };
                let report = crate::db_ops::reset_databases(&state_dir, &opts, Some(&cfg), None)?;
                Ok(json!({ "ok": true, "applied": true, "action": "reset", "report": report }))
            }
            _ => unreachable!(),
        }
    })
    .await;

    match outcome {
        Ok(Ok(val)) => scrubbed_reply(&state, StatusCode::OK, val),
        Ok(Err(e)) => scrubbed_reply(
            &state,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": { "code": "internal_error", "type": "gateway", "message": e } }),
        ),
        Err(e) => scrubbed_reply(
            &state,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": { "code": "internal_error", "type": "gateway", "message": format!("worker db action failed: {e}") } }),
        ),
    }
}
