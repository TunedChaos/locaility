// crates/locaility-server/src/admin/admin_tasks.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin endpoints for persistent task holds: explicit slot holds, heartbeats,
//! single-task release, and release-all.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::admin::authorized;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;
use crate::task_holds::TaskRequest;

/// POST /admin/tasks/{id}/hold: atomically claim idle slots for `task` without
/// loading a model (for exclusive local GPU work such as `locaility bench speed`).
/// Returns 200 with `{"task", "held"}` or 409 Conflict if any target slot is
/// busy or held by another task.
pub async fn hold(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task): Path<String>,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let task = task.trim().to_string();
    if task.is_empty() {
        return GatewayError::invalid_request("task id must not be empty").into_response();
    }
    let payload: Value = if body.is_empty() {
        json!({})
    } else {
        match crate::safe_json::parse_bounded_json_object(&body, 256 * 1024) {
            Ok(v) => v,
            Err(msg) if msg == "request body is not a JSON object" => {
                return GatewayError::invalid_request("request body must be a JSON object")
                    .into_response();
            }
            Err(_) => {
                return GatewayError::invalid_request("request body is not valid JSON")
                    .into_response();
            }
        }
    };
    let slots: Option<Vec<String>> = match payload.get("slots") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => {
            let mut names = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return GatewayError::invalid_request(
                        "slots entries must be non-empty strings",
                    )
                    .into_response();
                };
                names.push(s.to_string());
            }
            Some(names)
        }
        Some(_) => {
            return GatewayError::invalid_request("slots must be an array of slot names")
                .into_response();
        }
    };
    let local_only = payload
        .get("local_only")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let pid = payload
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let steps_declared = payload
        .get("steps")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0);

    let claimed = match state
        .scheduler
        .claim_idle_slots(&task, slots.as_deref(), local_only)
    {
        Ok(c) => c,
        Err(msg) => {
            return json_response(
                StatusCode::CONFLICT,
                &json!({"error": {"code": "slot_busy", "message": msg}}),
            );
        }
    };

    let req = TaskRequest {
        id: task.clone(),
        pid,
        steps_declared,
        step: Some(0),
    };
    for (slot_name, model) in &claimed {
        if let Err(e) = state
            .task_holds
            .bind(&task, slot_name, model.as_deref().unwrap_or(""), &req)
            .await
        {
            let _ = state.task_holds.release(&task).await;
            state.scheduler.release_task_hold(&task);
            return GatewayError::internal(e).into_response();
        }
    }
    let held: Vec<String> = claimed.into_iter().map(|(name, _)| name).collect();
    json_response(StatusCode::OK, &json!({"task": task, "held": held}))
}

/// POST /admin/tasks/{id}/release: end a task hold explicitly. Clears the
/// persistent hold and the scheduler's claim on its slot(s).
pub async fn release(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task): Path<String>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.task_holds.release(&task).await {
        Ok(freed) => {
            // Always release in-memory claims even if persistent rows were
            // already absent.
            for (task_id, _slot) in &freed {
                state.scheduler.release_task_hold(task_id);
            }
            state.scheduler.release_task_hold(&task);
            state.queue_store.mark_interrupted_task_complete(&task);
            state.scheduler.wake();
            json_response(StatusCode::OK, &json!({"released": freed, "task": task}))
        }
        Err(e) => GatewayError::internal(e).into_response(),
    }
}

/// POST /admin/tasks/{id}/heartbeat: refresh a remote task's hold so it does
/// not expire. Returns whether a hold was refreshed.
pub async fn heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(task): Path<String>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.task_holds.heartbeat(&task).await {
        Ok(true) => json_response(StatusCode::OK, &json!({"task": task, "heartbeated": true})),
        Ok(false) => json_response(
            StatusCode::NOT_FOUND,
            &json!({"task": task, "heartbeated": false, "error": "no such task hold"}),
        ),
        Err(e) => GatewayError::internal(e).into_response(),
    }
}

/// POST /admin/tasks/release-all: end every task hold. Used by `llm-use down`,
/// which unloads everything and must not leave slot claims behind.
pub async fn release_all(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.task_holds.release_all().await {
        Ok(freed) => {
            let mut n = 0usize;
            for (task_id, _slot) in &freed {
                n += state.scheduler.release_task_hold(task_id).len();
            }
            state.scheduler.wake();
            json_response(
                StatusCode::OK,
                &json!({"released": freed.len(), "claims_cleared": n}),
            )
        }
        Err(e) => GatewayError::internal(e).into_response(),
    }
}
