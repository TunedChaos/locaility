// gateway/src/node/node_handlers.rs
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
    let (runtime_name, worker_uuid, slots_len, loaded_slots, base_url, hw_fp) = {
        let guard = state.rt.lock().await;
        let slots = runtime::slots_or_default(&guard.cfg);
        let assignments = guard.assignments().await;
        let fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&guard.cfg, &[]);
        (
            guard.cfg.runtime.clone(),
            guard.cfg.host_uuid(),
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
    let summaries = crate::scorecard::cache::top_summaries_for_node_cached(
        &state.state_dir,
        "local",
        &hw_fp,
        3,
    );
    let facet_summaries = crate::scorecard::cache::top_facet_summaries_for_node_cached(
        &state.state_dir,
        "local",
        &hw_fp,
        2,
    );

    let active_rpc_shards = state.rpc.active_shard_count().await;
    let mut payload = json!({
        "status": "ok",
        "version": crate::kit::VERSION,
        "worker_uuid": worker_uuid,
        "runtime": runtime_name,
        "slots": slots_len,
        "loaded_slots": loaded_slots,
        "busy_slots": busy_slots,
        "active_rpc_shards": active_rpc_shards,
        "hardware_fingerprint": hw_fp,
    });
    if !summaries.is_empty() {
        payload["scorecard_summaries"] = json!(summaries);
    }
    if !facet_summaries.is_empty() {
        payload["facet_scorecard_summaries"] = json!(facet_summaries);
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
    let worker_uuid = guard.cfg.host_uuid();
    let hw_profile = guard.cfg.profile.clone().unwrap_or_default();
    let assignments = guard.assignments().await;
    let slots: Vec<Value> = runtime::slots_or_default(&guard.cfg)
        .into_iter()
        .map(|s| {
            let dev = crate::device::effective_device(&s, &hw_profile);
            let uuid = s.uuid.unwrap_or_else(|| {
                crate::slot_identity::deterministic_uuid("slot", &format!("worker:{}", s.name))
            });
            json!({
                "name": s.name,
                "uuid": uuid,
                "role": s.role,
                "device": dev,
                "memory_gib": s.memory_gib,
                "gpus": s.gpus,
            })
        })
        .collect();
    reply(
        &state,
        StatusCode::OK,
        json!({"worker_uuid": worker_uuid, "slots": slots, "assignments": assignments}),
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
    let incoming_isolated = payload
        .get("slot_spec")
        .filter(|v| v.is_object())
        .and_then(|v| serde_json::from_value::<SlotConfig>(v.clone()).ok())
        .map(|s| crate::device::isolated_slot(&s));
    let initial_lock_key = match incoming_isolated {
        Some(true) => format!("slot:{slot}"),
        Some(false) => "__shared_gpu_router__".to_string(),
        None => {
            let guard = state.rt.lock().await;
            NodeState::lock_key_for_slot(&guard.cfg, slot)
        }
    };
    let mut _slot_guard = state.slot_lock(&initial_lock_key).lock_owned().await;
    let (rt_snap, switched, slot_is_cpu, final_lock_key) = {
        let mut guard = state.rt.lock().await;
        let switched = apply_load_slot_spec(&mut guard.cfg, slot, &payload);
        apply_load_model_spec(&mut guard.cfg, &state.state_dir, model, &payload);
        let is_cpu = runtime::slots_or_default(&guard.cfg)
            .iter()
            .find(|s| s.name == slot)
            .is_some_and(crate::device::explicit_cpu);
        let final_key = NodeState::lock_key_for_slot(&guard.cfg, slot);
        let _ = state.slot_lock(&final_key);
        let snap = runtime::NativeRuntime::new(guard.cfg.clone(), guard.state_dir.clone());
        (snap, switched, is_cpu, final_key)
    };
    if final_lock_key != initial_lock_key {
        drop(_slot_guard);
        _slot_guard = state.slot_lock(&final_lock_key).lock_owned().await;
    }
    if switched {
        let _shared_guard = if final_lock_key != "__shared_gpu_router__" {
            Some(state.slot_lock("__shared_gpu_router__").lock_owned().await)
        } else {
            None
        };
        let _ = rt_snap.unload_slot(None, slot).await;
    }
    if !slot_is_cpu {
        if let Some(reason) = crate::node_energy::load_block_reason(&state) {
            return json_reply(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": {"message": reason, "code": "ups_on_battery", "type": "gateway"}}),
            );
        }
    }
    match rt_snap.load_slot(model, slot, false).await {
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
    let lock_key = {
        let guard = state.rt.lock().await;
        NodeState::lock_key_for_slot(&guard.cfg, slot)
    };
    let _slot_guard = state.slot_lock(&lock_key).lock_owned().await;
    let rt_snap = {
        let guard = state.rt.lock().await;
        runtime::NativeRuntime::new(guard.cfg.clone(), guard.state_dir.clone())
    };
    match rt_snap.unload_slot(model, slot).await {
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
    let mut _slot_guards = Vec::new();
    for lk in state.all_slot_locks_sorted() {
        _slot_guards.push(lk.lock_owned().await);
    }
    state.rpc.stop_all().await;
    state.distributed.stop_all().await;
    let guard = state.rt.lock().await;
    guard.down();
    reply(&state, StatusCode::OK, json!({"ok": true}))
}

/// Upsert `slot_spec` from a coordinator `/load` payload into the worker's
/// live config. Returns `true` when an existing slot switched between shared
/// and isolated process mode so any stale assignment should be unloaded first.
fn apply_load_slot_spec(cfg: &mut crate::config::Config, slot: &str, payload: &Value) -> bool {
    let Some(slot_val) = payload.get("slot_spec").filter(|v| v.is_object()) else {
        return false;
    };
    let Ok(mut spec) = serde_json::from_value::<SlotConfig>(slot_val.clone()) else {
        return false;
    };
    spec.name = slot.to_string();
    if let Some(idx) = cfg.slots.iter().position(|s| s.name == slot) {
        let switched =
            crate::device::isolated_slot(&cfg.slots[idx]) != crate::device::isolated_slot(&spec);
        cfg.slots[idx] = spec;
        switched
    } else {
        cfg.slots.push(spec);
        false
    }
}

/// Upsert `model_spec` from a coordinator `/load` payload while preserving
/// worker-local or LAN-staged `.gguf` files when the coordinator's `source`
/// path points to a coordinator-only filesystem location.
fn apply_load_model_spec(
    cfg: &mut crate::config::Config,
    state_dir: &std::path::Path,
    model: &str,
    payload: &Value,
) {
    let Some(model_val) = payload.get("model_spec").filter(|v| v.is_object()) else {
        return;
    };
    let Ok(mut spec) = serde_json::from_value::<ModelSpec>(model_val.clone()) else {
        return;
    };
    spec.raw = model_val.clone();
    if !runtime::is_downloaded(&spec) {
        let existing_local = cfg
            .models
            .get(model)
            .filter(|m| runtime::is_downloaded(m))
            .and_then(|m| m.source.clone());
        let disk_local = existing_local.or_else(|| {
            crate::config::Config::load(&state_dir.join("config.json"))
                .ok()
                .and_then(|mut c| c.models.remove(model))
                .filter(runtime::is_downloaded)
                .and_then(|m| m.source)
        });
        let staged_fallback = disk_local.or_else(|| {
            let base = spec
                .source
                .as_deref()
                .and_then(|s| std::path::Path::new(s).file_name())
                .and_then(|f| f.to_str())
                .filter(|f| f.ends_with(".gguf"))?;
            let cand = state_dir.join("models").join("staged").join(base);
            cand.is_file().then(|| cand.display().to_string())
        });
        if let Some(local_src) = staged_fallback {
            spec.source = Some(local_src.clone());
            if let Some(obj) = spec.raw.as_object_mut() {
                obj.insert("source".to_string(), json!(local_src));
            }
        }
    }
    cfg.models.insert(model.to_string(), spec);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, ExecutionMode};

    #[test]
    fn load_payload_upserts_cpu_slot_and_resolves_staged_gguf() {
        let dir = crate::kit::test_env::unique_temp_dir("node-load-staged");
        let staged_dir = dir.join("models").join("staged");
        std::fs::create_dir_all(&staged_dir).unwrap();
        let staged_gguf = staged_dir.join("Qwen3-14B-Q4_K_M.gguf");
        std::fs::write(&staged_gguf, b"GGUF").unwrap();

        let mut cfg = Config::default();
        cfg.slots.push(SlotConfig {
            name: "worker-cpu".into(),
            role: "general".into(),
            memory_gib: 14.0,
            ..SlotConfig::default()
        });

        let payload = json!({
            "model": "qwen3-14b",
            "slot": "worker-cpu",
            "slot_spec": {
                "name": "worker-cpu",
                "role": "general",
                "device": "cpu",
                "execution_mode": "cpu",
                "memory_gib": 26.6,
                "max_concurrency": 1
            },
            "model_spec": {
                "source": "/coordinator/only/cache/Qwen3-14B-Q4_K_M.gguf",
                "size_gib": 8.38,
                "memory_gib": 11.58
            }
        });

        let switched = apply_load_slot_spec(&mut cfg, "worker-cpu", &payload);
        assert!(
            switched,
            "switching shared slot to isolated CPU must report true"
        );
        assert_eq!(cfg.slots[0].device.as_deref(), Some("cpu"));
        assert_eq!(cfg.slots[0].execution_mode, Some(ExecutionMode::Cpu));
        assert!(crate::device::explicit_cpu(&cfg.slots[0]));

        apply_load_model_spec(&mut cfg, &dir, "qwen3-14b", &payload);
        let resolved = cfg.models.get("qwen3-14b").expect("model inserted");
        assert_eq!(
            resolved.source.as_deref(),
            Some(staged_gguf.to_string_lossy().as_ref())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn per_slot_locks_allow_simultaneous_distinct_slots_and_keep_rt_unblocked() {
        let events = std::sync::Arc::new(crate::events::EventBus::new());
        let state = crate::node::test_state(events, None, Some("w1"));
        let cfg = Config {
            slots: vec![
                SlotConfig {
                    name: "worker-gpu-a".into(),
                    device: Some("gpu".into()),
                    ..SlotConfig::default()
                },
                SlotConfig {
                    name: "worker-gpu-b".into(),
                    device: Some("gpu".into()),
                    ..SlotConfig::default()
                },
                SlotConfig {
                    name: "worker-cpu".into(),
                    device: Some("cpu".into()),
                    execution_mode: Some(ExecutionMode::Cpu),
                    ..SlotConfig::default()
                },
            ],
            ..Config::default()
        };
        let key_cpu = crate::node::NodeState::lock_key_for_slot(&cfg, "worker-cpu");
        let key_gpu_a = crate::node::NodeState::lock_key_for_slot(&cfg, "worker-gpu-a");
        let key_gpu_b = crate::node::NodeState::lock_key_for_slot(&cfg, "worker-gpu-b");
        assert_eq!(
            key_gpu_a, key_gpu_b,
            "shared GPU router slots must share lock key"
        );
        assert_ne!(
            key_cpu, key_gpu_a,
            "isolated CPU slot must not share GPU router lock"
        );
        assert_eq!(
            crate::runtime::isolated_slot_port_offset(0, 1),
            1,
            "1-slot idx 0 isolated slot must bind backend_port + 1"
        );
        assert_eq!(
            crate::runtime::isolated_slot_port_offset(0, 2),
            2,
            "2-slot worker idx 0 isolated slot must bind backend_port + 2 (inside 18771..=18778)"
        );
        assert_eq!(crate::runtime::isolated_slot_port_offset(1, 2), 1);
        assert_eq!(crate::runtime::isolated_slot_port_offset(0, 3), 3);
        assert_eq!(
            crate::runtime::isolated_runtime_health_path("llamacpp"),
            "/models"
        );
        assert_eq!(
            crate::runtime::isolated_runtime_health_path("sdcpp"),
            "/v1/models"
        );
        for media_rt in ["whispercpp", "piper"] {
            assert_eq!(
                crate::runtime::isolated_runtime_health_path(media_rt),
                "/health",
                "{media_rt} warm-reuse probe must target /health"
            );
        }

        // Bind a temporary listener on `base + 1` to simulate an active or TIME_WAIT
        // socket on `worker-cpu`'s preferred port; `pick_isolated_slot_port` must
        // rotate cleanly inside `base + 1..=base + 7` without colliding with `base + 2`
        // (`idx == 0` isolated slot) or any reserved sibling port.
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let busy_port = held.local_addr().unwrap().port();
        let base_port = busy_port.saturating_sub(1);
        let picked =
            crate::runtime::pick_isolated_slot_port("127.0.0.1", base_port, 1, 2, &[base_port + 2]);
        assert_ne!(picked, busy_port, "must skip busy/TIME_WAIT preferred port");
        assert_ne!(picked, base_port, "must never pick shared GPU router port");
        assert_ne!(
            picked,
            base_port + 2,
            "must skip reserved sibling slot port"
        );
        assert!(
            picked >= base_port + 3 && picked <= base_port + 7,
            "rotated port {picked} must stay inside contiguous worker block {}..={}",
            base_port + 3,
            base_port + 7
        );
        drop(held);

        let g_cpu = state.slot_lock(&key_cpu).lock_owned().await;
        assert!(
            state.slot_lock(&key_gpu_a).try_lock_owned().is_ok(),
            "distinct GPU slot must not block while worker-cpu is loading"
        );
        assert!(
            state.rt.try_lock().is_ok(),
            "node runtime config lock must stay free for /health while a slot loads"
        );
        assert!(
            state.slot_lock(&key_cpu).try_lock_owned().is_err(),
            "same slot worker-cpu must serialize concurrent loads"
        );
        assert_eq!(state.all_slot_locks_sorted().len(), 2);
        drop(g_cpu);
    }
}
