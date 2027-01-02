// crates/locaility-server/src/admin/admin_queue_retry.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin endpoints and in-process background replay engine for dashboard-forced
//! crash-recovered prompt retries (`POST /admin/queue/{request_id}/retry` and
//! `POST /admin/queue/retry`).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{json, Value};

use crate::admin::authorized;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::queue_store::{
    ClaimRetryOutcome, PromptStatus, QueueStore, QueuedPromptRecord, FORCED_RETRY_CLAIM_ID,
};
use crate::state::AppState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchRetryTarget {
    AllIncomplete,
    Ids(Vec<String>),
}

fn parse_optional_model_field(
    obj: &serde_json::Map<String, Value>,
) -> Result<Option<String>, GatewayError> {
    let Some(val) = obj.get("model") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(raw) = val.as_str() else {
        return Err(GatewayError::invalid_request("model must be a string"));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("original") {
        return Ok(None);
    }
    if trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        return Err(GatewayError::invalid_request(
            "model override must be <= 128 non-control characters",
        ));
    }
    Ok(Some(trimmed.to_string()))
}

pub fn parse_single_retry_body(body: &Bytes) -> Result<Option<String>, GatewayError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let val: Value =
        crate::safe_json::parse_bounded_json_object(body, super::MAX_QUEUE_ADMIN_BODY_BYTES)
            .map_err(GatewayError::invalid_request)?;
    let Some(obj) = val.as_object() else {
        return Err(GatewayError::invalid_request(
            "request body must be a JSON object",
        ));
    };
    parse_optional_model_field(obj)
}

#[cfg(test)]
pub fn parse_batch_retry_body(body: &Bytes) -> Result<BatchRetryTarget, GatewayError> {
    parse_batch_retry_request(body).map(|(target, _)| target)
}

pub fn parse_batch_retry_request(
    body: &Bytes,
) -> Result<(BatchRetryTarget, Option<String>), GatewayError> {
    let val: Value =
        crate::safe_json::parse_bounded_json_object(body, super::MAX_QUEUE_ADMIN_BODY_BYTES)
            .map_err(GatewayError::invalid_request)?;
    let Some(obj) = val.as_object() else {
        return Err(GatewayError::invalid_request(
            "request body must be a JSON object",
        ));
    };
    let model_override = parse_optional_model_field(obj)?;
    let all_inc = obj
        .get("all_incomplete")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ids: Vec<String> = match obj.get("request_ids") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(GatewayError::invalid_request(
                        "request_ids entries must be non-empty strings",
                    ));
                };
                if !out.iter().any(|existing| existing == s) {
                    out.push(s.to_string());
                }
            }
            out
        }
        _ => {
            return Err(GatewayError::invalid_request(
                "request_ids must be an array of strings",
            ));
        }
    };
    if all_inc && !ids.is_empty() {
        return Err(GatewayError::invalid_request(
            "specify either {\"all_incomplete\": true} or {\"request_ids\": [...]}, not both",
        ));
    }
    if all_inc {
        return Ok((BatchRetryTarget::AllIncomplete, model_override));
    }
    if ids.is_empty() {
        return Err(GatewayError::invalid_request(
            "specify {\"all_incomplete\": true} or a non-empty \"request_ids\" array",
        ));
    }
    Ok((BatchRetryTarget::Ids(ids), model_override))
}

fn reconstruct_messages_from_transcript(prompt_full: &str, prompt_preview: &str) -> Vec<Value> {
    let source = if !prompt_full.trim().is_empty() {
        prompt_full
    } else {
        prompt_preview
    };
    let mut messages: Vec<(String, String)> = Vec::new();
    for line in source.lines() {
        let matched_role = ["system: ", "user: ", "assistant: ", "tool: "]
            .iter()
            .find_map(|prefix| {
                line.strip_prefix(prefix)
                    .map(|rest| (prefix.trim_end_matches(": "), rest))
            });
        if let Some((role, rest)) = matched_role {
            let norm_role = if role == "tool" { "user" } else { role };
            messages.push((norm_role.to_string(), rest.to_string()));
        } else if let Some((_, last_text)) = messages.last_mut() {
            last_text.push('\n');
            last_text.push_str(line);
        } else {
            messages.push(("user".to_string(), line.to_string()));
        }
    }
    if messages.is_empty() {
        messages.push(("user".to_string(), source.trim().to_string()));
    }
    messages
        .into_iter()
        .map(|(role, content)| json!({ "role": role, "content": content }))
        .collect()
}

pub fn build_replay_payload(rec: &QueuedPromptRecord) -> Result<(String, Value), String> {
    let raw_ep = rec.endpoint.trim();
    if !crate::queue_store::completion::is_endpoint_replayable(raw_ep, rec.replay_body.is_some()) {
        return Err(format!(
            "endpoint '{raw_ep}' cannot be replayed without original binary file"
        ));
    }
    // /v1/messages and /v1/responses already store OpenAI chat-completions JSON in replay_body.
    let target_ep = match raw_ep {
        "/v1/completions"
        | "/v1/embeddings"
        | "/v1/images/generations"
        | "/v1/3d/generations"
        | "/v1/videos/generations"
        | "/v1/audio/speech"
        | "/v1/audio/transcriptions"
        | "/v1/audio/translations" => raw_ep.to_string(),
        _ => "/v1/chat/completions".to_string(),
    };
    if let Some(ref stored) = rec.replay_body {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(stored) {
            if let Some(obj) = parsed.as_object_mut() {
                if !rec.model.trim().is_empty() {
                    obj.insert("model".into(), json!(rec.model.trim()));
                }
                if matches!(
                    target_ep.as_str(),
                    "/v1/chat/completions" | "/v1/completions"
                ) {
                    obj.insert("stream".into(), json!(false));
                    obj.remove("stream_options");
                }
                return Ok((target_ep, parsed));
            }
        }
    }
    let model = if rec.model.trim().is_empty() {
        "auto".to_string()
    } else {
        rec.model.clone()
    };
    match target_ep.as_str() {
        "/v1/completions" => Ok((
            target_ep,
            json!({
                "model": model,
                "prompt": if !rec.prompt_full.is_empty() { &rec.prompt_full } else { &rec.prompt_preview },
                "stream": false,
            }),
        )),
        "/v1/embeddings" => Ok((
            target_ep,
            json!({
                "model": model,
                "input": if !rec.prompt_full.is_empty() { &rec.prompt_full } else { &rec.prompt_preview },
            }),
        )),
        "/v1/images/generations" | "/v1/3d/generations" | "/v1/videos/generations" => Ok((
            target_ep,
            json!({
                "model": model,
                "prompt": if !rec.prompt_preview.is_empty() { &rec.prompt_preview } else { &rec.prompt_full },
            }),
        )),
        "/v1/audio/speech" => Ok((
            target_ep,
            json!({
                "model": model,
                "input": if !rec.prompt_preview.is_empty() { &rec.prompt_preview } else { &rec.prompt_full },
                "voice": "alloy",
            }),
        )),
        _ => Ok((
            "/v1/chat/completions".to_string(),
            json!({
                "model": model,
                "messages": reconstruct_messages_from_transcript(&rec.prompt_full, &rec.prompt_preview),
                "stream": false,
            }),
        )),
    }
}

pub fn extract_reply_text(endpoint: &str, payload: &[u8]) -> Option<String> {
    if endpoint == "/v1/audio/speech" {
        return (!payload.is_empty()).then(|| format!("Generated audio ({} bytes)", payload.len()));
    }
    if endpoint == "/v1/3d/generations" && serde_json::from_slice::<Value>(payload).is_err() {
        return (!payload.is_empty())
            .then(|| format!("Generated 3D mesh ({} bytes)", payload.len()));
    }
    if endpoint == "/v1/videos/generations" && serde_json::from_slice::<Value>(payload).is_err() {
        return (!payload.is_empty()).then(|| format!("Generated video ({} bytes)", payload.len()));
    }
    let val: Value = serde_json::from_slice(payload).ok()?;
    if let Some(text) = val
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(text.to_string());
    }
    if let Some(choice) = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        if let Some(msg) = choice.get("message") {
            if let Some(content) = msg
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(content.to_string());
            }
            if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                let formatted: Vec<String> = calls
                    .iter()
                    .filter_map(|tc| {
                        let func = tc.get("function").unwrap_or(tc);
                        let name = func.get("name").and_then(Value::as_str)?.trim();
                        if name.is_empty() {
                            return None;
                        }
                        let args = func
                            .get("arguments")
                            .and_then(Value::as_str)
                            .unwrap_or("{}");
                        Some(format!("tool_call: {name}({args})"))
                    })
                    .collect();
                if !formatted.is_empty() {
                    return Some(formatted.join("\n"));
                }
            }
            if let Some(fc) = msg.get("function_call") {
                if let Some(name) = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let args = fc.get("arguments").and_then(Value::as_str).unwrap_or("{}");
                    return Some(format!("tool_call: {name}({args})"));
                }
            }
        }
        if let Some(text) = choice
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(text.to_string());
        }
    }
    if let Some(arr) = val.get("data").and_then(Value::as_array) {
        if endpoint == "/v1/embeddings" {
            return Some(format!("Generated {} embedding vector(s)", arr.len()));
        }
        if endpoint == "/v1/images/generations" {
            if let Some(url) = arr
                .first()
                .and_then(|d| d.get("url"))
                .and_then(Value::as_str)
            {
                return Some(url.to_string());
            }
            return Some(format!("Generated {} image(s)", arr.len()));
        }
        if endpoint == "/v1/3d/generations" {
            return Some(format!("Generated {} 3D mesh(es)", arr.len()));
        }
        if endpoint == "/v1/videos/generations" {
            return Some(format!("Generated {} video(s)", arr.len()));
        }
    }
    None
}

struct ForcedRetryFinalizer {
    store: Arc<QueueStore>,
    request_id: String,
    done: bool,
}

impl ForcedRetryFinalizer {
    fn new(store: Arc<QueueStore>, request_id: String) -> Self {
        Self {
            store,
            request_id,
            done: false,
        }
    }

    fn complete(&mut self, succeeded: bool, output: Option<&str>) {
        if self.done {
            return;
        }
        self.done = true;
        let _ = self
            .store
            .finish_interrupted_retry(&self.request_id, succeeded, output);
    }
}

impl Drop for ForcedRetryFinalizer {
    fn drop(&mut self) {
        if !self.done {
            self.done = true;
            let _ = self
                .store
                .finish_interrupted_retry(&self.request_id, false, None);
        }
    }
}

struct ClaimedRetryJob {
    rec: QueuedPromptRecord,
    guard: ForcedRetryFinalizer,
}

impl ClaimedRetryJob {
    fn new(store: Arc<QueueStore>, rec: QueuedPromptRecord) -> Self {
        let id = rec.request_id.clone();
        Self {
            rec,
            guard: ForcedRetryFinalizer::new(store, id),
        }
    }
}

async fn run_single_forced_retry(state: AppState, mut job: ClaimedRetryJob) {
    let rec = &job.rec;
    let Ok((target_ep, body_val)) = build_replay_payload(rec) else {
        job.guard.complete(false, None);
        return;
    };
    let Ok(raw_vec) = serde_json::to_vec(&body_val) else {
        job.guard.complete(false, None);
        return;
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(hv) = HeaderValue::from_str(&rec.prompt_uuid) {
        let _ = headers.insert("X-LOCAILITY-Prompt-Id", hv);
    }
    if !rec.agent.trim().is_empty() {
        if let Ok(hv) = HeaderValue::from_str(rec.agent.trim()) {
            let _ = headers.insert("X-LOCAILITY-Agent", hv);
        }
    }
    if let Some(ref task) = rec.task_id {
        if let Ok(hv) = HeaderValue::from_str(task.trim()) {
            let _ = headers.insert("X-LOCAILITY-Task", hv);
            let _ = headers.insert("X-LOCAILITY-Task-Step", HeaderValue::from_static("1"));
            let _ = headers.insert("X-LOCAILITY-Task-Steps", HeaderValue::from_static("1"));
        }
    }

    let bytes = Bytes::from(raw_vec);
    let claim_id = rec.request_id.clone();
    let st = state.clone();
    let ep_for_call = target_ep.clone();
    let resp = FORCED_RETRY_CLAIM_ID
        .scope(claim_id, async move {
            match ep_for_call.as_str() {
                "/v1/images/generations" => {
                    crate::protocols::media::handle_images_generations(
                        State(st),
                        Uri::from_static("/v1/images/generations"),
                        headers,
                        bytes,
                    )
                    .await
                }
                "/v1/3d/generations" => {
                    crate::protocols::media::handle_3d_generations(
                        State(st),
                        Uri::from_static("/v1/3d/generations"),
                        headers,
                        bytes,
                    )
                    .await
                }
                "/v1/videos/generations" => {
                    crate::protocols::media::handle_videos_generations(
                        State(st),
                        Uri::from_static("/v1/videos/generations"),
                        headers,
                        bytes,
                    )
                    .await
                }
                "/v1/audio/speech" => {
                    crate::protocols::media::handle_audio_speech(
                        State(st),
                        Uri::from_static("/v1/audio/speech"),
                        headers,
                        bytes,
                    )
                    .await
                }
                "/v1/audio/transcriptions" => {
                    crate::protocols::media::handle_audio_transcriptions(
                        State(st),
                        Uri::from_static("/v1/audio/transcriptions"),
                        headers,
                        bytes,
                    )
                    .await
                }
                "/v1/audio/translations" => {
                    crate::protocols::media::handle_audio_transcriptions(
                        State(st),
                        Uri::from_static("/v1/audio/translations"),
                        headers,
                        bytes,
                    )
                    .await
                }
                other => {
                    let uri: Uri = other
                        .parse()
                        .unwrap_or_else(|_| Uri::from_static("/v1/chat/completions"));
                    crate::proxy::proxy(State(st), uri, headers, bytes).await
                }
            }
        })
        .await;
    let ok = resp.status().is_success();
    let body_bytes = resp
        .into_body()
        .collect()
        .await
        .map(|c| c.to_bytes())
        .unwrap_or_default();
    let output = if ok {
        extract_reply_text(&target_ep, &body_bytes)
    } else {
        None
    };
    job.guard.complete(ok, output.as_deref());
}

fn spawn_forced_retries(state: AppState, jobs: Vec<ClaimedRetryJob>) {
    if jobs.is_empty() {
        return;
    }
    tokio::spawn(async move {
        for job in jobs {
            run_single_forced_retry(state.clone(), job).await;
        }
    });
}

/// POST /admin/queue/{request_id}/retry: force-retry one `incomplete` crash-recovered prompt.
pub async fn queue_retry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let model_override = match parse_single_retry_body(&body) {
        Ok(m) => m,
        Err(err) => return axum::response::IntoResponse::into_response(err),
    };
    match state
        .queue_store
        .claim_for_forced_retry_with_model(&request_id, model_override.as_deref())
    {
        Ok(ClaimRetryOutcome::Claimed(rec)) => {
            let uuid = rec.prompt_uuid.clone();
            let model = rec.model.clone();
            let job = ClaimedRetryJob::new(Arc::clone(&state.queue_store), *rec);
            spawn_forced_retries(state, vec![job]);
            json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "retrying": true,
                    "request_id": request_id,
                    "prompt_uuid": uuid,
                    "model": model,
                }),
            )
        }
        Ok(ClaimRetryOutcome::AlreadyRetrying) => json_response(
            StatusCode::CONFLICT,
            &json!({
                "error": {
                    "message": "interrupted prompt is already currently retrying",
                    "type": "gateway",
                    "code": "prompt_already_retrying",
                },
                "request_id": request_id,
            }),
        ),
        Ok(ClaimRetryOutcome::AlreadyComplete) => json_response(
            StatusCode::CONFLICT,
            &json!({
                "error": {
                    "message": "interrupted prompt has already completed",
                    "type": "gateway",
                    "code": "prompt_already_complete",
                },
                "request_id": request_id,
            }),
        ),
        Ok(ClaimRetryOutcome::NonReplayable) => json_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            &json!({
                "error": {
                    "message": "binary multipart upload prompt cannot be replayed without original file",
                    "type": "invalid_request_error",
                    "code": "prompt_not_replayable",
                },
                "request_id": request_id,
            }),
        ),
        Ok(ClaimRetryOutcome::NotFound) => json_response(
            StatusCode::NOT_FOUND,
            &json!({
                "error": {
                    "message": format!("no interrupted prompt with request_id '{request_id}'"),
                    "type": "invalid_request_error",
                    "code": "not_found",
                },
                "request_id": request_id,
            }),
        ),
        Err(err) => {
            axum::response::IntoResponse::into_response(GatewayError::internal(err.to_string()))
        }
    }
}

/// POST /admin/queue/retry: force-retry selected or all `incomplete` crash-recovered prompts.
pub async fn queue_retry_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (target, model_override) = match parse_batch_retry_request(&body) {
        Ok(pair) => pair,
        Err(err) => return axum::response::IntoResponse::into_response(err),
    };
    let candidate_ids: Vec<String> = match target {
        BatchRetryTarget::AllIncomplete => state
            .queue_store
            .list_interrupted()
            .into_iter()
            .filter(|r| r.status == PromptStatus::Interrupted)
            .map(|r| r.request_id)
            .collect(),
        BatchRetryTarget::Ids(ids) => ids,
    };
    let mut claimed_jobs: Vec<ClaimedRetryJob> = Vec::new();
    let mut claimed_ids = Vec::new();
    let mut skipped = 0usize;
    for id in candidate_ids {
        match state
            .queue_store
            .claim_for_forced_retry_with_model(&id, model_override.as_deref())
        {
            Ok(ClaimRetryOutcome::Claimed(rec)) => {
                claimed_ids.push(rec.request_id.clone());
                claimed_jobs.push(ClaimedRetryJob::new(Arc::clone(&state.queue_store), *rec));
            }
            Ok(_) => skipped += 1,
            Err(err) => {
                drop(claimed_jobs);
                return axum::response::IntoResponse::into_response(GatewayError::internal(
                    err.to_string(),
                ));
            }
        }
    }
    spawn_forced_retries(state, claimed_jobs);
    json_response(
        StatusCode::ACCEPTED,
        &json!({
            "retrying": claimed_ids.len(),
            "request_ids": claimed_ids,
            "skipped": skipped,
        }),
    )
}

#[cfg(test)]
#[path = "admin_queue_retry_tests.rs"]
mod tests;
