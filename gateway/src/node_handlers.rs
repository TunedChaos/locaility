// gateway/src/node_handlers.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP request handlers for locaility-node (Mode A worker node).
//! Extracted from node.rs to keep that module within the line limit; the
//! shared state, response helpers, and auth guards live in crate::node.

use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::config::{ModelSpec, SlotConfig};
use crate::node::{
    json_reply, reply, rewrite_advertise_url, signature_guard, unauthorized, NodeState,
    MAX_REQUEST_BYTES,
};
use crate::runtime;

pub(crate) async fn health(State(state): State<NodeState>) -> Response {
    let guard = state.rt.lock().await;
    let slots = runtime::slots_or_default(&guard.cfg);
    reply(
        &state,
        StatusCode::OK,
        json!({"status": "ok", "runtime": guard.cfg.runtime, "slots": slots.len()}),
    )
}

pub(crate) async fn hardware_info(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    let headers = req.headers();
    if let Some(resp) = unauthorized(&state, headers, "/hardware") {
        return resp;
    }
    if let Some(resp) = signature_guard(
        &state,
        req.method().as_str(),
        req.uri(),
        headers,
        &[],
        "/hardware",
    )
    .await
    {
        return resp;
    }
    let gpus = crate::hardware::detect_gpus_json();
    let gpu_count = gpus.len();
    reply(
        &state,
        StatusCode::OK,
        json!({
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "cpu_count": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            "gpus": gpus,
            "gpu_count": gpu_count,
        }),
    )
}

pub(crate) async fn slots_info(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    let headers = req.headers();
    if let Some(resp) = unauthorized(&state, headers, "/slots") {
        return resp;
    }
    if let Some(resp) = signature_guard(
        &state,
        req.method().as_str(),
        req.uri(),
        headers,
        &[],
        "/slots",
    )
    .await
    {
        return resp;
    }
    let guard = state.rt.lock().await;
    let assignments = guard.assignments().await;
    let slots: Vec<Value> = runtime::slots_or_default(&guard.cfg)
        .into_iter()
        .map(
            |s| json!({"name": s.name, "role": s.role, "memory_gib": s.memory_gib, "gpus": s.gpus}),
        )
        .collect();
    reply(
        &state,
        StatusCode::OK,
        json!({"slots": slots, "assignments": assignments}),
    )
}

pub(crate) async fn load_slot(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    if let Some(resp) = unauthorized(&state, headers, "/load") {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
            );
        }
    };
    if let Some(resp) = signature_guard(
        &state,
        parts.method.as_str(),
        &parts.uri,
        headers,
        &body_bytes,
        "/load",
    )
    .await
    {
        return resp;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body_bytes) else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "invalid JSON", "code": "invalid_request"}}),
        );
    };
    let Some(model) = payload
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "load requires 'model' and 'slot'", "code": "invalid_request"}}),
        );
    };
    let Some(slot) = payload
        .get("slot")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "load requires 'model' and 'slot'", "code": "invalid_request"}}),
        );
    };
    let mut guard = state.rt.lock().await;
    if let Some(slot_val) = payload.get("slot_spec").filter(|v| v.is_object()) {
        if !guard.cfg.slots.iter().any(|s| s.name == slot) {
            if let Ok(mut spec) = serde_json::from_value::<SlotConfig>(slot_val.clone()) {
                spec.name = slot.to_string();
                guard.cfg.slots.push(spec);
            }
        }
    }
    if let Some(model_val) = payload.get("model_spec").filter(|v| v.is_object()) {
        if !guard.cfg.models.contains_key(model) {
            if let Ok(mut spec) = serde_json::from_value::<ModelSpec>(model_val.clone()) {
                spec.raw = model_val.clone();
                guard.cfg.models.insert(model.to_string(), spec);
            }
        }
    }
    match guard.load_slot(model, slot, false).await {
        Ok(target) => {
            let url = rewrite_advertise_url(&target.url, state.advertise_host.as_deref());
            let api_model = target.api_model.unwrap_or_else(|| model.to_string());
            reply(
                &state,
                StatusCode::OK,
                json!({"url": url, "api_model": api_model, "model": model, "slot": slot}),
            )
        }
        Err(e) => json_reply(
            StatusCode::BAD_GATEWAY,
            json!({"error": {"message": e, "code": "backend_error"}}),
        ),
    }
}

pub(crate) async fn unload_slot(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    if let Some(resp) = unauthorized(&state, headers, "/unload") {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
            );
        }
    };
    if let Some(resp) = signature_guard(
        &state,
        parts.method.as_str(),
        &parts.uri,
        headers,
        &body_bytes,
        "/unload",
    )
    .await
    {
        return resp;
    }
    let payload: Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
    let model = payload.get("model").and_then(Value::as_str);
    let slot = payload
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or("slot1");
    let guard = state.rt.lock().await;
    match guard.unload_slot(model, slot).await {
        Ok(()) => reply(&state, StatusCode::OK, json!({"ok": true})),
        Err(e) => json_reply(
            StatusCode::BAD_GATEWAY,
            json!({"error": {"message": e, "code": "backend_error"}}),
        ),
    }
}

pub(crate) async fn down_all(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    // Verify against the ACTUAL body bytes (may be empty or "{}"): the Python
    // coordinator sends "{}" here, so parity requires hashing what arrived.
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    if let Some(resp) = unauthorized(&state, headers, "/down") {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
            );
        }
    };
    if let Some(resp) = signature_guard(
        &state,
        parts.method.as_str(),
        &parts.uri,
        headers,
        &body_bytes,
        "/down",
    )
    .await
    {
        return resp;
    }
    let guard = state.rt.lock().await;
    guard.down();
    reply(&state, StatusCode::OK, json!({"ok": true}))
}
