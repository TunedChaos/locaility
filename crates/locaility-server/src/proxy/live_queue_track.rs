// crates/locaility-server/src/proxy/live_queue_track.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live-view and durable `QueueStore` prompt tracking helpers for `/v1/*` proxy
//! requests.

use serde_json::Value;

use crate::mode_display::{
    extract_prompt_id_header, extract_request_urgency, slot_mode_and_runtime,
};

fn is_multipart_binary_upload(headers: &axum::http::HeaderMap, endpoint: &str) -> bool {
    if !matches!(
        endpoint.trim(),
        "/v1/audio/transcriptions"
            | "/v1/audio/translations"
            | "/v1/3d/generations"
            | "/v1/videos/generations"
    ) {
        return false;
    }
    headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("multipart/form-data"))
}

/// Record a sanitized, model-resolved prompt into `QueueStore` before acquiring a slot (issue #45).
#[allow(clippy::too_many_arguments)]
pub fn enqueue_queued_prompt(
    state: &crate::state::AppState,
    request_id: &str,
    model: &str,
    endpoint: &str,
    record: &crate::usage::UsageRecord,
    task_req: Option<&crate::task_holds::TaskRequest>,
    body_json: &Value,
    headers: &axum::http::HeaderMap,
) -> crate::queue_store::QueueGuard {
    let serialized = serde_json::to_string(body_json).unwrap_or_default();
    let (latest, full) = crate::live::prompt_parts(&serialized);
    let (step, steps_declared) = task_req.map_or((None, None), |t| (t.step, t.steps_declared));
    let urgency = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        extract_request_urgency(headers, &cfg)
    };
    state
        .queue_store
        .record_request_urgency(request_id, &urgency);
    let agent = record
        .agent
        .clone()
        .unwrap_or_else(|| "unknown".to_string());
    let preview = latest.trim().to_string();
    let prompt_uuid = crate::queue_store::completion::derive_prompt_uuid(
        extract_prompt_id_header(headers),
        &agent,
        endpoint,
        record.task_id.as_deref(),
        step,
        &full,
        &preview,
    );
    let mut rec = crate::queue_store::QueuedPromptRecord::new(
        request_id.to_string(),
        model.to_string(),
        endpoint.to_string(),
        agent,
        record.task_id.clone(),
        step,
        steps_declared,
        preview,
        full,
    );
    rec.prompt_uuid = prompt_uuid;
    if !is_multipart_binary_upload(headers, endpoint) && !serialized.is_empty() {
        rec.replay_body = Some(serialized);
    }
    state.queue_store.enqueue_guarded(rec)
}

/// Start live-view tracking for a request the backend just accepted (issue #17).
pub fn start_live_tracking(
    state: &crate::state::AppState,
    dispatch: &crate::scheduler::Dispatch,
    model: &str,
    task_req: &Option<crate::task_holds::TaskRequest>,
    prompt_text: &str,
    headers: &axum::http::HeaderMap,
) -> u64 {
    let (task, step, steps_declared) = match task_req.as_ref() {
        Some(t) => (Some(t.id.clone()), t.step, t.steps_declared),
        None => (None, None, None),
    };
    let round = task_req
        .as_ref()
        .and_then(|t| state.task_holds.rounds_for(&t.id, &dispatch.slot_name))
        .unwrap_or(0);
    let node = state.scheduler.slot_node(&dispatch.slot_name);
    let device = state.scheduler.slot_device(&dispatch.slot_name);
    let (exec_mode, runtime, urgency) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        let (m, r) = slot_mode_and_runtime(&cfg, &dispatch.slot_name, &device, Some(model));
        (m, r, extract_request_urgency(headers, &cfg))
    };
    state.live.start_request(
        &dispatch.slot_name,
        crate::live::StartMeta {
            model,
            task,
            step,
            steps_declared,
            round,
            node: &node,
            device: &device,
            execution_mode: &exec_mode,
            runtime: &runtime,
            urgency: &urgency,
            prompt: prompt_text,
        },
    )
}
