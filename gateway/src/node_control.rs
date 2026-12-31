// gateway/src/node_control.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authenticated, HMAC-signature-guarded `/control/*` endpoints for `locaility-node`.
//!
//! Security invariants:
//! 1. Every endpoint runs bearer authentication (`401`) and HMAC signature
//!    verification (`401`) before evaluating host-privilege gates (`403`) or
//!    parsing candidate configs (`400`).
//! 2. Self-privilege flags (`allow_remote_host_priv`, `allow_downloads`, and
//!    their `node.*` equivalents) can never be mutated over HTTP, even when
//!    the worker was started with `--allow-remote-host-priv`.
//! 3. Responses scrub secrets (`scrub_config_secrets`) and `$HOME` paths.

use std::path::Path;
use std::sync::atomic::Ordering;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::config::Config;
use crate::control::config_diff::{
    apply_config_mutation_delta, build_field_tiers, compute_diff_and_locks, scrub_config_secrets,
    validate_candidate_config, ConfigMutationDelta,
};
use crate::control::host_priv::{
    configs_differ_on_host_privilege, delta_touches_host_privilege, is_host_privilege_config_path,
};
use crate::control::locks::ExecutionLock;
use crate::control::staged::{backup_and_write_config, validate_backup_filename, BACKUP_PREFIX};
use crate::control::{
    execution_locked_response, parse_json_object, resolve_dry_run, scrub_home_paths,
};
use crate::error::{not_found_response, GatewayError};
use crate::finder::actions::{load_state_config, normalized_models_map, pending_rows};
use crate::finder::hf::{is_model_downloaded, load_catalog, model_caps};
use crate::finder::prune::{parse_models_cleanup_config, plan_prune, query_model_usage};
use crate::node::{json_reply, reply, signature_guard, unauthorized, NodeState, MAX_REQUEST_BYTES};
use crate::service::{execute_service_json, ServiceJsonReq};

const SELF_PRIVILEGE_KEYS: [&str; 5] = [
    "node",
    "allow_remote_host_priv",
    "node.allow_remote_host_priv",
    "allow_downloads",
    "node.allow_downloads",
];

const SELF_PRIVILEGE_POINTERS: [&str; 4] = [
    "/allow_remote_host_priv",
    "/allow_downloads",
    "/node/allow_remote_host_priv",
    "/node/allow_downloads",
];

fn node_host_priv_forbidden(detail: &str) -> Response {
    json_reply(
        StatusCode::FORBIDDEN,
        json!({
            "error": {
                "code": "node_host_priv_disabled",
                "type": "gateway",
                "message": detail,
            }
        }),
    )
}

pub(crate) fn config_allow_remote_host_priv(config_path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    val.get("allow_remote_host_priv")
        .and_then(Value::as_bool)
        .or_else(|| {
            val.get("node")
                .and_then(|n| n.get("allow_remote_host_priv"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false)
}

fn read_config_json(path: &Path) -> Result<Value, Response> {
    if !path.is_file() {
        return Ok(json!({"schema_version": 1}));
    }
    let raw = std::fs::read_to_string(path).map_err(|e| {
        GatewayError::internal(format!("cannot read worker config file: {e}")).into_response()
    })?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| {
        GatewayError::invalid_request(format!("worker config file is not valid JSON: {e}"))
            .into_response()
    })?;
    if !val.is_object() {
        return Err(
            GatewayError::invalid_request("worker config root must be a JSON object")
                .into_response(),
        );
    }
    Ok(val)
}

async fn auth_and_read(
    state: &NodeState,
    req: Request<Body>,
    path: &str,
    read_body: bool,
) -> Result<(Option<String>, Bytes), Response> {
    if let Some(resp) = unauthorized(state, req.headers(), path) {
        return Err(resp);
    }
    let method = req.method().as_str().to_string();
    let uri = req.uri().clone();
    let query = uri.query().map(str::to_string);
    let (parts, body) = req.into_parts();
    let body_bytes = if read_body {
        axum::body::to_bytes(body, MAX_REQUEST_BYTES)
            .await
            .map_err(|_| {
                json_reply(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
                )
            })?
    } else {
        Bytes::new()
    };
    if let Some(resp) =
        signature_guard(state, &method, &uri, &parts.headers, &body_bytes, path).await
    {
        return Err(resp);
    }
    Ok((query, body_bytes))
}

pub(crate) async fn compute_worker_locks(state: &NodeState) -> Vec<ExecutionLock> {
    let assignments = {
        let rt = state.rt.lock().await;
        rt.assignments().await
    };
    let download_active = state.download_gate.try_lock().is_err();
    if assignments.is_empty() && !download_active {
        return Vec::new();
    }
    let mut locks = Vec::new();
    let reason = if download_active {
        "worker model download in progress"
    } else {
        "worker slots have loaded or active models"
    };
    locks.push(ExecutionLock {
        scope: "local_host".into(),
        target: None,
        reason: reason.to_string(),
        running: assignments.len(),
        queued: 0,
        holds: usize::from(download_active),
    });
    for (slot_name, model_name) in &assignments {
        locks.push(ExecutionLock {
            scope: "slot".into(),
            target: Some(slot_name.clone()),
            reason: format!("slot '{slot_name}' has model '{model_name}' loaded"),
            running: 1,
            queued: 0,
            holds: 0,
        });
        locks.push(ExecutionLock {
            scope: "model".into(),
            target: Some(model_name.clone()),
            reason: format!("model '{model_name}' is loaded in slot '{slot_name}'"),
            running: 1,
            queued: 0,
            holds: 0,
        });
    }
    locks
}

fn touches_self_privilege_flag(
    old_cfg: &Value,
    next_cfg: &Value,
    delta: Option<&ConfigMutationDelta>,
) -> bool {
    if let Some(d) = delta {
        for raw_key in d.patch.keys() {
            let k = raw_key.trim();
            if SELF_PRIVILEGE_KEYS.contains(&k) || k.starts_with("node.") {
                return true;
            }
        }
    }
    for ptr in SELF_PRIVILEGE_POINTERS {
        if old_cfg.pointer(ptr) != next_cfg.pointer(ptr) {
            return true;
        }
    }
    false
}

fn list_backups(state_dir: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(state_dir) else {
        return Vec::new();
    };
    let mut rows: Vec<(u64, String, u64)> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if validate_backup_filename(&name).is_err() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified_ts = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        rows.push((modified_ts, name, meta.len()));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    rows.truncate(20);
    rows.into_iter()
        .map(|(modified_ts, name, size_bytes)| {
            json!({
                "name": name,
                "size_bytes": size_bytes,
                "modified_ts": modified_ts,
            })
        })
        .collect()
}

pub(crate) async fn control_state(State(state): State<NodeState>, req: Request<Body>) -> Response {
    if let Err(resp) = auth_and_read(&state, req, "/control/state", false).await {
        return resp;
    }
    let mut cfg = match read_config_json(&state.config_path) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    scrub_config_secrets(&mut cfg);
    let field_tiers = build_field_tiers(&cfg);
    scrub_home_paths(&mut cfg);
    let locks = compute_worker_locks(&state).await;
    reply(
        &state,
        StatusCode::OK,
        json!({
            "config": cfg,
            "setup_options": [],
            "preferences": [],
            "field_tiers": field_tiers,
            "locks": locks,
            "staged": [],
            "recent": [],
            "restart_required": state.restart_required.load(Ordering::Relaxed),
            "backups": list_backups(&state.state_dir),
            "allow_downloads": state.allow_downloads,
            "allow_remote_host_priv": state.allow_remote_host_priv,
        }),
    )
}

pub(crate) async fn control_update_config(
    State(state): State<NodeState>,
    req: Request<Body>,
) -> Response {
    let (_, body) = match auth_and_read(&state, req, "/control/config", true).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let req_json = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let dry_run = resolve_dry_run(&req_json);
    let mut delta = ConfigMutationDelta::default();
    if let Some(patch_val) = req_json.get("patch") {
        let Some(patch_map) = patch_val.as_object() else {
            return GatewayError::invalid_request("'patch' must be a JSON object").into_response();
        };
        delta.patch = patch_map.clone();
    }

    let old_cfg = match read_config_json(&state.config_path) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if touches_self_privilege_flag(&old_cfg, &old_cfg, Some(&delta)) {
        return node_host_priv_forbidden(
            "worker self-privilege flags (allow_remote_host_priv, allow_downloads) cannot be modified over HTTP",
        );
    }
    if !state.allow_remote_host_priv && delta_touches_host_privilege(&delta) {
        return node_host_priv_forbidden(
            "modifying host-execution or security-boundary worker fields requires --allow-remote-host-priv",
        );
    }

    let old_parsed = match Config::from_value(&old_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let (next_cfg, new_parsed, _, _) =
        match apply_config_mutation_delta(&state.state_dir, &old_cfg, &delta) {
            Ok(res) => res,
            Err(e) => return GatewayError::invalid_request(e).into_response(),
        };

    if touches_self_privilege_flag(&old_cfg, &next_cfg, Some(&delta)) {
        return node_host_priv_forbidden(
            "worker self-privilege flags (allow_remote_host_priv, allow_downloads) cannot be modified over HTTP",
        );
    }
    let locks = compute_worker_locks(&state).await;
    let (changes, reload_diff, _, blocking_locks, restart_needed) =
        compute_diff_and_locks(&old_cfg, &next_cfg, &old_parsed, &new_parsed, &locks);

    if !state.allow_remote_host_priv
        && (configs_differ_on_host_privilege(&old_cfg, &next_cfg)
            || changes
                .iter()
                .any(|c| is_host_privilege_config_path(&c.path)))
    {
        return node_host_priv_forbidden(
            "modifying host-execution or security-boundary worker fields requires --allow-remote-host-priv",
        );
    }

    if dry_run {
        return reply(
            &state,
            StatusCode::OK,
            json!({
                "dry_run": true,
                "changes": changes,
                "reload_diff": reload_diff,
                "blocking_locks": blocking_locks,
                "restart_needed": restart_needed,
            }),
        );
    }
    if !blocking_locks.is_empty() {
        return execution_locked_response(
            &blocking_locks,
            Some((
                "changes",
                serde_json::to_value(&changes).unwrap_or_default(),
            )),
        );
    }
    if let Err(e) = backup_and_write_config(&state.config_path, &state.state_dir, next_cfg) {
        return GatewayError::internal(e).into_response();
    }
    state.rt.lock().await.cfg = new_parsed;
    if restart_needed {
        state.restart_required.store(true, Ordering::Relaxed);
    }
    reply(
        &state,
        StatusCode::OK,
        json!({
            "ok": true,
            "applied": true,
            "changes": changes,
            "reload": reload_diff,
            "restart_needed": restart_needed,
        }),
    )
}

pub(crate) async fn control_restore_backup(
    State(state): State<NodeState>,
    req: Request<Body>,
) -> Response {
    let (_, body) = match auth_and_read(&state, req, "/control/backups/restore", true).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let req_json = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let dry_run = resolve_dry_run(&req_json);
    let Some(raw_name) = req_json.get("name").and_then(Value::as_str) else {
        return GatewayError::invalid_request(format!(
            "missing 'name' (expected '{BACKUP_PREFIX}...')"
        ))
        .into_response();
    };
    let clean_name = match validate_backup_filename(raw_name) {
        Ok(n) => n.to_string(),
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let backup_path = state.state_dir.join(&clean_name);
    if !backup_path.is_file() {
        return not_found_response(&clean_name);
    }
    let backup_raw = match std::fs::read_to_string(&backup_path) {
        Ok(s) => s,
        Err(e) => {
            return GatewayError::internal(format!("cannot read backup '{clean_name}': {e}"))
                .into_response()
        }
    };
    let mut backup_cfg: Value = match serde_json::from_str(&backup_raw) {
        Ok(v) => v,
        Err(e) => {
            return GatewayError::invalid_request(format!(
                "backup '{clean_name}' is not valid JSON: {e}"
            ))
            .into_response()
        }
    };
    crate::schema::stamp_config_schema_version(&mut backup_cfg);
    let new_parsed = match validate_candidate_config(&backup_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let old_cfg = match read_config_json(&state.config_path) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let old_parsed = match Config::from_value(&old_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    if touches_self_privilege_flag(&old_cfg, &backup_cfg, None) {
        return node_host_priv_forbidden(
            "worker self-privilege flags cannot be modified via HTTP backup restore",
        );
    }
    let locks = compute_worker_locks(&state).await;
    let (changes, reload_diff, _, blocking_locks, restart_needed) =
        compute_diff_and_locks(&old_cfg, &backup_cfg, &old_parsed, &new_parsed, &locks);

    if !state.allow_remote_host_priv
        && (configs_differ_on_host_privilege(&old_cfg, &backup_cfg)
            || changes
                .iter()
                .any(|c| is_host_privilege_config_path(&c.path)))
    {
        return node_host_priv_forbidden(
            "restoring a backup that modifies host-execution worker fields requires --allow-remote-host-priv",
        );
    }

    if dry_run {
        return reply(
            &state,
            StatusCode::OK,
            json!({
                "dry_run": true,
                "name": clean_name,
                "changes": changes,
                "reload_diff": reload_diff,
                "blocking_locks": blocking_locks,
                "restart_needed": restart_needed,
            }),
        );
    }
    if !blocking_locks.is_empty() {
        return execution_locked_response(
            &blocking_locks,
            Some((
                "changes",
                serde_json::to_value(&changes).unwrap_or_default(),
            )),
        );
    }
    if let Err(e) = backup_and_write_config(&state.config_path, &state.state_dir, backup_cfg) {
        return GatewayError::internal(e).into_response();
    }
    state.rt.lock().await.cfg = new_parsed;
    if restart_needed {
        state.restart_required.store(true, Ordering::Relaxed);
    }
    reply(
        &state,
        StatusCode::OK,
        json!({
            "ok": true,
            "applied": true,
            "name": clean_name,
            "changes": changes,
            "reload": reload_diff,
            "restart_needed": restart_needed,
        }),
    )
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
            let usage = query_model_usage(&state_dir.join("locaility.db"), cc.window_days, now_s);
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
        Ok(mut val) => {
            scrub_home_paths(&mut val);
            reply(&state, StatusCode::OK, val)
        }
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
        "prune_plan" => {
            let state_dir = state.state_dir.clone();
            let win = req_json.get("window_days").and_then(Value::as_u64);
            let min_req = req_json.get("min_requests").and_then(Value::as_u64);
            match tokio::task::spawn_blocking(move || {
                let cfg = load_state_config(&state_dir);
                let cc = parse_models_cleanup_config(&cfg);
                let eff_win = win.unwrap_or(cc.window_days);
                let usage = query_model_usage(
                    &state_dir.join("locaility.db"),
                    eff_win,
                    crate::monitor::now_epoch(),
                );
                plan_prune(&cfg, &usage, Some(eff_win), min_req)
            })
            .await
            {
                Ok(rep) => reply(&state, StatusCode::OK, json!({ "ok": true, "report": rep })),
                Err(e) => GatewayError::internal(format!("prune plan failed: {e}")).into_response(),
            }
        }
        "remove" => {
            let dry_run = resolve_dry_run(&req_json);
            let names: Vec<String> = req_json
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
            if names.is_empty() {
                return GatewayError::invalid_request("'models' must be a non-empty array")
                    .into_response();
            }
            let locks = compute_worker_locks(&state).await;
            let blocking: Vec<ExecutionLock> = locks
                .into_iter()
                .filter(|l| {
                    l.scope == "model"
                        && l.target
                            .as_ref()
                            .is_some_and(|t| names.iter().any(|n| n == t))
                })
                .collect();
            if dry_run {
                return reply(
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
            let mut removed = Vec::new();
            if let Some(map) = cfg.get_mut("models").and_then(Value::as_object_mut) {
                for n in &names {
                    if map.remove(n).is_some() {
                        removed.push(n.clone());
                    }
                }
            }
            let parsed = match validate_candidate_config(&cfg) {
                Ok(c) => c,
                Err(e) => return GatewayError::invalid_request(e).into_response(),
            };
            if let Err(e) = backup_and_write_config(&state.config_path, &state.state_dir, cfg) {
                return GatewayError::internal(e).into_response();
            }
            state.rt.lock().await.cfg = parsed;
            reply(
                &state,
                StatusCode::OK,
                json!({ "ok": true, "applied": true, "removed": removed }),
            )
        }
        other => GatewayError::invalid_request(format!(
            "unsupported worker models action '{other}' (expected 'prune_plan' or 'remove')"
        ))
        .into_response(),
    }
}

pub(crate) async fn control_get_system(
    State(state): State<NodeState>,
    req: Request<Body>,
) -> Response {
    if let Err(resp) = auth_and_read(&state, req, "/control/system", false).await {
        return resp;
    }
    let state_dir = state.state_dir.clone();
    let payload = tokio::task::spawn_blocking(move || {
        let services = execute_service_json(
            &ServiceJsonReq {
                action: "status",
                target: "node",
                scope: "user",
                port: None,
                advertise_host: None,
                allow_downloads: false,
                enable_linger: false,
                dry_run: true,
            },
            &state_dir,
        )
        .unwrap_or_else(|e| json!({ "error": e }));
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
        Ok(mut val) => {
            scrub_home_paths(&mut val);
            reply(&state, StatusCode::OK, val)
        }
        Err(e) => {
            GatewayError::internal(format!("worker system probe failed: {e}")).into_response()
        }
    }
}
