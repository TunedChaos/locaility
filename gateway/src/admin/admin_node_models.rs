// gateway/src/admin/admin_node_models.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinator admin proxy endpoints for remote worker model inspection,
//! dry-run planning, and explicitly confirmed model downloads (issue #59).
//!
//! Protected by `crate::admin::authorized` (admin bearer token) and the
//! router-level `#53` `http_security::gateway_guard` middleware.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::admin;
use crate::config::NodeConfig;
use crate::error::{json_response, unauthorized_response};
use crate::events::{
    EventFields, DOWNLOAD_COMPLETED, DOWNLOAD_FAILED, DOWNLOAD_SCHEDULED, DOWNLOAD_STARTED,
};
use crate::http_client;
use crate::node_auth::verify_worker_identity;
use crate::node_transport::{coordinator_headers, validate_node_transport_url};
use crate::state::AppState;

fn lookup_node(state: &AppState, name: &str) -> Result<NodeConfig, Response> {
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    cfg.nodes.get(name).cloned().ok_or_else(|| {
        json_response(
            StatusCode::NOT_FOUND,
            &json!({"error": {"message": format!("unknown remote node '{name}'"), "code": "node_not_found"}}),
        )
    })
}

async fn forward_worker(
    node_name: &str,
    node: &NodeConfig,
    method: &str,
    path: &str,
    body_bytes: Vec<u8>,
    timeout_s: f64,
) -> Result<(u16, Value), Response> {
    if let Err(msg) = validate_node_transport_url(&node.url, node.allow_plaintext) {
        return Err(json_response(
            StatusCode::BAD_GATEWAY,
            &json!({"error": {"message": msg, "code": "invalid_node_transport"}}),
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
    let (status, body) = http_client::http_json_ca(
        method,
        &url,
        &hdrs,
        body_bytes,
        timeout_s,
        node.ca_cert.as_deref(),
    )
    .await
    .map_err(|e| {
        json_response(
            StatusCode::BAD_GATEWAY,
            &json!({"error": {"message": format!("worker '{node_name}' unreachable: {e}"), "code": "node_unreachable"}}),
        )
    })?;

    if (200..300).contains(&status) {
        if let Err(e) = verify_worker_identity(
            node.node_id.as_deref(),
            None,
            body.get("node_id").and_then(Value::as_str),
            node_name,
        ) {
            return Err(json_response(
                StatusCode::BAD_GATEWAY,
                &json!({"error": {"message": e, "code": "worker_identity_mismatch"}}),
            ));
        }
    }
    Ok((status, body))
}

fn attach_node(mut body: Value, node_name: &str) -> Value {
    if let Some(obj) = body.as_object_mut() {
        obj.entry("node".to_string())
            .or_insert_with(|| json!(node_name));
    }
    body
}

/// Probe a remote worker's `GET /models` endpoint with a bounded timeout and
/// return verified `installed == true` inventory entries for placement planning.
pub(crate) async fn fetch_worker_installed_inventory(
    node_name: &str,
    node: &NodeConfig,
    timeout_s: f64,
) -> Option<Vec<crate::placement::ModelInventoryEntry>> {
    let (status, body) = forward_worker(node_name, node, "GET", "/models", Vec::new(), timeout_s)
        .await
        .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let items = body.get("models")?.as_array()?;
    let mut out = Vec::new();
    for item in items {
        if item.get("installed").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(name) = item.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let mem = item
            .get("memory_gib")
            .and_then(Value::as_f64)
            .filter(|&v| v > 0.0)
            .unwrap_or(0.0);
        let size = item
            .get("size_gib")
            .and_then(Value::as_f64)
            .filter(|&v| v > 0.0)
            .unwrap_or(mem);
        let sha = item
            .get("sha256")
            .or_else(|| item.get("staged_sha256"))
            .and_then(Value::as_str)
            .map(str::to_string);
        out.push(crate::placement::ModelInventoryEntry {
            name: name.to_string(),
            installed: true,
            size_gib: size,
            memory_gib: mem,
            checksum_sha256: sha,
        });
    }
    Some(out)
}

/// `GET /admin/nodes/{name}/models`
pub(crate) async fn node_models(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let node = match lookup_node(&state, &name) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    let timeout = node.timeout_s.clamp(5.0, 30.0);
    match forward_worker(&name, &node, "GET", "/models", Vec::new(), timeout).await {
        Ok((status, body)) => {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(code, &attach_node(body, &name))
        }
        Err(resp) => resp,
    }
}

/// `POST /admin/nodes/{name}/download/plan` (strictly dry-run)
pub(crate) async fn node_download_plan(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let node = match lookup_node(&state, &name) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    let Ok(mut payload) = crate::safe_json::parse_bounded_json_object(&body, 1024 * 1024) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": "invalid JSON", "code": "invalid_request"}}),
        );
    };
    // Strictly dry-run: strip any download/confirmed flags before forwarding.
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("download".to_string(), json!(false));
        obj.insert("schedule".to_string(), json!(false));
        obj.remove("confirmed");
    }
    let forward_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let timeout = node.timeout_s.clamp(10.0, 60.0);
    match forward_worker(&name, &node, "POST", "/models/plan", forward_bytes, timeout).await {
        Ok((status, resp_body)) => {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(code, &attach_node(resp_body, &name))
        }
        Err(resp) => resp,
    }
}

/// `POST /admin/nodes/{name}/download` (requires explicit `confirmed: true`)
pub(crate) async fn node_download(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let node = match lookup_node(&state, &name) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    let Ok(payload) = crate::safe_json::parse_bounded_json_object(&body, 1024 * 1024) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": "invalid JSON", "code": "invalid_request"}}),
        );
    };
    if payload.get("confirmed").and_then(Value::as_bool) != Some(true) {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {
                "message": "explicit user confirmation required (set confirmed: true after reviewing dry-run plan)",
                "code": "confirmation_required"
            }}),
        );
    }
    let repo = payload
        .get("repo")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let model_name = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let schedule = payload
        .get("schedule")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    state.events.emit_fields(
        DOWNLOAD_STARTED,
        EventFields::new()
            .node(Some(name.clone()))
            .model(model_name.clone()),
        json!({"repo": repo, "schedule": schedule}),
    );

    let forward_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let timeout = node.timeout_s.max(60.0);
    match forward_worker(
        &name,
        &node,
        "POST",
        "/models/download",
        forward_bytes,
        timeout,
    )
    .await
    {
        Ok((status, resp_body)) => {
            let out_model = resp_body
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(model_name);
            if (200..300).contains(&status) {
                let is_sched = resp_body
                    .get("scheduled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let ev = if is_sched {
                    DOWNLOAD_SCHEDULED
                } else {
                    DOWNLOAD_COMPLETED
                };
                state.events.emit_fields(
                    ev,
                    EventFields::new()
                        .node(Some(name.clone()))
                        .model(out_model),
                    json!({
                        "repo": repo,
                        "scheduled": is_sched,
                        "registered": resp_body.get("registered").and_then(Value::as_bool).unwrap_or(false),
                        "size_gib": resp_body.get("size_gib"),
                    }),
                );
            } else {
                state.events.emit_fields(
                    DOWNLOAD_FAILED,
                    EventFields::new().node(Some(name.clone())).model(out_model),
                    json!({"repo": repo, "status": status}),
                );
            }
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            json_response(code, &attach_node(resp_body, &name))
        }
        Err(resp) => {
            state.events.emit_fields(
                DOWNLOAD_FAILED,
                EventFields::new()
                    .node(Some(name.clone()))
                    .model(model_name),
                json!({"repo": repo, "error": "worker request failed"}),
            );
            resp
        }
    }
}
