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
    let (runtime_name, slots_len, loaded_slots, base_url, hw_fp) = {
        let guard = state.rt.lock().await;
        let slots = runtime::slots_or_default(&guard.cfg);
        let assignments = guard.assignments().await;
        let fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&guard.cfg, &[]);
        (
            guard.cfg.runtime.clone(),
            slots.len(),
            assignments.len(),
            guard.base_url(),
            fp,
        )
    };
    let busy_slots = if loaded_slots == 0 {
        0
    } else {
        let probe_url = format!("{}/slots", base_url.trim_end_matches('/'));
        match crate::http_client::get_json(&probe_url, &[], 0.5).await {
            Ok((200..=299, Value::Array(arr))) => arr
                .iter()
                .filter(|item| {
                    item.get("is_processing").and_then(Value::as_bool) == Some(true)
                        || item.get("state").and_then(Value::as_u64) == Some(1)
                })
                .count(),
            _ => loaded_slots,
        }
    };
    let state_dir = state.state_dir.clone();
    let fp_for_db = hw_fp.clone();
    let summaries = tokio::task::spawn_blocking(move || {
        crate::scorecard::store::open_readonly(&state_dir)
            .ok()
            .flatten()
            .and_then(|conn| {
                crate::scorecard::store::top_summaries_for_node(&conn, "local", &fp_for_db, 3).ok()
            })
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();

    let mut payload = json!({
        "status": "ok",
        "version": crate::kit::VERSION,
        "runtime": runtime_name,
        "slots": slots_len,
        "loaded_slots": loaded_slots,
        "busy_slots": busy_slots,
        "hardware_fingerprint": hw_fp,
    });
    if !summaries.is_empty() {
        payload["scorecard_summaries"] = json!(summaries);
    }
    reply(&state, StatusCode::OK, payload)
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
    // Issue #60: report the live hardware probe (TTL-cached) instead of the
    // old GPU-only JSON, so remote nodes see RAM totals and the probe time.
    let info = crate::hardware::detect_info().unwrap_or_else(|_| crate::hardware::detect(None));
    match serde_json::to_value(&info) {
        Ok(value) => reply(&state, StatusCode::OK, value),
        Err(_) => reply(&state, StatusCode::OK, json!({})),
    }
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
    let slot_is_cpu = runtime::slots_or_default(&guard.cfg)
        .iter()
        .find(|s| s.name == slot)
        .and_then(|s| s.device.as_deref())
        .is_some_and(|d| d.eq_ignore_ascii_case("cpu"));
    if !slot_is_cpu {
        if let Some(reason) = crate::node_energy::load_block_reason(&state) {
            return json_reply(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": {"message": reason, "code": "ups_on_battery", "type": "gateway"}}),
            );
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
        Err(e) => match e {
            // Issue #60: the node proved the model can never fit its memory;
            // answer 413 with the capacity payload so the caller (gateway
            // controller or CLI) can classify it without queueing.
            crate::runtime::LoadError::HardwareCapacity(cap) => json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {
                    "message": cap.message,
                    "code": "hardware_capacity_exceeded",
                    "type": "gateway",
                    "capacity": cap,
                }}),
            ),
            other => json_reply(
                StatusCode::BAD_GATEWAY,
                json!({"error": {"message": other.to_string(), "code": "backend_error"}}),
            ),
        },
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
