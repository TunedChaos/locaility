// gateway/src/control/remote_node_exec.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! BatchMode SSH worker service restart (`POST /admin/nodes/{name}/control/service/restart`),
//! background staged-for-idle remote node executors, and MCP `locaility_config`
//! remote worker inspection/patch helpers (`node_show`, `node_set`).

use std::net::SocketAddr;
use std::path::Path as FsPath;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Map, Value};

use crate::admin;
use crate::config::{Config, NodeConfig};
use crate::control::config_diff::ConfigMutationDelta;
use crate::control::locks::LockScope;
use crate::control::remote_node_api::{
    attach_node_fields, coordinator_node_locks, forward_signed_node_control, lookup_node_cfg,
    merge_locks, read_node_ssh_meta, read_node_ssh_meta_from_cfg, NodeSshMeta,
};
use crate::control::staged::{validate_backup_filename, StagedAction, StagedApplyOutcome};
use crate::control::{
    execution_locked_response, host_forbidden_response, is_host_privilege_allowed,
    parse_apply_mode, parse_json_object, resolve_dry_run,
};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::node::cli::ssh::{run_remote_cmd, validate_ssh_target, SshOpts};
use crate::state::AppState;

async fn run_ssh_worker_restart(
    name: &str,
    node: &NodeConfig,
    ssh: &NodeSshMeta,
) -> Result<Value, String> {
    let raw_ssh = ssh
        .ssh_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("node '{name}' has no ssh_target configured"))?;
    let target = validate_ssh_target(raw_ssh)?;
    let scope = if ssh.service_scope == "system" {
        "system"
    } else {
        "user"
    };
    let ssh_opts = SshOpts {
        target,
        port: ssh.ssh_port,
        batch_mode: true,
    };
    let scope_owned = scope.to_string();
    tokio::task::spawn_blocking(move || {
        let prefix = if scope_owned == "system" { "sudo " } else { "" };
        let cmd = format!(
            "{prefix}\"$HOME/.local/bin/locaility\" service restart --node --{scope_owned}"
        );
        run_remote_cmd(&ssh_opts, &cmd, &[])
    })
    .await
    .map_err(|e| format!("ssh restart task failed: {e}"))??;

    let mut last_health = json!({});
    for attempt in 0..4 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if let Ok((200..=299, h)) =
            forward_signed_node_control(name, node, "GET", "/health", Vec::new(), 5.0).await
        {
            last_health = h;
            break;
        }
    }
    Ok(json!({
        "ok": true,
        "restarted": true,
        "node": name,
        "service_scope": scope,
        "health": last_health,
    }))
}

/// `POST /admin/nodes/{name}/control/service/restart`
pub async fn restart_service(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "restarting a remote worker service over SSH requires a valid admin token or a loopback client",
        );
    }
    let node = match lookup_node_cfg(&state, &name) {
        Ok(n) => n,
        Err((code, err)) => return json_response(code, &err),
    };
    let ssh = read_node_ssh_meta(&state, &name);
    let req = match parse_json_object(&body, true) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let dry_run = resolve_dry_run(&req);
    let mode = match parse_apply_mode(&req) {
        Ok(m) => m,
        Err(resp) => return resp,
    };

    let Some(raw_ssh) = ssh
        .ssh_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": {
                    "code": "ssh_target_required",
                    "type": "invalid_request_error",
                    "message": format!(
                        "node '{name}' has no ssh_target configured; configure ssh_target or restart locaility-node directly on the worker host"
                    ),
                }
            }),
        );
    };
    let ssh_target = match validate_ssh_target(raw_ssh) {
        Ok(t) => t,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let scope = if ssh.service_scope == "system" {
        "system"
    } else {
        "user"
    };

    let coord_locks = coordinator_node_locks(&state, &name).await;
    let worker_locks =
        match forward_signed_node_control(&name, &node, "GET", "/control/state", Vec::new(), 4.0)
            .await
        {
            Ok((200..=299, st)) => st.get("locks").cloned(),
            _ => None,
        };
    let blocking_locks = merge_locks(worker_locks.as_ref(), &coord_locks);

    if dry_run {
        return json_response(
            StatusCode::OK,
            &json!({
                "dry_run": true,
                "node": name,
                "ssh_target": ssh_target,
                "service_scope": scope,
                "blocking_locks": blocking_locks,
            }),
        );
    }

    if !blocking_locks.is_empty() {
        if mode == "stage_when_idle" {
            let summary = format!("Restart locaility-node service on worker '{name}' via SSH");
            let staged = state.control.enqueue(
                &state,
                summary,
                vec![LockScope::Node(name.clone())],
                false,
                StagedAction::RemoteNodeServiceRestart { node: name.clone() },
            );
            return json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "ok": true,
                    "node": name,
                    "staged": staged,
                }),
            );
        }
        return execution_locked_response(&blocking_locks, None);
    }

    match run_ssh_worker_restart(&name, &node, &ssh).await {
        Ok(payload) => json_response(StatusCode::OK, &payload),
        Err(e) => json_response(
            StatusCode::BAD_GATEWAY,
            &json!({
                "error": {
                    "code": "ssh_restart_failed",
                    "type": "gateway",
                    "message": e,
                },
                "node": name,
            }),
        ),
    }
}

fn is_worker_lock_conflict(status: u16, resp: &Value) -> bool {
    status == 409
        || resp.pointer("/error/code").and_then(Value::as_str) == Some("execution_in_progress")
}

pub(crate) async fn execute_remote_staged_config(
    state: &AppState,
    node_name: &str,
    delta: &ConfigMutationDelta,
) -> Result<StagedApplyOutcome, String> {
    let node = lookup_node_cfg(state, node_name).map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("unknown remote node")
            .to_string()
    })?;
    let payload =
        serde_json::to_vec(&json!({ "patch": delta.patch, "dry_run": false })).unwrap_or_default();
    let (status, resp) = forward_signed_node_control(
        node_name,
        &node,
        "POST",
        "/control/config",
        payload,
        node.timeout_s.clamp(5.0, 25.0),
    )
    .await
    .map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker control request failed")
            .to_string()
    })?;
    if is_worker_lock_conflict(status, &resp) {
        return Ok(StagedApplyOutcome::DeferredLocked);
    }
    if (200..300).contains(&status) {
        Ok(StagedApplyOutcome::Applied {
            restart_needed: false,
        })
    } else {
        let msg = resp
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("remote worker config apply failed");
        Err(format!("HTTP {status}: {msg}"))
    }
}

pub(crate) async fn execute_remote_staged_restore(
    state: &AppState,
    node_name: &str,
    backup_name: &str,
) -> Result<StagedApplyOutcome, String> {
    let clean = validate_backup_filename(backup_name)?.to_string();
    let node = lookup_node_cfg(state, node_name).map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("unknown remote node")
            .to_string()
    })?;
    let payload =
        serde_json::to_vec(&json!({ "name": clean, "dry_run": false })).unwrap_or_default();
    let (status, resp) = forward_signed_node_control(
        node_name,
        &node,
        "POST",
        "/control/backups/restore",
        payload,
        node.timeout_s.clamp(5.0, 25.0),
    )
    .await
    .map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker restore request failed")
            .to_string()
    })?;
    if is_worker_lock_conflict(status, &resp) {
        return Ok(StagedApplyOutcome::DeferredLocked);
    }
    if (200..300).contains(&status) {
        Ok(StagedApplyOutcome::Applied {
            restart_needed: false,
        })
    } else {
        let msg = resp
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("remote worker backup restore failed");
        Err(format!("HTTP {status}: {msg}"))
    }
}

pub(crate) async fn execute_remote_staged_restart(
    state: &AppState,
    node_name: &str,
) -> Result<StagedApplyOutcome, String> {
    let node = lookup_node_cfg(state, node_name).map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("unknown remote node")
            .to_string()
    })?;
    if let Ok((200..=299, st)) =
        forward_signed_node_control(node_name, &node, "GET", "/control/state", Vec::new(), 4.0)
            .await
    {
        if st
            .get("locks")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            return Ok(StagedApplyOutcome::DeferredLocked);
        }
    }
    let ssh = read_node_ssh_meta(state, node_name);
    run_ssh_worker_restart(node_name, &node, &ssh).await?;
    Ok(StagedApplyOutcome::Applied {
        restart_needed: false,
    })
}

pub(crate) async fn execute_remote_staged_models(
    state: &AppState,
    node_name: &str,
    body: &Value,
) -> Result<StagedApplyOutcome, String> {
    let node = lookup_node_cfg(state, node_name).map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("unknown remote node")
            .to_string()
    })?;
    let mut apply_body = body.clone();
    if let Some(obj) = apply_body.as_object_mut() {
        obj.insert("dry_run".to_string(), json!(false));
    }
    let payload = serde_json::to_vec(&apply_body).unwrap_or_default();
    let (status, resp) = forward_signed_node_control(
        node_name,
        &node,
        "POST",
        "/control/models",
        payload,
        node.timeout_s.clamp(5.0, 30.0),
    )
    .await
    .map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker models request failed")
            .to_string()
    })?;
    if is_worker_lock_conflict(status, &resp) {
        return Ok(StagedApplyOutcome::DeferredLocked);
    }
    if (200..300).contains(&status) {
        Ok(StagedApplyOutcome::Applied {
            restart_needed: false,
        })
    } else {
        let msg = resp
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("remote worker models mutation failed");
        Err(format!("HTTP {status}: {msg}"))
    }
}

fn load_node_from_state_dir(
    state_dir: &FsPath,
    node_name: &str,
) -> Result<(NodeConfig, NodeSshMeta), String> {
    let cfg_val = crate::cli_kit::load_config_json(state_dir);
    let parsed = Config::from_value(&cfg_val)?;
    let node = parsed
        .nodes
        .get(node_name)
        .cloned()
        .ok_or_else(|| format!("unknown remote node '{node_name}' in config.json"))?;
    let ssh = read_node_ssh_meta_from_cfg(&cfg_val, node_name);
    Ok((node, ssh))
}

pub(crate) async fn mcp_node_show(state_dir: &FsPath, node_name: &str) -> Result<Value, String> {
    let (node, ssh) = load_node_from_state_dir(state_dir, node_name)?;
    let (status, body) = forward_signed_node_control(
        node_name,
        &node,
        "GET",
        "/control/state",
        Vec::new(),
        node.timeout_s.clamp(5.0, 20.0),
    )
    .await
    .map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker control state failed")
            .to_string()
    })?;
    if !(200..300).contains(&status) {
        let msg = body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker returned non-2xx");
        return Err(format!("HTTP {status}: {msg}"));
    }
    Ok(attach_node_fields(body, node_name, &node, &ssh))
}

pub(crate) async fn mcp_node_set(
    state_dir: &FsPath,
    node_name: &str,
    key_opt: Option<&str>,
    raw_value: &str,
    apply: bool,
) -> Result<Value, String> {
    let (node, ssh) = load_node_from_state_dir(state_dir, node_name)?;
    let patch_map = if let Some(key) = key_opt {
        let clean_key = key.trim();
        if clean_key.is_empty() {
            return Err("config key must not be empty".to_string());
        }
        let leaf = serde_json::from_str::<Value>(raw_value)
            .unwrap_or_else(|_| Value::String(raw_value.to_string()));
        let mut map = Map::new();
        map.insert(clean_key.to_string(), leaf);
        map
    } else {
        let parsed: Value = serde_json::from_str(raw_value)
            .map_err(|e| format!("invalid patch JSON in 'value': {e}"))?;
        parsed
            .as_object()
            .cloned()
            .ok_or_else(|| "when 'key' is omitted, 'value' must be a JSON object".to_string())?
    };
    let payload =
        serde_json::to_vec(&json!({ "patch": patch_map, "dry_run": !apply })).unwrap_or_default();
    let (status, body) = forward_signed_node_control(
        node_name,
        &node,
        "POST",
        "/control/config",
        payload,
        node.timeout_s.clamp(5.0, 25.0),
    )
    .await
    .map_err(|(_, v)| {
        v.pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker control config failed")
            .to_string()
    })?;
    if !(200..300).contains(&status) {
        let msg = body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("worker rejected config patch");
        return Err(format!("HTTP {status}: {msg}"));
    }
    Ok(attach_node_fields(body, node_name, &node, &ssh))
}

/// `GET /admin/nodes/{name}/control/models`
pub async fn get_models(
    State(state): State<AppState>,
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let node = match lookup_node_cfg(&state, &name) {
        Ok(n) => n,
        Err((code, err)) => return json_response(code, &err),
    };
    let ssh = read_node_ssh_meta(&state, &name);
    let path = match uri.query() {
        Some(q) if !q.is_empty() => format!("/control/models?{q}"),
        _ => "/control/models".to_string(),
    };
    let timeout = node.timeout_s.clamp(5.0, 25.0);
    match forward_signed_node_control(&name, &node, "GET", &path, Vec::new(), timeout).await {
        Ok((st, body)) => {
            let code = StatusCode::from_u16(st).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(code, &attach_node_fields(body, &name, &node, &ssh))
        }
        Err((code, err)) => json_response(code, &attach_node_fields(err, &name, &node, &ssh)),
    }
}

/// `POST /admin/nodes/{name}/control/models`
pub async fn post_models(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let node = match lookup_node_cfg(&state, &name) {
        Ok(n) => n,
        Err((code, err)) => return json_response(code, &err),
    };
    let ssh = read_node_ssh_meta(&state, &name);
    let req = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let dry_run = resolve_dry_run(&req);
    let mode = match parse_apply_mode(&req) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    if !dry_run && !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "removing or pruning remote worker models requires a valid admin token or a loopback client",
        );
    }
    if !dry_run {
        let coord_locks = coordinator_node_locks(&state, &name).await;
        if !coord_locks.is_empty() {
            if mode == "stage_when_idle" {
                let staged = state.control.enqueue(
                    &state,
                    format!("Prune/remove models on worker '{name}'"),
                    vec![LockScope::Node(name.clone())],
                    false,
                    StagedAction::RemoteNodeModels {
                        node: name.clone(),
                        body: req,
                    },
                );
                return json_response(
                    StatusCode::ACCEPTED,
                    &json!({ "ok": true, "node": name, "staged": staged }),
                );
            }
            return execution_locked_response(&coord_locks, None);
        }
    }
    let forward_bytes = serde_json::to_vec(&req).unwrap_or_default();
    let timeout = node.timeout_s.clamp(5.0, 30.0);
    match forward_signed_node_control(
        &name,
        &node,
        "POST",
        "/control/models",
        forward_bytes,
        timeout,
    )
    .await
    {
        Ok((409, _)) if !dry_run && mode == "stage_when_idle" => {
            let staged = state.control.enqueue(
                &state,
                format!("Prune/remove models on worker '{name}'"),
                vec![LockScope::Node(name.clone())],
                false,
                StagedAction::RemoteNodeModels {
                    node: name.clone(),
                    body: req,
                },
            );
            json_response(
                StatusCode::ACCEPTED,
                &json!({ "ok": true, "node": name, "staged": staged }),
            )
        }
        Ok((st, resp_body)) => {
            let code = StatusCode::from_u16(st).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(code, &attach_node_fields(resp_body, &name, &node, &ssh))
        }
        Err((code, err)) => json_response(code, &attach_node_fields(err, &name, &node, &ssh)),
    }
}

/// `GET /admin/nodes/{name}/control/system`
pub async fn get_system(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "inspecting worker system diagnostics requires a valid admin token or a loopback client",
        );
    }
    let node = match lookup_node_cfg(&state, &name) {
        Ok(n) => n,
        Err((code, err)) => return json_response(code, &err),
    };
    let ssh = read_node_ssh_meta(&state, &name);
    let scope = if ssh.service_scope == "system" {
        "system"
    } else {
        "user"
    };
    let worker_path = format!("/control/system?scope={scope}");
    let timeout = node.timeout_s.clamp(5.0, 25.0);
    match forward_signed_node_control(&name, &node, "GET", &worker_path, Vec::new(), timeout).await
    {
        Ok((st, body)) => {
            let code = StatusCode::from_u16(st).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(code, &attach_node_fields(body, &name, &node, &ssh))
        }
        Err((code, err)) => json_response(code, &attach_node_fields(err, &name, &node, &ssh)),
    }
}
