// gateway/src/protocols/media.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenAI-compatible generative media, 3D, video, and speech proxy handlers:
//! - `POST /v1/images/generations` (`Modality::ImageOut`)
//! - `POST /v1/3d/generations` (`Modality::Mesh3dOut`, JSON text-to-3D + multipart image-to-3D, binary `.glb`/`.obj`/`.ply` or JSON passthrough)
//! - `POST /v1/videos/generations` (`Modality::VideoOut`, JSON text-to-video + multipart image-to-video)
//! - `POST /v1/audio/speech` (`Modality::AudioOut`, binary audio reply passthrough)
//! - `POST /v1/audio/transcriptions` and `POST /v1/audio/translations`
//!   (`Modality::AudioIn`, supporting binary `multipart/form-data` uploads
//!   without corrupting audio bytes as well as `application/json` payloads).

use axum::body::Body;
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use bytes::{Bytes, BytesMut};
use serde_json::{json, Value};

use crate::error::GatewayError;
use crate::events::{self, EventFields};
use crate::node_failover;
use crate::proxy;
use crate::state::AppState;

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;

/// Media modality marker injected into an internal routing JSON envelope so
/// `extract_request_facets` enforces a strict Tier-1 modality gate (`image_out`,
/// `audio_in`, `audio_out`) during `auto` model selection.
pub const INTERNAL_MEDIA_MODALITY_KEY: &str = "__locaility_media_modality";

/// Build the sub-router mounting all `/v1/{images,3d,videos,audio}/*` generative media routes.
pub fn media_router() -> Router<AppState> {
    Router::new()
        .route("/v1/images/generations", post(handle_images_generations))
        .route("/v1/3d/generations", post(handle_3d_generations))
        .route("/v1/videos/generations", post(handle_videos_generations))
        .route(
            "/v1/audio/transcriptions",
            post(handle_audio_transcriptions),
        )
        .route("/v1/audio/translations", post(handle_audio_transcriptions))
        .route("/v1/audio/speech", post(handle_audio_speech))
}

/// POST `/v1/images/generations`
pub async fn handle_images_generations(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle_json_media_route(&state, uri.path(), headers, body, "image_out", "prompt").await
}

/// POST `/v1/3d/generations` (`Modality::Mesh3dOut`, text-to-3D JSON or image-to-3D multipart)
pub async fn handle_3d_generations(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if ct.to_ascii_lowercase().starts_with("multipart/form-data") {
        return handle_multipart_media_route(
            &state,
            uri.path(),
            headers,
            body,
            &ct,
            "mesh_3d_out",
            "[multipart image-to-3D upload]",
        )
        .await;
    }
    handle_json_media_route(&state, uri.path(), headers, body, "mesh_3d_out", "prompt").await
}

/// POST `/v1/videos/generations` (`Modality::VideoOut`, text-to-video JSON or image-to-video multipart)
pub async fn handle_videos_generations(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if ct.to_ascii_lowercase().starts_with("multipart/form-data") {
        return handle_multipart_media_route(
            &state,
            uri.path(),
            headers,
            body,
            &ct,
            "video_out",
            "[multipart image-to-video upload]",
        )
        .await;
    }
    handle_json_media_route(&state, uri.path(), headers, body, "video_out", "prompt").await
}

/// POST `/v1/audio/speech`
pub async fn handle_audio_speech(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    handle_json_media_route(&state, uri.path(), headers, body, "audio_out", "input").await
}

/// POST `/v1/audio/transcriptions` and `/v1/audio/translations`
pub async fn handle_audio_transcriptions(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if ct.to_ascii_lowercase().starts_with("multipart/form-data") {
        return handle_multipart_media_route(
            &state,
            uri.path(),
            headers,
            body,
            &ct,
            "audio_in",
            "[multipart audio upload]",
        )
        .await;
    }
    handle_json_media_route(&state, uri.path(), headers, body, "audio_in", "prompt").await
}

const MAX_MEDIA_JSON_BYTES: usize = 16 * 1024 * 1024;

fn verify_resolved_media_modality(
    state: &AppState,
    resolved_model: &str,
    modality_token: &str,
) -> Result<(), Response> {
    let Some(req_mod) = crate::facets::Modality::parse(modality_token) else {
        return Ok(());
    };
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    if let Some(spec) = cfg.models.get(resolved_model) {
        let model_mods = crate::facets::effective_model_modalities(resolved_model, spec);
        if !crate::facets::model_satisfies_modalities(&model_mods, &[req_mod]) {
            let hint = crate::facets::modality_provisioning_hint(&[req_mod]);
            return Err(GatewayError::invalid_request(format!(
                "model '{resolved_model}' does not satisfy required modality '{}' for this media endpoint{hint}",
                req_mod.as_str()
            ))
            .into_response());
        }
    }
    Ok(())
}

async fn handle_json_media_route(
    state: &AppState,
    path: &str,
    headers: HeaderMap,
    body: Bytes,
    modality_token: &str,
    prompt_field: &str,
) -> Response {
    let mut body_json =
        match crate::safe_json::parse_bounded_json_object(&body, MAX_MEDIA_JSON_BYTES) {
            Ok(val) => val,
            Err(msg) => return GatewayError::invalid_request(msg).into_response(),
        };
    let mut raw = Bytes::from(serde_json::to_vec(&body_json).unwrap_or_default());
    let secrets_redacted = match proxy::apply_secret_guard(state, &mut body_json) {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    // Build an internal routing envelope that defaults omitted `model` to `"auto"`
    // and enforces a strict Tier-1 modality gate (`image_out` / `audio_out` / `audio_in`).
    let requested_model = body_json
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let prompt_text = body_json
        .get(prompt_field)
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut routing_env = body_json.clone();
    if let Some(obj) = routing_env.as_object_mut() {
        if requested_model.is_none() {
            obj.insert("model".to_string(), Value::String("auto".to_string()));
        }
        if !prompt_text.is_empty() && !obj.contains_key("prompt") {
            obj.insert("prompt".to_string(), Value::String(prompt_text.to_string()));
        }
        obj.insert(
            INTERNAL_MEDIA_MODALITY_KEY.to_string(),
            Value::String(modality_token.to_string()),
        );
    }

    let target = match proxy::resolve_model_and_rewrite(state, &headers, &mut routing_env) {
        Ok(t) => t,
        Err(err) => return err.into_response(),
    };
    if let Err(resp) = verify_resolved_media_modality(state, &target.model, modality_token) {
        return resp;
    }
    let model = target.model.clone();
    if requested_model.as_deref() != Some(model.as_str()) || secrets_redacted > 0 {
        if let Some(obj) = body_json.as_object_mut() {
            obj.insert("model".to_string(), Value::String(model.clone()));
        }
        raw = Bytes::from(serde_json::to_vec(&body_json).unwrap_or_default());
    }

    forward_media_payload(
        state,
        path,
        headers,
        raw,
        Some(body_json),
        None,
        target,
        secrets_redacted,
    )
    .await
}

async fn handle_multipart_media_route(
    state: &AppState,
    path: &str,
    headers: HeaderMap,
    body: Bytes,
    content_type: &str,
    modality_token: &str,
    default_label: &str,
) -> Response {
    if body.is_empty() {
        return GatewayError::invalid_request("empty multipart request body").into_response();
    }
    let Some(boundary) = extract_multipart_boundary(content_type) else {
        return GatewayError::invalid_request("multipart/form-data missing boundary parameter")
            .into_response();
    };
    let meta = inspect_multipart_fields(&body, boundary.as_bytes());
    let mut routing_env = json!({
        "model": meta.model.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("auto"),
        "prompt": meta.prompt.as_deref().unwrap_or(""),
        INTERNAL_MEDIA_MODALITY_KEY: modality_token,
    });
    let target = match proxy::resolve_model_and_rewrite(state, &headers, &mut routing_env) {
        Ok(t) => t,
        Err(err) => return err.into_response(),
    };
    if let Err(resp) = verify_resolved_media_modality(state, &target.model, modality_token) {
        return resp;
    }
    let resolved_model = target.model.clone();
    let raw = if meta.model.as_deref().map(str::trim) != Some(resolved_model.as_str()) {
        rewrite_multipart_model_field(&body, boundary.as_bytes(), &resolved_model)
    } else {
        body
    };
    let prompt_label = meta
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_label);
    let meta_json = json!({
        "model": resolved_model,
        "prompt": prompt_label,
    });
    forward_media_payload(
        state,
        path,
        headers,
        raw,
        Some(meta_json),
        Some(boundary),
        target,
        0,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn forward_media_payload(
    state: &AppState,
    path: &str,
    headers: HeaderMap,
    mut raw: Bytes,
    mut json_opt: Option<Value>,
    multipart_boundary: Option<String>,
    target: crate::pools::ResolvedTarget,
    secrets_redacted: usize,
) -> Response {
    let mut model = target.model;
    let record_env = json_opt.clone().unwrap_or_else(|| json!({"model": model}));
    let hint = crate::lb::extract_routing_hint(&headers, &record_env, &state.lb.config());
    let mut record = proxy::init_usage_record(&headers, &record_env, &model, path, false);
    if record.reason.is_none() {
        record.reason = target.routing_source.map(|s| s.as_str().to_string());
    }
    let task_req = proxy::extract_task_request(&headers);
    let request_id = proxy::new_request_id();
    let callback_url = proxy::extract_callback_url_validated(state, &headers);
    let queue_guard = proxy::enqueue_queued_prompt(
        state,
        &request_id,
        &model,
        path,
        &record,
        task_req.as_ref(),
        &record_env,
        &headers,
    );
    let prompt_uuid = queue_guard.prompt_uuid().to_string();

    let (mut dispatch, _guard, inference_started) = match proxy::acquire_dispatch_for_request(
        state,
        &model,
        &mut record,
        task_req.as_ref(),
        &request_id,
        callback_url.as_deref(),
        None,
        Some(&hint),
    )
    .await
    {
        Ok(triple) => triple,
        Err(resp) => return resp,
    };
    if target.pool_overflowed {
        dispatch.route_kind = crate::lb::ROUTE_POOL_OVERFLOW;
    }
    state.scheduler.note_slot_user(
        &dispatch.slot_name,
        record.agent.as_deref(),
        task_req.as_ref().map(|t| t.id.as_str()),
    );
    let mut in_flight = proxy::InFlightGuard::new(
        state,
        dispatch.slot_name.clone(),
        record.clone(),
        inference_started,
    )
    .with_queue(request_id.clone(), queue_guard);

    let (free, queued) = proxy::scheduler_counts(&state.scheduler);
    state.events.emit_fields(
        events::TASK_STARTED,
        EventFields::new()
            .slot(Some(dispatch.slot_name.clone()))
            .node(Some(state.scheduler.slot_node(&dispatch.slot_name)))
            .model(Some(model.as_str()))
            .task(record.task_id.clone())
            .request(Some(request_id.as_str()))
            .counts(free, queued),
        json!({ "endpoint": path, "stream": false }),
    );

    if let (Some(ref bnd), Some(api_m)) = (&multipart_boundary, dispatch.api_model.as_deref()) {
        if !api_m.is_empty() && api_m != model {
            raw = rewrite_multipart_model_field(&raw, bnd.as_bytes(), api_m);
        }
    } else if multipart_boundary.is_none() {
        if let Some(ref mut jb) = json_opt {
            if let Some(rewritten) =
                proxy::rewrite_api_model(jb, dispatch.api_model.as_deref(), &model)
            {
                raw = rewritten;
            }
        }
    }

    let live_prompt =
        proxy::live_enabled(state).then(|| serde_json::to_string(&record_env).unwrap_or_default());
    in_flight.begin_live(state, &dispatch, &model, &task_req, live_prompt, &headers);

    let (resp, mut dispatch, inference_started, failed_over_slot) =
        match node_failover::send_with_failover(
            state,
            &dispatch,
            &mut record,
            task_req.as_ref(),
            &mut model,
            target.pool.as_deref(),
            Some(&hint),
            path,
            &raw,
            &headers,
            false,
            inference_started,
            &mut in_flight,
        )
        .await
        {
            Ok(sent) => sent,
            Err(err_resp) => {
                in_flight.disarm_and_clear_live();
                let node = state.scheduler.slot_node(&dispatch.slot_name);
                proxy::emit_task_outcome(
                    &state.events,
                    &state.scheduler,
                    &record,
                    Some(&node),
                    &request_id,
                    callback_url.as_deref(),
                    true,
                );
                return err_resp;
            }
        };

    let status = resp.status();
    let mut resp_headers = proxy::build_locaility_headers(Some(resp.headers()), &model, &dispatch);
    crate::lb::stamp_lb_headers(
        &mut resp_headers,
        dispatch.route_kind,
        target.pool.as_deref(),
        target.resolved_via_alias_or_pool.then_some(model.as_str()),
    );
    if let Some(src) = target.routing_source {
        if let Ok(hv) = HeaderValue::from_str(src.as_str()) {
            let _ = resp_headers.insert("X-LOCAILITY-Routing-Source", hv);
        }
    }
    if let Some(ref slot) = failed_over_slot {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Failover",
            HeaderValue::from_str(&format!("{slot}->{}", dispatch.slot_name))
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
    }
    if secrets_redacted > 0 {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Secrets-Redacted",
            HeaderValue::from(secrets_redacted),
        );
    }

    let (payload, collect_failed_slot) = match node_failover::collect_or_failover(
        state,
        resp,
        &mut dispatch,
        &mut record,
        task_req.as_ref(),
        &mut model,
        target.pool.as_deref(),
        Some(&hint),
        path,
        &raw,
        &headers,
        inference_started,
        failed_over_slot.is_none(),
        &mut in_flight,
    )
    .await
    {
        Ok(res) => res,
        Err(err_resp) => {
            in_flight.disarm_and_clear_live();
            let node = state.scheduler.slot_node(&dispatch.slot_name);
            proxy::emit_task_outcome(
                &state.events,
                &state.scheduler,
                &record,
                Some(&node),
                &request_id,
                callback_url.as_deref(),
                true,
            );
            return err_resp;
        }
    };
    let live_req_id = in_flight.live_req_id();
    if let Some(ref failed_slot) = collect_failed_slot {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Failover",
            HeaderValue::from_str(&format!("{failed_slot}->{}", dispatch.slot_name))
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
    }

    proxy::absorb_usage(&payload, &mut record);
    if record.status.is_none() {
        record.status = Some(i64::from(status.as_u16()));
    }
    if record.outcome.is_none() {
        record.outcome = Some(if status.is_success() { "ok" } else { "error" }.to_string());
    }
    record.latency_ms = Some(inference_started.elapsed().as_millis() as i64);
    crate::lb::record_usage_feedback(
        &state.lb,
        &dispatch.slot_name,
        &model,
        &record,
        record.status.is_some_and(|s| s >= 500),
    );
    let task_id = record.task_id.clone();
    let node = state.scheduler.slot_node(&dispatch.slot_name);
    proxy::emit_task_outcome(
        &state.events,
        &state.scheduler,
        &record,
        Some(&node),
        &request_id,
        callback_url.as_deref(),
        record.status.is_some_and(|s| s >= 400),
    );
    state.usage.append_record(record).await;
    if proxy::live_enabled(state) {
        if status.is_success() {
            let resp_ct = resp_headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
            let summary = crate::live::summarize_media_output(path, resp_ct, &payload);
            state
                .live
                .finish_request_if(&dispatch.slot_name, live_req_id, Some(summary));
        } else if let Some(id) = live_req_id {
            state.live.remove_slot_if(&dispatch.slot_name, Some(id));
        }
    }
    in_flight.finish_queue_tracking(status.as_u16() < 400);
    state.scheduler.release(&dispatch.slot_name);
    if let Some(task) = task_id {
        proxy::finalize_task_hold(state, &task, &dispatch.slot_name).await;
    }
    if let Ok(hv) = HeaderValue::from_str(&prompt_uuid) {
        let _ = resp_headers.insert("X-LOCAILITY-Prompt-Id", hv);
    }

    let mut out = match Response::builder().status(status).body(Body::from(payload)) {
        Ok(r) => r,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    *out.headers_mut() = resp_headers;
    out
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MultipartAudioFields {
    pub model: Option<String>,
    pub prompt: Option<String>,
}

/// Extract the `boundary=...` parameter from a `multipart/form-data` `Content-Type`.
pub(crate) fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for seg in content_type.split(';').skip(1) {
        let trimmed = seg.trim();
        let (k, v) = trimmed.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("boundary") {
            let unquoted = v.trim().trim_matches('"').trim();
            if !unquoted.is_empty() && unquoted.len() <= 200 {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_part_field_name(headers_bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(headers_bytes).ok()?;
    for line in text.lines() {
        let (name, rest) = line.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("content-disposition") {
            continue;
        }
        for param in rest.split(';').skip(1) {
            if let Some((pk, pv)) = param.trim().split_once('=') {
                if pk.trim().eq_ignore_ascii_case("name") {
                    return Some(pv.trim().trim_matches('"').to_string());
                }
            }
        }
    }
    None
}

/// Scan `multipart/form-data` parts as raw bytes to read optional `model` and
/// `prompt` text fields without touching binary `file` upload bytes.
pub(crate) fn inspect_multipart_fields(body: &[u8], boundary: &[u8]) -> MultipartAudioFields {
    let mut delim = Vec::with_capacity(boundary.len() + 2);
    delim.extend_from_slice(b"--");
    delim.extend_from_slice(boundary);
    let mut out = MultipartAudioFields::default();

    let mut pos = match find_subslice(body, &delim) {
        Some(i) => i + delim.len(),
        None => return out,
    };
    while pos < body.len() {
        if body[pos..].starts_with(b"--") {
            break;
        }
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        } else if body[pos..].starts_with(b"\n") {
            pos += 1;
        }
        let next_rel = find_subslice(&body[pos..], &delim);
        let part_end = next_rel.map_or(body.len(), |r| pos + r);
        let part = &body[pos..part_end];

        let (hdr_len, sep_len) = if let Some(h) = find_subslice(part, b"\r\n\r\n") {
            (h, 4)
        } else if let Some(h) = find_subslice(part, b"\n\n") {
            (h, 2)
        } else {
            break;
        };
        if let Some(field_name) = parse_part_field_name(&part[..hdr_len]) {
            let mut val_bytes = &part[hdr_len + sep_len..];
            if let Some(stripped) = val_bytes.strip_suffix(b"\r\n") {
                val_bytes = stripped;
            } else if let Some(stripped) = val_bytes.strip_suffix(b"\n") {
                val_bytes = stripped;
            }
            if field_name == "model" && val_bytes.len() <= 256 {
                if let Ok(s) = std::str::from_utf8(val_bytes) {
                    out.model = Some(s.trim().to_string());
                }
            } else if field_name == "prompt" && val_bytes.len() <= 4096 {
                if let Ok(s) = std::str::from_utf8(val_bytes) {
                    out.prompt = Some(s.trim().to_string());
                }
            }
        }
        match next_rel {
            Some(r) => pos = pos + r + delim.len(),
            None => break,
        }
    }
    out
}

/// Replace (or insert) the `name="model"` form part in a `multipart/form-data`
/// payload while preserving binary file upload bytes bit-for-bit.
pub(crate) fn rewrite_multipart_model_field(
    body: &Bytes,
    boundary: &[u8],
    new_model: &str,
) -> Bytes {
    let mut delim = Vec::with_capacity(boundary.len() + 2);
    delim.extend_from_slice(b"--");
    delim.extend_from_slice(boundary);

    let Some(first_idx) = find_subslice(body, &delim) else {
        return body.clone();
    };
    let mut buf = BytesMut::with_capacity(body.len() + new_model.len() + 96);
    buf.extend_from_slice(&body[..first_idx]);

    let mut pos = first_idx + delim.len();
    let mut replaced = false;

    while pos <= body.len() {
        if body[pos..].starts_with(b"--") {
            if !replaced {
                buf.extend_from_slice(&delim);
                buf.extend_from_slice(
                    b"\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n",
                );
                buf.extend_from_slice(new_model.as_bytes());
                buf.extend_from_slice(b"\r\n");
            }
            buf.extend_from_slice(&delim);
            buf.extend_from_slice(&body[pos..]);
            return buf.freeze();
        }
        let line_break: &[u8] = if body[pos..].starts_with(b"\r\n") {
            pos += 2;
            b"\r\n"
        } else if body[pos..].starts_with(b"\n") {
            pos += 1;
            b"\n"
        } else {
            b"\r\n"
        };
        let Some(next_rel) = find_subslice(&body[pos..], &delim) else {
            buf.extend_from_slice(&delim);
            buf.extend_from_slice(line_break);
            buf.extend_from_slice(&body[pos..]);
            return buf.freeze();
        };
        let part = &body[pos..pos + next_rel];
        let hdr_opt = find_subslice(part, b"\r\n\r\n")
            .map(|h| (h, 4))
            .or_else(|| find_subslice(part, b"\n\n").map(|h| (h, 2)));
        let is_model_part = hdr_opt
            .and_then(|(h, _)| parse_part_field_name(&part[..h]))
            .is_some_and(|n| n == "model");

        buf.extend_from_slice(&delim);
        buf.extend_from_slice(line_break);
        if is_model_part {
            let (h, sep) = hdr_opt.unwrap_or((0, 0));
            buf.extend_from_slice(&part[..h + sep]);
            buf.extend_from_slice(new_model.as_bytes());
            buf.extend_from_slice(line_break);
            replaced = true;
        } else {
            buf.extend_from_slice(part);
        }
        pos = pos + next_rel + delim.len();
    }
    buf.freeze()
}
