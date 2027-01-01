// gateway/src/node/node_control.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authenticated, HMAC-signature-guarded `/control/{state,config,backups/restore}`
//! endpoints and worker lock computation for `locaility-node`.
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
use crate::node::{json_reply, reply, signature_guard, unauthorized, NodeState, MAX_REQUEST_BYTES};

const SELF_PRIVILEGE_KEYS: &[&str] = &[
    "node",
    "allow_remote_host_priv",
    "node.allow_remote_host_priv",
    "allow_downloads",
    "node.allow_downloads",
    "allowed_coordinators",
    "node.allowed_coordinators",
    "allow_experimental_distributed",
    "node.allow_experimental_distributed",
    "rpc_server_bin",
    "node.rpc_server_bin",
    "protected_processes",
    "node.protected_processes",
    "busy_guard",
    "node.busy_guard",
];

const SELF_PRIVILEGE_POINTERS: &[&str] = &[
    "/allow_remote_host_priv",
    "/allow_downloads",
    "/allowed_coordinators",
    "/allow_experimental_distributed",
    "/rpc_server_bin",
    "/protected_processes",
    "/busy_guard",
    "/node/allow_remote_host_priv",
    "/node/allow_downloads",
    "/node/allowed_coordinators",
    "/node/allow_experimental_distributed",
    "/node/rpc_server_bin",
    "/node/protected_processes",
    "/node/busy_guard",
];

pub(crate) fn node_host_priv_forbidden(detail: &str) -> Response {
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

pub(crate) fn read_config_json(path: &Path) -> Result<Value, Response> {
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

pub(crate) async fn auth_and_read(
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
    let busy_assignments = {
        let rt = state.rt.lock().await;
        rt.active_busy_assignments().await
    };
    let download_active = state.download_gate.try_lock().is_err();
    let rpc_active = state.rpc.has_active_session().await;
    if busy_assignments.is_empty() && !download_active && !rpc_active {
        return Vec::new();
    }
    let mut locks = Vec::new();
    let reason = if download_active {
        "worker model download in progress"
    } else if rpc_active {
        "worker Mode B RPC shard session is active"
    } else {
        "worker slots have active inference or loading"
    };
    let running = busy_assignments.len() + usize::from(rpc_active);
    let holds = usize::from(download_active);
    locks.push(ExecutionLock {
        scope: "global".into(),
        target: None,
        reason: reason.to_string(),
        running,
        queued: 0,
        holds,
    });
    locks.push(ExecutionLock {
        scope: "local_host".into(),
        target: None,
        reason: reason.to_string(),
        running,
        queued: 0,
        holds,
    });
    for (slot_name, model_name) in &busy_assignments {
        locks.push(ExecutionLock {
            scope: "slot".into(),
            target: Some(slot_name.clone()),
            reason: format!("slot '{slot_name}' is actively running model '{model_name}'"),
            running: 1,
            queued: 0,
            holds: 0,
        });
        locks.push(ExecutionLock {
            scope: "model".into(),
            target: Some(model_name.clone()),
            reason: format!("model '{model_name}' is actively running in slot '{slot_name}'"),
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

pub(crate) fn scrubbed_reply(
    state: &NodeState,
    status: StatusCode,
    mut payload: Value,
) -> Response {
    scrub_home_paths(&mut payload);
    reply(state, status, payload)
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
    let locks = compute_worker_locks(&state).await;
    let sharding = crate::node_rpc::worker_sharding_control_summary(&state, &cfg).await;
    scrubbed_reply(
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
            "sharding": sharding,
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
        return scrubbed_reply(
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
        let mut ch_val = serde_json::to_value(&changes).unwrap_or_default();
        scrub_home_paths(&mut ch_val);
        return execution_locked_response(&blocking_locks, Some(("changes", ch_val)));
    }
    if let Err(e) = backup_and_write_config(&state.config_path, &state.state_dir, next_cfg) {
        return GatewayError::internal(e).into_response();
    }
    state.rt.lock().await.cfg = new_parsed;
    if restart_needed {
        state.restart_required.store(true, Ordering::Relaxed);
    }
    scrubbed_reply(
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
    if touches_self_privilege_flag(&old_cfg, &backup_cfg, None) {
        return node_host_priv_forbidden(
            "worker self-privilege flags (allow_remote_host_priv, allow_downloads) cannot be modified over HTTP",
        );
    }
    let old_parsed = match Config::from_value(&old_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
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
            "restoring backup that alters host-execution fields requires --allow-remote-host-priv",
        );
    }

    if dry_run {
        return scrubbed_reply(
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
        let mut ch_val = serde_json::to_value(&changes).unwrap_or_default();
        scrub_home_paths(&mut ch_val);
        return execution_locked_response(&blocking_locks, Some(("changes", ch_val)));
    }
    if let Err(e) = backup_and_write_config(&state.config_path, &state.state_dir, backup_cfg) {
        return GatewayError::internal(e).into_response();
    }
    state.rt.lock().await.cfg = new_parsed;
    if restart_needed {
        state.restart_required.store(true, Ordering::Relaxed);
    }
    scrubbed_reply(
        &state,
        StatusCode::OK,
        json!({
            "ok": true,
            "applied": true,
            "restored": clean_name,
            "changes": changes,
            "reload": reload_diff,
            "restart_needed": restart_needed,
        }),
    )
}
