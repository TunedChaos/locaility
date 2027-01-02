// crates/locaility-server/src/control/nodes_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `POST /admin/control/nodes` handler for coordinator node CRUD and SSH lifecycle.

use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::admin;
use crate::control::locks::{compute_locks, matching_locks, LockScope};
use crate::control::staged::StagedAction;
use crate::control::{
    execution_locked_response, host_forbidden_response, is_host_privilege_allowed,
    parse_apply_mode, parse_json_object, resolve_dry_run, scrub_home_paths, state_dir_for,
};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::events::GATEWAY_RELOADED;
use crate::node::cli::crud::{
    add_node_exec, edit_node_exec, list_nodes_json, remove_node_exec, rotate_node_token_exec,
    status_nodes_json, update_nodes_exec, NodeAddReq, NodeEditReq,
};
use crate::node::cli::sharding_ssh::authorize_coordinator_sharding_exec;
use crate::state::AppState;

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn arg_strs(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    })
}

fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(Value::as_bool)
}

fn flag(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn arg_u16(args: &Value, key: &str) -> Option<u16> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
}

fn arg_i32(args: &Value, key: &str) -> Option<i32> {
    args.get(key)
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
}

fn arg_f64(args: &Value, key: &str) -> Option<f64> {
    args.get(key).and_then(Value::as_f64)
}

fn parse_scope(args: &Value) -> Result<String, String> {
    match args.get("service_scope") {
        None | Some(Value::Null) => Ok("user".to_string()),
        Some(raw) => match raw.as_str().unwrap_or("").trim() {
            s @ ("user" | "system" | "none") => Ok(s.to_string()),
            _ => Err("invalid service_scope (use user, system, none)".to_string()),
        },
    }
}

fn requires_host_privilege(action: &str, req: &Value) -> bool {
    match action {
        "add" | "remove" | "rotate_token" | "update" | "authorize_sharding" => true,
        "edit" => ["ssh_target", "url", "allow_plaintext"]
            .iter()
            .any(|k| req.get(*k).is_some_and(|v| !v.is_null())),
        _ => false,
    }
}

fn node_lock_scopes(
    state: &AppState,
    action: &str,
    name: Option<&str>,
    req: &Value,
) -> Vec<LockScope> {
    match action {
        "edit" => {
            let Some(node_name) = name else {
                return Vec::new();
            };
            let disabling = opt_bool(req, "enabled") == Some(false);
            let url_changing = arg_str(req, "url").is_some_and(|new_url| {
                let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
                cfg.nodes
                    .get(node_name)
                    .is_none_or(|existing| existing.url.trim() != new_url.trim())
            });
            if disabling || url_changing {
                vec![LockScope::Node(node_name.to_string())]
            } else {
                Vec::new()
            }
        }
        "remove" | "rotate_token" => name
            .map(|n| vec![LockScope::Node(n.to_string())])
            .unwrap_or_default(),
        "update" => match name {
            Some(n) if n != "*" && n != "all" => vec![LockScope::Node(n.to_string())],
            _ => {
                let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
                cfg.nodes
                    .keys()
                    .map(|n| LockScope::Node(n.clone()))
                    .collect()
            }
        },
        _ => Vec::new(),
    }
}

async fn run_blocking_node(
    f: impl FnOnce() -> Result<Value, String> + Send + 'static,
) -> Result<Value, Response> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| GatewayError::internal(format!("node task failed: {e}")).into_response())?
        .map_err(|e| GatewayError::invalid_request(e).into_response())
}

pub async fn handle_nodes(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let state_dir = match state_dir_for(&state) {
        Ok(dir) => dir,
        Err(resp) => return resp,
    };
    let req = match parse_json_object(&body, true) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if req.get("token").is_some_and(|v| !v.is_null()) {
        return GatewayError::invalid_request(
            "raw 'token' is not accepted; tokens stay in remote-node.env via token_env",
        )
        .into_response();
    }

    let action = req
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list")
        .trim();
    if !matches!(
        action,
        "list"
            | "status"
            | "add"
            | "edit"
            | "remove"
            | "rotate_token"
            | "update"
            | "authorize_sharding"
    ) {
        return GatewayError::invalid_request(format!(
            "unknown action '{action}' (expected list, status, add, edit, remove, rotate_token, update, authorize_sharding)"
        ))
        .into_response();
    }

    if requires_host_privilege(action, &req) && !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "SSH and remote worker lifecycle actions require a valid admin token or a loopback client",
        );
    }

    let dry_run = resolve_dry_run(&req);
    let mode = match parse_apply_mode(&req) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    let name = arg_str(&req, "name");

    if matches!(
        action,
        "add" | "edit" | "remove" | "rotate_token" | "authorize_sharding"
    ) && name.is_none()
    {
        return GatewayError::invalid_request(format!(
            "action='{action}' requires a non-empty 'name' field"
        ))
        .into_response();
    }

    let scopes = node_lock_scopes(&state, action, name.as_deref(), &req);
    let active_locks = compute_locks(&state).await;
    let blocking_locks: Vec<_> = matching_locks(&scopes, &active_locks)
        .into_iter()
        .cloned()
        .collect();

    if !dry_run && !blocking_locks.is_empty() {
        if mode == "stage_when_idle" {
            let target_label = name.clone().unwrap_or_else(|| "all".to_string());
            let staged = state.control.enqueue(
                &state,
                format!("Node {action} ({target_label})"),
                scopes,
                false,
                StagedAction::NodeMutation {
                    op: action.to_string(),
                    node: name.unwrap_or_default(),
                    args: req,
                },
            );
            return json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "ok": true,
                    "staged": staged,
                    "blocking_locks": blocking_locks,
                }),
            );
        }
        return execution_locked_response(&blocking_locks, None);
    }

    let dir = state_dir.clone();
    let req_clone = req.clone();
    let mut out = match action {
        "list" => match run_blocking_node(move || Ok(list_nodes_json(&dir))).await {
            Ok(v) => v,
            Err(resp) => return resp,
        },
        "status" => match run_blocking_node(move || status_nodes_json(&dir, name.as_deref())).await
        {
            Ok(v) => v,
            Err(resp) => return resp,
        },
        "add" => {
            let scope = match parse_scope(&req_clone) {
                Ok(s) => s,
                Err(e) => return GatewayError::invalid_request(e).into_response(),
            };
            let add_req = NodeAddReq {
                name: name.unwrap_or_default(),
                ssh_target: arg_str(&req_clone, "ssh_target"),
                ssh_port: arg_u16(&req_clone, "ssh_port"),
                url: arg_str(&req_clone, "url"),
                token: None,
                token_env: arg_str(&req_clone, "token_env"),
                advertise_host: arg_str(&req_clone, "advertise_host"),
                port: arg_u16(&req_clone, "port").unwrap_or(0),
                service_scope: scope,
                allow_downloads: flag(&req_clone, "allow_downloads", false),
                allow_plaintext: opt_bool(&req_clone, "allow_plaintext"),
                layout: arg_str(&req_clone, "layout"),
                tags: arg_strs(&req_clone, "tags").unwrap_or_default(),
                weight: arg_f64(&req_clone, "weight"),
                priority: arg_i32(&req_clone, "priority"),
                from_source: flag(&req_clone, "from_source", false),
                batch_mode: true,
                dry_run,
            };
            match run_blocking_node(move || add_node_exec(&dir, &add_req)).await {
                Ok(v) => v,
                Err(resp) => return resp,
            }
        }
        "edit" => {
            let edit_req = NodeEditReq {
                name: name.unwrap_or_default(),
                url: arg_str(&req_clone, "url"),
                enabled: opt_bool(&req_clone, "enabled"),
                tags: arg_strs(&req_clone, "tags"),
                weight: arg_f64(&req_clone, "weight"),
                priority: arg_i32(&req_clone, "priority"),
                allow_plaintext: opt_bool(&req_clone, "allow_plaintext"),
                ssh_target: arg_str(&req_clone, "ssh_target"),
                dry_run,
            };
            match run_blocking_node(move || edit_node_exec(&dir, &edit_req)).await {
                Ok(v) => v,
                Err(resp) => return resp,
            }
        }
        "remove" => {
            let node_name = name.unwrap_or_default();
            let purge = flag(&req_clone, "purge_remote", false);
            match run_blocking_node(move || {
                remove_node_exec(&dir, &node_name, purge, true, dry_run)
            })
            .await
            {
                Ok(v) => v,
                Err(resp) => return resp,
            }
        }
        "rotate_token" => {
            let node_name = name.unwrap_or_default();
            match run_blocking_node(move || rotate_node_token_exec(&dir, &node_name, true, dry_run))
                .await
            {
                Ok(v) => v,
                Err(resp) => return resp,
            }
        }
        "update" => {
            let from_source = flag(&req_clone, "from_source", false);
            let target = name.filter(|n| n != "*" && n != "all");
            match run_blocking_node(move || {
                update_nodes_exec(&dir, target.as_deref(), from_source, true, dry_run)
            })
            .await
            {
                Ok(v) => v,
                Err(resp) => return resp,
            }
        }
        "authorize_sharding" => {
            let node_name = name.unwrap_or_default();
            match run_blocking_node(move || {
                authorize_coordinator_sharding_exec(&dir, &node_name, true, dry_run)
            })
            .await
            {
                Ok(v) => v,
                Err(resp) => return resp,
            }
        }
        _ => unreachable!(),
    };

    if !dry_run
        && matches!(
            action,
            "add" | "edit" | "remove" | "rotate_token" | "update"
        )
    {
        match admin::reload_from_disk(&state).await {
            Ok(reload) => {
                if reload.get("restart_needed").and_then(Value::as_bool) == Some(true) {
                    state.control.mark_restart_required();
                }
                state.events.emit(
                    GATEWAY_RELOADED,
                    json!({ "source": "control_nodes", "action": action }),
                );
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("reload".to_string(), reload);
                }
            }
            Err(e) => return GatewayError::internal(e).into_response(),
        }
    }

    scrub_home_paths(&mut out);
    json_response(StatusCode::OK, &out)
}
