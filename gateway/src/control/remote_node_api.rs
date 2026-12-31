// gateway/src/control/remote_node_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinator `/admin/nodes/{name}/control/{state,config,backups/restore,models,system}`
//! proxy handlers, HMAC-signed worker transport with `X-Locaility-Node-Id`
//! verification, dual coordinator+worker lock gating, and per-node
//! `stage_when_idle` queueing.

use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::admin;
use crate::config::NodeConfig;
use crate::control::config_diff::ConfigMutationDelta;
use crate::control::host_priv::delta_touches_host_privilege;
use crate::control::locks::{compute_locks, matching_locks, ExecutionLock, LockScope};
use crate::control::staged::{validate_backup_filename, StagedAction, BACKUP_PREFIX};
use crate::control::{
    execution_locked_response, host_forbidden_response, is_host_privilege_allowed,
    parse_apply_mode, parse_json_object, resolve_dry_run, scrub_home_paths,
};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::http_client;
use crate::node_auth::verify_worker_identity;
use crate::node_transport::{coordinator_headers, validate_node_transport_url};
use crate::state::AppState;

#[derive(Debug, Clone)]
pub(crate) struct NodeSshMeta {
    pub(crate) ssh_target: Option<String>,
    pub(crate) ssh_port: Option<u16>,
    pub(crate) service_scope: String,
}

impl Default for NodeSshMeta {
    fn default() -> Self {
        Self {
            ssh_target: None,
            ssh_port: None,
            service_scope: "user".to_string(),
        }
    }
}

pub(crate) fn read_node_ssh_meta_from_cfg(cfg_val: &Value, name: &str) -> NodeSshMeta {
    let raw_node = cfg_val.get("nodes").and_then(|n| n.get(name));
    let ssh_target = raw_node
        .and_then(|n| n.get("ssh_target"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let ssh_port = raw_node
        .and_then(|n| n.get("ssh_port"))
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok());
    let service_scope = match raw_node
        .and_then(|n| n.get("service_scope"))
        .and_then(Value::as_str)
        .map(str::trim)
    {
        Some("system") => "system".to_string(),
        _ => "user".to_string(),
    };
    NodeSshMeta {
        ssh_target,
        ssh_port,
        service_scope,
    }
}

pub(crate) fn read_node_ssh_meta(state: &AppState, name: &str) -> NodeSshMeta {
    state
        .config_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .map_or_else(NodeSshMeta::default, |v| {
            read_node_ssh_meta_from_cfg(&v, name)
        })
}

pub(crate) fn lookup_node_cfg(
    state: &AppState,
    name: &str,
) -> Result<NodeConfig, (StatusCode, Value)> {
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    cfg.nodes.get(name).cloned().ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            json!({
                "error": {
                    "message": format!("unknown remote node '{name}'"),
                    "type": "invalid_request_error",
                    "code": "node_not_found",
                }
            }),
        )
    })
}

pub(crate) fn build_node_meta(name: &str, node: &NodeConfig, ssh: &NodeSshMeta) -> Value {
    let mut meta = json!({
        "name": name,
        "url": node.url,
        "enabled": node.enabled,
        "has_ssh_target": ssh.ssh_target.is_some(),
        "ssh_target": ssh.ssh_target,
        "ssh_port": ssh.ssh_port,
        "service_scope": ssh.service_scope,
        "tags": node.tags,
        "weight": node.weight,
        "priority": node.priority,
        "allow_plaintext": node.allow_plaintext,
    });
    scrub_home_paths(&mut meta);
    meta
}

fn is_legacy_unimplemented_404(status: u16, body: &Value) -> bool {
    if status != 404 {
        return false;
    }
    if body.get("error").is_none() {
        return true;
    }
    body.pointer("/error/message")
        .and_then(Value::as_str)
        .is_some_and(|m| m.contains("/control/"))
}

pub(crate) async fn forward_signed_node_control(
    node_name: &str,
    node: &NodeConfig,
    method: &str,
    path: &str,
    body_bytes: Vec<u8>,
    timeout_s: f64,
) -> Result<(u16, Value), (StatusCode, Value)> {
    if let Err(msg) = validate_node_transport_url(&node.url, node.allow_plaintext) {
        return Err((
            StatusCode::BAD_GATEWAY,
            json!({"error": {"message": msg, "type": "gateway", "code": "invalid_node_transport"}}),
        ));
    }
    let url = format!("{}{}", node.url.trim_end_matches('/'), path);
    let hdrs = coordinator_headers(
        &node.token_env,
        node.signing_key_env.as_deref(),
        method,
        &url,
        &body_bytes,
    );

    let (status, body, header_node_id) = if url.starts_with("https://") {
        let (st, val) = http_client::http_json_ca(
            method,
            &url,
            &hdrs,
            body_bytes,
            timeout_s,
            node.ca_cert.as_deref(),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_GATEWAY,
                json!({
                    "error": {
                        "message": format!("worker '{node_name}' unreachable: {e}"),
                        "type": "gateway",
                        "code": "node_unreachable",
                    },
                    "node": node_name,
                }),
            )
        })?;
        (st, val, None)
    } else {
        let refs: Vec<(&str, String)> = hdrs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let (st, val, resp_hdrs) =
            http_client::http_json_bytes_with_headers(method, &url, &refs, body_bytes, timeout_s)
                .await
                .map_err(|e| {
                    (
                        StatusCode::BAD_GATEWAY,
                        json!({
                            "error": {
                                "message": format!("worker '{node_name}' unreachable: {e}"),
                                "type": "gateway",
                                "code": "node_unreachable",
                            },
                            "node": node_name,
                        }),
                    )
                })?;
        let hdr_id = resp_hdrs
            .get("x-locaility-node-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        (st, val, hdr_id)
    };

    if is_legacy_unimplemented_404(status, &body) {
        return Err((
            StatusCode::NOT_FOUND,
            json!({
                "error": {
                    "code": "worker_control_unsupported",
                    "type": "gateway",
                    "message": format!(
                        "worker '{node_name}' does not support remote control endpoints (/control/*); update the worker node to the current release"
                    ),
                },
                "node": node_name,
            }),
        ));
    }

    if (200..300).contains(&status) {
        if let Err(e) = verify_worker_identity(
            node.node_id.as_deref(),
            header_node_id.as_deref(),
            body.get("node_id").and_then(Value::as_str),
            node_name,
        ) {
            return Err((
                StatusCode::BAD_GATEWAY,
                json!({
                    "error": {
                        "message": e,
                        "type": "gateway",
                        "code": "worker_identity_mismatch",
                    },
                    "node": node_name,
                }),
            ));
        }
    }

    Ok((status, body))
}

pub(crate) fn attach_node_fields(
    mut body: Value,
    name: &str,
    node: &NodeConfig,
    ssh: &NodeSshMeta,
) -> Value {
    scrub_home_paths(&mut body);
    if let Some(obj) = body.as_object_mut() {
        obj.insert("node".to_string(), json!(name));
        obj.entry("node_meta".to_string())
            .or_insert_with(|| build_node_meta(name, node, ssh));
    }
    body
}

pub(crate) async fn coordinator_node_locks(
    state: &AppState,
    node_name: &str,
) -> Vec<ExecutionLock> {
    let all = compute_locks(state).await;
    matching_locks(&[LockScope::Node(node_name.to_string())], &all)
        .into_iter()
        .cloned()
        .collect()
}

pub(crate) fn merge_locks(
    worker_locks_val: Option<&Value>,
    coord_locks: &[ExecutionLock],
) -> Vec<ExecutionLock> {
    let mut out: Vec<ExecutionLock> = worker_locks_val
        .and_then(|v| serde_json::from_value::<Vec<ExecutionLock>>(v.clone()).ok())
        .unwrap_or_default();
    for cl in coord_locks {
        let dup = out
            .iter()
            .any(|w| w.scope == cl.scope && w.target == cl.target);
        if !dup {
            out.push(cl.clone());
        }
    }
    out
}

fn preview_requires_node_idle(preview: &Value) -> bool {
    if preview.get("restart_needed").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    preview
        .get("changes")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|c| c.get("tier").and_then(Value::as_str) != Some("hot_reload"))
        })
}

/// `GET /admin/nodes/{name}/control/state`
pub async fn get_state(
    State(state): State<AppState>,
    Path(name): Path<String>,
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
    let timeout = node.timeout_s.clamp(5.0, 20.0);
    let (status, mut body) = match forward_signed_node_control(
        &name,
        &node,
        "GET",
        "/control/state",
        Vec::new(),
        timeout,
    )
    .await
    {
        Ok(pair) => pair,
        Err((code, err)) => {
            return json_response(code, &attach_node_fields(err, &name, &node, &ssh))
        }
    };
    if !(200..300).contains(&status) {
        let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        return json_response(code, &attach_node_fields(body, &name, &node, &ssh));
    }

    let coord_locks = coordinator_node_locks(&state, &name).await;
    let merged_locks = merge_locks(body.get("locks"), &coord_locks);
    let node_scope = LockScope::Node(name.clone());
    let staged: Vec<_> = state
        .control
        .snapshot_staged()
        .into_iter()
        .filter(|s| {
            s.target_node.as_deref() == Some(name.as_str()) || s.scopes.contains(&node_scope)
        })
        .collect();
    let recent: Vec<_> = state
        .control
        .recent_outcomes()
        .into_iter()
        .filter(|r| r.target_node.as_deref() == Some(name.as_str()))
        .collect();

    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "locks".to_string(),
            serde_json::to_value(merged_locks).unwrap_or_else(|_| json!([])),
        );
        obj.insert(
            "staged".to_string(),
            serde_json::to_value(staged).unwrap_or_else(|_| json!([])),
        );
        obj.insert(
            "recent".to_string(),
            serde_json::to_value(recent).unwrap_or_else(|_| json!([])),
        );
    }
    json_response(
        StatusCode::OK,
        &attach_node_fields(body, &name, &node, &ssh),
    )
}

fn parse_patch_delta(req: &Value) -> Result<ConfigMutationDelta, Response> {
    let mut delta = ConfigMutationDelta::default();
    if let Some(patch_val) = req.get("patch") {
        let Some(patch_map) = patch_val.as_object() else {
            return Err(
                GatewayError::invalid_request("'patch' must be a JSON object").into_response(),
            );
        };
        delta.patch = patch_map.clone();
    }
    Ok(delta)
}

/// `POST /admin/nodes/{name}/control/config`
pub async fn update_config(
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
    let delta = match parse_patch_delta(&req) {
        Ok(d) => d,
        Err(resp) => return resp,
    };
    let host_priv = is_host_privilege_allowed(&state, &headers, peer);
    if !host_priv && (!dry_run || delta_touches_host_privilege(&delta)) {
        return host_forbidden_response(
            "modifying remote worker config requires a valid admin token or a loopback client",
        );
    }

    let timeout = node.timeout_s.clamp(5.0, 25.0);
    let preview_bytes =
        serde_json::to_vec(&json!({ "patch": delta.patch, "dry_run": true })).unwrap_or_default();
    let (p_status, mut preview) = match forward_signed_node_control(
        &name,
        &node,
        "POST",
        "/control/config",
        preview_bytes,
        timeout,
    )
    .await
    {
        Ok(pair) => pair,
        Err((code, err)) => {
            return json_response(code, &attach_node_fields(err, &name, &node, &ssh))
        }
    };
    if !(200..300).contains(&p_status) {
        let code = StatusCode::from_u16(p_status).unwrap_or(StatusCode::BAD_GATEWAY);
        return json_response(code, &attach_node_fields(preview, &name, &node, &ssh));
    }

    let needs_idle = preview_requires_node_idle(&preview);
    let coord_locks = if needs_idle {
        coordinator_node_locks(&state, &name).await
    } else {
        Vec::new()
    };
    let blocking_locks = merge_locks(preview.get("blocking_locks"), &coord_locks);
    let restart_needed = preview
        .get("restart_needed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let changes_val = preview.get("changes").cloned().unwrap_or_else(|| json!([]));
    let changes_len = changes_val.as_array().map_or(0, Vec::len);

    if dry_run {
        if let Some(obj) = preview.as_object_mut() {
            obj.insert(
                "blocking_locks".to_string(),
                serde_json::to_value(&blocking_locks).unwrap_or_else(|_| json!([])),
            );
        }
        return json_response(
            StatusCode::OK,
            &attach_node_fields(preview, &name, &node, &ssh),
        );
    }

    if !blocking_locks.is_empty() {
        if mode == "stage_when_idle" {
            let summary = format!("Apply {changes_len} config change(s) on worker '{name}'");
            let staged = state.control.enqueue(
                &state,
                summary,
                vec![LockScope::Node(name.clone())],
                restart_needed,
                StagedAction::RemoteNodeConfig {
                    node: name.clone(),
                    delta,
                },
            );
            return json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "ok": true,
                    "node": name,
                    "staged": staged,
                    "changes": changes_val,
                    "restart_needed": restart_needed,
                }),
            );
        }
        return execution_locked_response(&blocking_locks, Some(("changes", changes_val)));
    }

    let apply_bytes =
        serde_json::to_vec(&json!({ "patch": delta.patch, "dry_run": false })).unwrap_or_default();
    match forward_signed_node_control(
        &name,
        &node,
        "POST",
        "/control/config",
        apply_bytes,
        timeout,
    )
    .await
    {
        Ok((409, _)) if mode == "stage_when_idle" => {
            let summary = format!("Apply {changes_len} config change(s) on worker '{name}'");
            let staged = state.control.enqueue(
                &state,
                summary,
                vec![LockScope::Node(name.clone())],
                restart_needed,
                StagedAction::RemoteNodeConfig {
                    node: name.clone(),
                    delta,
                },
            );
            json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "ok": true,
                    "node": name,
                    "staged": staged,
                    "changes": changes_val,
                    "restart_needed": restart_needed,
                }),
            )
        }
        Ok((st, resp_body)) => {
            let code = StatusCode::from_u16(st).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(code, &attach_node_fields(resp_body, &name, &node, &ssh))
        }
        Err((code, err)) => json_response(code, &attach_node_fields(err, &name, &node, &ssh)),
    }
}

/// `POST /admin/nodes/{name}/control/backups/restore`
pub async fn restore_backup(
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
    let Some(raw_name) = req.get("name").and_then(Value::as_str) else {
        return GatewayError::invalid_request(format!(
            "missing 'name' (expected '{BACKUP_PREFIX}...')"
        ))
        .into_response();
    };
    let clean_name = match validate_backup_filename(raw_name) {
        Ok(n) => n.to_string(),
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    if !dry_run && !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "restoring a remote worker backup requires a valid admin token or a loopback client",
        );
    }

    let timeout = node.timeout_s.clamp(5.0, 25.0);
    let preview_bytes =
        serde_json::to_vec(&json!({ "name": clean_name, "dry_run": true })).unwrap_or_default();
    let (p_status, mut preview) = match forward_signed_node_control(
        &name,
        &node,
        "POST",
        "/control/backups/restore",
        preview_bytes,
        timeout,
    )
    .await
    {
        Ok(pair) => pair,
        Err((code, err)) => {
            return json_response(code, &attach_node_fields(err, &name, &node, &ssh))
        }
    };
    if !(200..300).contains(&p_status) {
        let code = StatusCode::from_u16(p_status).unwrap_or(StatusCode::BAD_GATEWAY);
        return json_response(code, &attach_node_fields(preview, &name, &node, &ssh));
    }

    let needs_idle = preview_requires_node_idle(&preview);
    let coord_locks = if needs_idle {
        coordinator_node_locks(&state, &name).await
    } else {
        Vec::new()
    };
    let blocking_locks = merge_locks(preview.get("blocking_locks"), &coord_locks);
    let restart_needed = preview
        .get("restart_needed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let changes_val = preview.get("changes").cloned().unwrap_or_else(|| json!([]));

    if dry_run {
        if let Some(obj) = preview.as_object_mut() {
            obj.insert(
                "blocking_locks".to_string(),
                serde_json::to_value(&blocking_locks).unwrap_or_else(|_| json!([])),
            );
        }
        return json_response(
            StatusCode::OK,
            &attach_node_fields(preview, &name, &node, &ssh),
        );
    }

    if !blocking_locks.is_empty() {
        if mode == "stage_when_idle" {
            let summary = format!("Restore backup '{clean_name}' on worker '{name}'");
            let staged = state.control.enqueue(
                &state,
                summary,
                vec![LockScope::Node(name.clone())],
                restart_needed,
                StagedAction::RemoteNodeRestoreBackup {
                    node: name.clone(),
                    backup_name: clean_name,
                },
            );
            return json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "ok": true,
                    "node": name,
                    "staged": staged,
                    "changes": changes_val,
                    "restart_needed": restart_needed,
                }),
            );
        }
        return execution_locked_response(&blocking_locks, Some(("changes", changes_val)));
    }

    let apply_bytes =
        serde_json::to_vec(&json!({ "name": clean_name, "dry_run": false })).unwrap_or_default();
    match forward_signed_node_control(
        &name,
        &node,
        "POST",
        "/control/backups/restore",
        apply_bytes,
        timeout,
    )
    .await
    {
        Ok((st, resp_body)) => {
            let code = StatusCode::from_u16(st).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(code, &attach_node_fields(resp_body, &name, &node, &ssh))
        }
        Err((code, err)) => json_response(code, &attach_node_fields(err, &name, &node, &ssh)),
    }
}
