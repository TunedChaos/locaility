// gateway/src/protocols/mod.rs
//! Native protocol adapters (spec 3.1): Anthropic Messages (/v1/messages) and
//! OpenAI Responses (/v1/responses), translated onto the OpenAI
//! chat-completions backend and run through the shared proxy pipeline in
//! proxy.rs. Both adapters speak their own wire format outward and OpenAI
//! inward; the translation is pure and unit-tested, the pipeline is shared.

pub mod anthropic;
pub mod media;
pub mod responses;

use std::time::Instant;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use futures_util::{stream, Stream};
use http_body_util::BodyExt;
use serde_json::Value;

use crate::error::GatewayError;
use crate::node_failover;
use crate::proxy;
use crate::scheduler::Dispatch;
use crate::state::AppState;
use crate::usage::UsageRecord;

/// The backend path every translated request is forwarded to. The backends
/// are OpenAI-compatible chat-completions servers.
const CHAT_PATH: &str = "/v1/chat/completions";

/// One SSE data line pulled from a backend stream.
pub(crate) enum SseLine {
    /// A "data:" payload with the prefix and whitespace removed.
    Data(Vec<u8>),
    /// The "[DONE]" sentinel: the backend stream is over.
    Done,
}

/// Pull the next complete SSE data line out of `buf`, skipping event:, id:,
/// retry:, comment, and blank lines. Returns None when the buffer holds no
/// complete line yet.
pub(crate) fn next_sse_data_line(buf: &mut BytesMut) -> Option<SseLine> {
    loop {
        let pos = buf.iter().position(|&byte| byte == b'\n')?;
        let line = buf.split_to(pos + 1).freeze();
        let trimmed = line.trim_ascii();
        let Some(payload) = trimmed.strip_prefix(b"data:") else {
            continue;
        };
        let payload = payload.trim_ascii();
        if payload.is_empty() {
            continue;
        }
        if payload == b"[DONE]" {
            return Some(SseLine::Done);
        }
        return Some(SseLine::Data(payload.to_vec()));
    }
}

/// One SSE event frame: "event: <name>\n" (when named) plus
/// "data: <json>\n\n".
pub(crate) fn sse_event(name: Option<&str>, value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(name) = name {
        out.extend_from_slice(format!("event: {name}\n").as_bytes());
    }
    out.extend_from_slice(b"data: ");
    out.extend_from_slice(
        serde_json::to_vec(value)
            .unwrap_or_else(|_| b"{}".to_vec())
            .as_slice(),
    );
    out.extend_from_slice(b"\n\n");
    out
}

/// Translate one OpenAI chat-completions SSE chunk into the adapter's native
/// events, appended to `out`.
pub(crate) trait ChunkTranslator: Send {
    fn translate_chunk(&mut self, chunk: &Value, out: &mut Vec<u8>);

    /// The backend sent "[DONE]" (or the stream ended early): close any open
    /// blocks and emit the adapter's terminal events.
    fn translate_done(&mut self, out: &mut Vec<u8>);

    /// Copy token counts out of a chunk into the usage record when present.
    fn absorb_usage(&mut self, chunk: &Value, record: &mut UsageRecord) {
        proxy::take_usage(chunk, record);
    }
}

/// An adapter's reply translations: `buffered` turns a whole JSON reply into
/// the native shape, `streaming` translates SSE chunks as they arrive, and
/// `error_response` formats upstream non-2xx errors in the adapter's native
/// error envelope.
pub(crate) struct ReplyTranslator {
    pub buffered: fn(&Value, &str) -> Value,
    pub streaming: Box<dyn ChunkTranslator>,
    pub error_response: fn(StatusCode, &str) -> Response,
    pub cancel_response: Option<fn(&GatewayError) -> Response>,
}

/// Extract a human-readable error message from a non-2xx upstream body.
fn upstream_error_message(payload: &[u8], status: StatusCode) -> String {
    if let Ok(json) = serde_json::from_slice::<Value>(payload) {
        if let Some(msg) = json
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return msg.to_string();
        }
        if let Some(msg) = json
            .get("message")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return msg.to_string();
        }
    }
    let raw = String::from_utf8_lossy(payload).trim().to_string();
    if !raw.is_empty() {
        return raw.chars().take(512).collect();
    }
    format!("upstream backend returned HTTP {}", status.as_u16())
}

/// The shared pipeline for a translated chat-completions request: resolve the
/// model, take the slot, POST to the backend, and translate the reply back.
/// `requested_model` is what the client asked for (reported in the translated
/// response); `endpoint` is recorded in the usage row; `stream` selects the
/// SSE translation path driven by `translator`.
pub(crate) async fn run_translated_chat(
    state: &AppState,
    headers: &HeaderMap,
    mut chat_body: Value,
    requested_model: &str,
    endpoint: &str,
    stream: bool,
    mut translator: ReplyTranslator,
) -> Response {
    // Secret guard runs before hint hashing, model resolution, or slot acquire,
    // so blocked or redacted bodies never reach a backend or affinity hash.
    let secrets_redacted = match proxy::apply_secret_guard(state, &mut chat_body) {
        Ok(count) => count,
        Err(resp) => return resp,
    };
    let hint = crate::lb::extract_routing_hint(headers, &chat_body, &state.lb.config());
    let target = match proxy::resolve_model_and_rewrite(state, headers, &mut chat_body) {
        Ok(target) => target,
        Err(err) => return err.into_response(),
    };
    let mut model = target.model;
    let profile_report =
        crate::profiles::apply::apply_for_state(state, headers, endpoint, &model, &mut chat_body);
    let mut record = proxy::init_usage_record(headers, &chat_body, &model, endpoint, stream);
    if record.reason.is_none() {
        record.reason = target.routing_source.map(|s| s.as_str().to_string());
    }
    let task_req = proxy::extract_task_request(headers);
    let request_id = proxy::new_request_id();
    let callback_url = proxy::extract_callback_url_validated(state, headers);
    let queue_guard = proxy::enqueue_queued_prompt(
        state,
        &request_id,
        &model,
        endpoint,
        &record,
        task_req.as_ref(),
        &chat_body,
        headers,
    );

    let (mut dispatch, _guard, inference_started) = match proxy::acquire_dispatch_for_request(
        state,
        &model,
        &mut record,
        task_req.as_ref(),
        &request_id,
        callback_url.as_deref(),
        translator.cancel_response,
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
    let mut in_flight = proxy::InFlightGuard::new(
        state,
        dispatch.slot_name.clone(),
        record.clone(),
        inference_started,
    )
    .with_queue(request_id.clone(), queue_guard);
    let (free, queued) = proxy::scheduler_counts(&state.scheduler);
    state.events.emit_fields(
        crate::events::TASK_STARTED,
        crate::events::EventFields::new()
            .slot(Some(dispatch.slot_name.clone()))
            .node(Some(state.scheduler.slot_node(&dispatch.slot_name)))
            .model(Some(model.as_str()))
            .task(record.task_id.clone())
            .request(Some(request_id.as_str()))
            .counts(free, queued),
        serde_json::json!({ "endpoint": endpoint, "stream": stream }),
    );

    // A hook runtime may serve the model under a different name; rewrite the
    // "model" field so the backend sees the name it knows (spec 3.1).
    if let Some(api_model) = dispatch.api_model.as_deref() {
        if api_model != model {
            if let Some(obj) = chat_body.as_object_mut() {
                obj.insert("model".to_string(), Value::String(api_model.to_string()));
            }
        }
    }
    let raw = Bytes::from(serde_json::to_vec(&chat_body).unwrap_or_default());

    // Live view (issue #17): capture the prompt before raw is moved into the
    // backend post; tracking starts only once the backend accepted it.
    let live_prompt =
        proxy::live_enabled(state).then(|| String::from_utf8_lossy(&raw).into_owned());
    // Issue #2: a transport failure from a configured remote node marks the
    // node down and retries the request once on a healthy sibling; the local
    // backend keeps the plain 502 behavior.
    let (resp, mut dispatch, inference_started, failed_over_slot) =
        match node_failover::send_with_failover(
            state,
            &dispatch,
            &mut record,
            task_req.as_ref(),
            &mut model,
            target.pool.as_deref(),
            Some(&hint),
            CHAT_PATH,
            &raw,
            headers,
            stream,
            inference_started,
            &mut in_flight,
        )
        .await
        {
            Ok(sent) => sent,
            Err(err_resp) => {
                in_flight.disarm();
                return err_resp;
            }
        };
    let live_req_id = live_prompt.map(|prompt_text| {
        proxy::start_live_tracking(state, &dispatch, &model, &task_req, &prompt_text, headers)
    });
    in_flight.set_live_req_id(live_req_id);
    let status = resp.status();
    let mut resp_headers = proxy::build_locaility_headers(Some(resp.headers()), &model, &dispatch);
    crate::lb::stamp_lb_headers(
        &mut resp_headers,
        dispatch.route_kind,
        target.pool.as_deref(),
        target.resolved_via_alias_or_pool.then_some(model.as_str()),
    );
    crate::profiles::apply::stamp_profile_header(&mut resp_headers, &profile_report);
    // Issue #2: the client can see a request that failed over to a sibling
    // slot after its first node died mid-request.
    if let Some(ref slot) = failed_over_slot {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Failover",
            HeaderValue::from_str(&format!("{slot}->{}", dispatch.slot_name))
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
    }
    // Translated replies have different byte lengths than the upstream OpenAI
    // response; drop upstream Content-Length so hyper frames the new body cleanly.
    resp_headers.remove(axum::http::header::CONTENT_LENGTH);
    if secrets_redacted > 0 {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Secrets-Redacted",
            HeaderValue::from(secrets_redacted),
        );
    }

    // Non-2xx upstream errors (issue #55): never translate an upstream error
    // body into a 200-shaped message/response or SSE stream. Buffer the error
    // payload, finalize slot/live/task bookkeeping, and format in native shape.
    if !status.is_success() {
        let payload = resp
            .into_body()
            .collect()
            .await
            .map(|c| c.to_bytes())
            .unwrap_or_default();
        let message = upstream_error_message(&payload, status);
        record.latency_ms = Some(inference_started.elapsed().as_millis() as i64);
        if status.is_server_error() {
            state.lb.record_error(&dispatch.slot_name, &model);
        }
        let task_id = record.task_id.clone();
        state.usage.append_record(record).await;
        if let Some(id) = live_req_id {
            state.live.remove_slot_if(&dispatch.slot_name, Some(id));
        }
        in_flight.finish_queue_tracking(false);
        state.scheduler.release(&dispatch.slot_name);
        if let Some(task) = task_id {
            proxy::finalize_task_hold_with_cap(
                state,
                &task,
                &dispatch.slot_name,
                profile_report.max_rounds,
            )
            .await;
        }
        let mut err_resp = (translator.error_response)(status, &message);
        for (name, value) in &resp_headers {
            if name.as_str().starts_with("x-locaility-") {
                let _ = err_resp.headers_mut().insert(name.clone(), value.clone());
            }
        }
        return err_resp;
    }

    if stream {
        resp_headers.insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        let _ = resp_headers.insert(
            axum::http::header::CONNECTION,
            HeaderValue::from_static("close"),
        );
        let mut source = Box::pin(resp.into_body().into_data_stream());
        let handed_queue = in_flight.handoff_to_stream();
        let mut finalizer = proxy::StreamFinalizer::new(
            state,
            dispatch.slot_name.clone(),
            record,
            inference_started,
            live_req_id,
        )
        .with_task_events(request_id.clone(), callback_url)
        .with_queue_guard(handed_queue)
        .with_max_rounds(profile_report.max_rounds);
        // Live view (issue #17): tap the backend SSE payloads (pre-translation,
        // so the deltas are plain OpenAI chunks) as they are consumed.
        let live = proxy::live_enabled(state).then(|| state.live.clone());
        // Issue #2: the stream wrapper needs the failover state (scheduler,
        // node health, config) after the handler returns, so it owns a clone.
        let failover_state = AppState::clone(state);
        let mut live_tokens = 0u64;
        let mut buf = BytesMut::new();
        let mut finished = false;
        let out = stream::poll_fn(move |cx| loop {
            if finished {
                finalizer.finalize();
                return std::task::Poll::Ready(None);
            }
            match source.as_mut().poll_next(cx) {
                std::task::Poll::Ready(Some(Ok(chunk))) => {
                    buf.extend_from_slice(&chunk);
                    let mut events = Vec::new();
                    let mut saw_done = false;
                    while let Some(line) = next_sse_data_line(&mut buf) {
                        match line {
                            SseLine::Done => saw_done = true,
                            SseLine::Data(payload) => {
                                if let Some(tracker) = &live {
                                    // Token counts ride the usage chunk when the
                                    // backend sends one; fold them in as they land.
                                    tracker.fold_chunk(
                                        &finalizer.slot_name,
                                        &payload,
                                        finalizer.record.completion_tokens,
                                        &mut live_tokens,
                                    );
                                }
                                if let Ok(obj) = serde_json::from_slice::<Value>(&payload) {
                                    if finalizer.record.ttft_ms.is_none()
                                        && proxy::chunk_has_content(&obj)
                                    {
                                        finalizer.record.ttft_ms =
                                            Some(inference_started.elapsed().as_millis() as i64);
                                    }
                                    translator
                                        .streaming
                                        .absorb_usage(&obj, &mut finalizer.record);
                                    translator.streaming.translate_chunk(&obj, &mut events);
                                }
                            }
                        }
                    }
                    if saw_done {
                        translator.streaming.translate_done(&mut events);
                        finalizer.finalize();
                        finished = true;
                    }
                    if !events.is_empty() {
                        return std::task::Poll::Ready(Some(Ok(Bytes::from(events))));
                    }
                }
                std::task::Poll::Ready(Some(Err(_err))) => {
                    // Issue #2: the backend died mid-stream. A slot on a
                    // configured remote node marks the node down and
                    // invalidates the slot so a healthy sibling takes over;
                    // the client already holds the 200 header, so emit an SSE
                    // error event before closing. The local slot keeps the
                    // raw error passthrough.
                    if node_failover::failover_applies(&failover_state, &finalizer.slot_name) {
                        finalizer.mark_failed();
                        finalizer.finalize();
                        node_failover::mark_failed_slot(
                            &failover_state,
                            &finalizer.slot_name,
                            "mid-stream failure",
                        );
                        finished = true;
                        return std::task::Poll::Ready(Some(Ok(Bytes::from(
                            node_failover::stream_error_event(&format!(
                                "node '{}' dropped mid-stream while serving '{}'",
                                failover_state.scheduler.slot_node(&finalizer.slot_name),
                                model
                            )),
                        ))));
                    }
                    finalizer.mark_failed();
                    finalizer.finalize();
                    return std::task::Poll::Ready(Some(Err(_err)));
                }
                std::task::Poll::Ready(None) => {
                    // The backend ended without a "[DONE]" sentinel: still
                    // close the adapter's stream cleanly and flush usage first.
                    let mut events = Vec::new();
                    translator.streaming.translate_done(&mut events);
                    finalizer.finalize();
                    finished = true;
                    if events.is_empty() {
                        return std::task::Poll::Ready(None);
                    }
                    return std::task::Poll::Ready(Some(Ok(Bytes::from(events))));
                }
                std::task::Poll::Pending => return std::task::Poll::Pending,
            }
        });
        let mut resp = match Response::builder()
            .status(status)
            .body(Body::from_stream(out))
        {
            Ok(resp) => resp,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        *resp.headers_mut() = resp_headers;
        return resp;
    }

    // Non-stream: buffer the whole reply, translate it, log usage before the
    // client sees it, release the slot, then send the bytes (spec 3.1). Issue
    // #2: a connection that dies mid-response retries once on a healthy
    // sibling; the client holds no bytes of the failed body yet.
    let (payload, collect_failed_slot) = match node_failover::collect_or_failover(
        state,
        resp,
        &mut dispatch,
        &mut record,
        task_req.as_ref(),
        &mut model,
        target.pool.as_deref(),
        Some(&hint),
        CHAT_PATH,
        &raw,
        headers,
        inference_started,
        failed_over_slot.is_none(),
        &mut in_flight,
    )
    .await
    {
        Ok(result) => result,
        Err(err_resp) => {
            in_flight.disarm();
            return err_resp;
        }
    };
    // Issue #2 / #78: refresh slot, model, queue, failover, and LB headers.
    if let Some(ref failed_slot) = collect_failed_slot {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Model",
            HeaderValue::from_str(&model).unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        let _ = resp_headers.insert(
            "X-LOCAILITY-Slot",
            HeaderValue::from_str(&dispatch.slot_name)
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        let _ = resp_headers.insert(
            "X-LOCAILITY-Slot-UUID",
            HeaderValue::from_str(&dispatch.slot_uuid)
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        let _ = resp_headers.insert(
            "X-LOCAILITY-Node",
            HeaderValue::from_str(&dispatch.node_name)
                .unwrap_or_else(|_| HeaderValue::from_static("local")),
        );
        let _ = resp_headers.insert(
            "X-LOCAILITY-Node-UUID",
            HeaderValue::from_str(&dispatch.node_uuid)
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        let _ = resp_headers.insert("X-LOCAILITY-Queue-Ms", HeaderValue::from(dispatch.queue_ms));
        let _ = resp_headers.insert(
            "X-LOCAILITY-Failover",
            HeaderValue::from_str(&format!("{failed_slot}->{}", dispatch.slot_name))
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        crate::lb::stamp_lb_headers(
            &mut resp_headers,
            dispatch.route_kind,
            target.pool.as_deref(),
            target.resolved_via_alias_or_pool.then_some(model.as_str()),
        );
    }
    let openai_json: Value = match serde_json::from_slice(&payload) {
        Ok(value) => value,
        Err(_) => {
            if let Some(id) = live_req_id {
                state.live.remove_slot_if(&dispatch.slot_name, Some(id));
            }
            in_flight.disarm();
            return backend_unreachable(state, &mut record, &dispatch, inference_started).await;
        }
    };
    proxy::take_usage(&openai_json, &mut record);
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
    // Live view (issue #17): finalize before releasing the slot.
    proxy::finish_live_request(state, &dispatch, &payload, live_req_id);
    in_flight.finish_queue_tracking(status.as_u16() < 400);
    state.scheduler.release(&dispatch.slot_name);
    // Task hold (issue #16): count this round; auto-release clears the claim.
    if let Some(task) = task_id {
        proxy::finalize_task_hold(state, &task, &dispatch.slot_name).await;
    }

    let translated = (translator.buffered)(&openai_json, requested_model);
    let body_bytes = serde_json::to_vec(&translated).unwrap_or_default();
    resp_headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let mut resp = match Response::builder()
        .status(status)
        .body(Body::from(body_bytes))
    {
        Ok(resp) => resp,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    *resp.headers_mut() = resp_headers;
    resp
}

/// The backend reply could not be parsed: record a 502, release the slot,
/// and answer with the backend_error body (spec 3.1). A transport failure
/// while collecting the body goes through node_failover::collect_or_failover
/// instead, which also mirrors the live-view cleanup.
async fn backend_unreachable(
    state: &AppState,
    record: &mut UsageRecord,
    dispatch: &Dispatch,
    started: Instant,
) -> Response {
    record.status = Some(StatusCode::BAD_GATEWAY.as_u16() as i64);
    record.outcome = Some("backend_error".to_string());
    record.latency_ms = Some(started.elapsed().as_millis() as i64);
    if let Some(m) = record.model.as_deref() {
        state.lb.record_error(&dispatch.slot_name, m);
    }
    state.usage.append(record.clone()).await;
    state.scheduler.release(&dispatch.slot_name);
    // Live view (issue #17): drop the slot entry if this request was tracked.
    state.live.remove_slot(&dispatch.slot_name);
    GatewayError::backend_error(format!(
        "backend at {} could not be reached",
        dispatch.base_url
    ))
    .into_response()
}

/// The requested model of a protocol request: a present, non-empty string or
/// None. Shared validation for both adapters.
pub(crate) fn requested_model(req: &Value) -> Option<&str> {
    req.get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
}

/// Strip foreign provider reasoning/thought signature material from a native
/// protocol request before translation, when
/// gateway.sanitize_thought_signatures is enabled (issue #40). Shared by both
/// adapters so the config gate lives in one place.
pub(crate) fn sanitize_request_if_enabled(state: &AppState, req: &mut Value) {
    let enabled = state
        .config
        .read()
        .map(|c| c.gateway.sanitize_thought_signatures)
        .unwrap_or(true);
    if enabled {
        crate::sanitize::sanitize_request(req);
    }
}

/// A short unique id with the given prefix (no new crates: clock nanos plus a
/// counter). Used for message and response ids in translated replies.
pub(crate) fn make_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{prefix}_{nanos:x}{:04x}",
        COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff
    )
}

/// The "user" reporting agent of a protocol request: metadata.user_id (Anthropic)
/// or user (Responses), else None.
pub(crate) fn body_user(req: &Value) -> Option<String> {
    if let Some(user) = req
        .get("metadata")
        .and_then(|meta| meta.get("user_id"))
        .and_then(Value::as_str)
    {
        if !user.is_empty() {
            return Some(user.to_string());
        }
    }
    if let Some(user) = req.get("user").and_then(Value::as_str) {
        if !user.is_empty() {
            return Some(user.to_string());
        }
    }
    None
}

/// Test-only: drive a translator with fake OpenAI SSE chunks and collect the
/// events it emits (each emitted SSE data payload parsed back into a Value).
#[cfg(test)]
pub(crate) fn collect_stream_events<T: ChunkTranslator>(
    mut translator: T,
    chunks: &[&str],
) -> Vec<Value> {
    let mut buf = BytesMut::new();
    let mut out = Vec::new();
    for chunk in chunks {
        buf.extend_from_slice(chunk.as_bytes());
        buf.extend_from_slice(b"\n");
        while let Some(SseLine::Data(payload)) = next_sse_data_line(&mut buf) {
            let obj: Value = serde_json::from_slice(&payload).unwrap();
            translator.translate_chunk(&obj, &mut out);
        }
    }
    translator.translate_done(&mut out);
    let mut parsed = BytesMut::from(out.as_slice());
    let mut events = Vec::new();
    while let Some(SseLine::Data(payload)) = next_sse_data_line(&mut parsed) {
        events.push(serde_json::from_slice(&payload).unwrap());
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_sse_lines_and_skips_non_data() {
        let mut buf = BytesMut::new();
        assert!(next_sse_data_line(&mut buf).is_none());
        buf.extend_from_slice(b"event: ping\r\ndata: {\"a\":1}\r\n\r\n");
        assert!(
            matches!(next_sse_data_line(&mut buf), Some(SseLine::Data(p)) if p == b"{\"a\":1}".to_vec())
        );
        assert!(next_sse_data_line(&mut buf).is_none());
        buf.extend_from_slice(b"data: [DONE]\n");
        assert!(matches!(next_sse_data_line(&mut buf), Some(SseLine::Done)));
        buf.extend_from_slice(b": keepalive\ndata:\ndata: tail");
        // The last line has no newline yet, so it is incomplete: None.
        assert!(next_sse_data_line(&mut buf).is_none());
        buf.extend_from_slice(b"\n");
        assert!(
            matches!(next_sse_data_line(&mut buf), Some(SseLine::Data(p)) if p == b"tail".to_vec())
        );
    }

    #[test]
    fn formats_sse_events() {
        let named = sse_event(Some("message_start"), &json!({"type": "message_start"}));
        assert_eq!(
            String::from_utf8_lossy(&named),
            "event: message_start\ndata: {\"type\":\"message_start\"}\n\n"
        );
        let plain = sse_event(None, &json!({"type": "x"}));
        assert_eq!(
            String::from_utf8_lossy(&plain),
            "data: {\"type\":\"x\"}\n\n"
        );
    }

    #[test]
    fn validates_model_and_user() {
        assert_eq!(requested_model(&json!({"model": "m"})), Some("m"));
        assert_eq!(requested_model(&json!({"model": ""})), None);
        assert_eq!(requested_model(&json!({})), None);
        assert_eq!(
            body_user(&json!({"metadata": {"user_id": "u1"}})).as_deref(),
            Some("u1")
        );
        assert_eq!(body_user(&json!({"user": "u2"})).as_deref(), Some("u2"));
        assert_eq!(body_user(&json!({})), None);
    }
}
