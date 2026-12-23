// gateway/src/proxy.rs
//! The OpenAI-compatible proxy endpoints (spec 3.1): /v1/chat/completions,
//! /v1/completions, /v1/embeddings. A request is parsed, the scheduler finds
//! (and if needed loads) a slot, the body is forwarded to the backend, and the
//! reply is passed back with usage absorbed into the log.
//!
//! Streaming replies are passed through chunk by chunk while a line scanner
//! watches for the final "usage" chunk. Usage is written to the log only after
//! the whole exchange finishes: for streams that is when the last chunk has
//! been handed to the client, which happens inside the stream wrapper because
//! the handler has already returned by then.
//!
//! The pipeline stages (body parsing, model resolution, usage record, slot
//! acquisition, backend POST, response headers, stream finalization) are also
//! exposed as pub(crate) helpers so the native protocol adapters in
//! protocols/ can reuse them unchanged.

use std::task::{Context, Poll};
use std::time::Instant;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{ACCEPT, AUTHORIZATION, CONNECTION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use futures_util::{stream, Stream};
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};

use crate::clock;
use crate::error::GatewayError;
use crate::events::{self, EventFields};
use crate::node_failover;
use crate::state::AppState;
use crate::usage::{UsageDb, UsageRecord};

/// Response headers that must not be copied from the backend (spec 3.1).
const HOP_BY_HOP: [&str; 7] = [
    "connection",
    "transfer-encoding",
    "keep-alive",
    "proxy-connection",
    "upgrade",
    "te",
    "trailer",
];

/// Handle one proxied request. `uri` supplies the request path (without the
/// query) that is both recorded and forwarded.
pub async fn proxy(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_string();
    let (mut raw, mut body_json) = match parse_json_body(&body) {
        Ok(pair) => pair,
        Err(err) => return err.into_response(),
    };
    // Secret guard runs before any slot is acquired or the body is forwarded,
    // so blocked or redacted request bodies never reach a backend (Phase D).
    let secrets_redacted = match apply_secret_guard(&state, &mut body_json) {
        Ok(count) => count,
        Err(resp) => return resp,
    };
    // Issue #40: strip foreign provider reasoning/thought signature material
    // before forwarding so backends never see opaque provider blobs.
    let sanitize_enabled = state
        .config
        .read()
        .map(|c| c.gateway.sanitize_thought_signatures)
        .unwrap_or(true);
    let stripped = if sanitize_enabled {
        crate::sanitize::sanitize_request(&mut body_json)
    } else {
        0
    };
    // Remember the client's model string: raw is only re-serialized when
    // auto-target resolution actually rewrites it (identical bytes otherwise).
    let requested_model = body_json
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let model = match resolve_model_and_rewrite(&state, &mut body_json) {
        Ok(model) => model,
        Err(err) => return err.into_response(),
    };
    if requested_model.as_deref() != Some(model.as_str()) || secrets_redacted > 0 || stripped > 0 {
        raw = Bytes::from(serde_json::to_vec(&body_json).unwrap_or_default());
    }
    let stream = json_truthy(body_json.get("stream"));
    let mut record = init_usage_record(&headers, &body_json, &model, &path, stream);
    let task_req = extract_task_request(&headers);
    // Issue #34: every proxied request gets a unique request id and an
    // optional one-shot callback URL for task-outcome notifications.
    let request_id = new_request_id();
    // Issue #53: validate the callback URL against the webhook allowlist at
    // extraction time (plaintext callbacks stay loopback-only). Rejections
    // log the host only, never the full URL, and skip dispatch.
    let callback_url = match extract_callback_url(&headers) {
        None => None,
        Some(url) => {
            let allowed = state
                .config
                .read()
                .map(|c| c.gateway.webhook_allowed_hosts.clone())
                .unwrap_or_default();
            if crate::http_security::validate_webhook_target_url(&url, false, &allowed).is_ok() {
                Some(url)
            } else {
                match crate::http_security::url_host(&url) {
                    Some(host) => eprintln!(
                        "locaility: callback to host '{host}' not allowed; add it to gateway.webhook_allowed_hosts"
                    ),
                    None => eprintln!("locaility: ignoring malformed callback URL header"),
                }
                None
            }
        }
    };

    let (dispatch, _guard, inference_started) =
        match acquire_dispatch(&state, &model, &mut record, task_req.as_ref()).await {
            Ok(triple) => triple,
            Err(resp) => return resp,
        };

    // Task lifecycle (issue #34): the slot is held and execution begins.
    let (free, queued) = scheduler_counts(&state.scheduler);
    state.events.emit_fields(
        events::TASK_STARTED,
        EventFields::new()
            .slot(Some(dispatch.slot_name.clone()))
            .node(Some(state.scheduler.slot_node(&dispatch.slot_name)))
            .model(Some(model.as_str()))
            .task(record.task_id.clone())
            .request(Some(request_id.as_str()))
            .counts(free, queued),
        json!({ "endpoint": path, "stream": stream }),
    );

    // A hook runtime may serve the model under a different name; rewrite the
    // "model" field so the backend sees the name it knows (spec 3.1).
    if let Some(rewritten) =
        rewrite_api_model(&mut body_json, dispatch.api_model.as_deref(), &model)
    {
        raw = rewritten;
    }

    // Live view (issue #17): capture the prompt text before raw is moved into
    // the backend post; tracking itself starts only once the backend accepted
    // the request, so failed sends leave nothing behind.
    let live_prompt = live_enabled(&state).then(|| String::from_utf8_lossy(&raw).into_owned());
    // Issue #2: a transport failure from a configured remote node marks the
    // node down and retries the request once on a healthy sibling; the local
    // backend keeps the plain 502 behavior.
    let (resp, mut dispatch, inference_started, failed_over_slot) =
        match node_failover::send_with_failover(
            &state,
            &dispatch,
            &mut record,
            task_req.as_ref(),
            &model,
            &path,
            &raw,
            &headers,
            stream,
            inference_started,
        )
        .await
        {
            Ok(sent) => sent,
            Err(err_resp) => {
                let node = state.scheduler.slot_node(&dispatch.slot_name);
                emit_task_outcome(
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
    let live_req_id = live_prompt
        .map(|prompt_text| start_live_tracking(&state, &dispatch, &model, &task_req, &prompt_text));
    let status = resp.status();
    let mut resp_headers = build_locaility_headers(Some(resp.headers()), &model, &dispatch);
    // Issue #2: the client can see a request that failed over to a sibling
    // slot after its first node died mid-request.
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

    if stream {
        // Streaming: pass the bytes through as they arrive while a line
        // scanner watches for the usage chunk. Finalization and the slot
        // release happen inside the wrapper when the stream ends or is
        // dropped, because the handler returns before the body is consumed.
        let _ = resp_headers.insert(CONNECTION, HeaderValue::from_static("close"));
        let mut source = Box::pin(resp.into_body().into_data_stream());
        let mut finalizer = StreamFinalizer::new(
            &state,
            dispatch.slot_name.clone(),
            record,
            inference_started,
            live_req_id,
        )
        .with_task_events(request_id.clone(), callback_url);
        // Live view (issue #17): tap the same lines the usage scanner reads.
        let live = live_enabled(&state).then(|| state.live.clone());
        let mut live_tokens = 0u64;
        let mut buf = BytesMut::new();
        // Issue #2: set when a mid-stream failure was handled (node marked
        // down, error event emitted) so later polls close the stream cleanly
        // instead of re-reporting the same transport error.
        let mut stream_failed = false;
        let out =
            stream::poll_fn(
                move |cx: &mut Context<'_>| match source.as_mut().poll_next(cx) {
                    Poll::Ready(Some(Ok(chunk))) => {
                        buf.extend_from_slice(&chunk);
                        while let Some(pos) = buf.iter().position(|&byte| byte == b'\n') {
                            let line = buf.split_to(pos + 1);
                            scan_usage_line(&line, &mut finalizer.record, inference_started);
                            if let Some(tracker) = &live {
                                // Token counts ride the usage chunk when the
                                // backend sends one; fold them in as they land.
                                tracker.fold_chunk(
                                    &finalizer.slot_name,
                                    &line,
                                    finalizer.record.completion_tokens,
                                    &mut live_tokens,
                                );
                            }
                        }
                        Poll::Ready(Some(Ok(chunk)))
                    }
                    Poll::Ready(Some(Err(_err))) => {
                        // Issue #2: the backend died mid-stream. A slot on a
                        // configured remote node marks the node down and
                        // invalidates the slot so a healthy sibling takes
                        // over; the client already holds the 200 header, so
                        // emit an SSE error event before closing. The local
                        // slot keeps the raw error passthrough.
                        if stream_failed {
                            return Poll::Ready(None);
                        }
                        // A mid-stream drop is a failure regardless of the
                        // failover outcome: emit task.failed at finalize.
                        finalizer.mark_failed();
                        if node_failover::failover_applies(&state, &finalizer.slot_name) {
                            stream_failed = true;
                            finalizer.finalize();
                            node_failover::mark_failed_slot(
                                &state,
                                &finalizer.slot_name,
                                "mid-stream failure",
                            );
                            Poll::Ready(Some(Ok(Bytes::from(node_failover::stream_error_event(
                                &format!(
                                    "node '{}' dropped mid-stream while serving '{}'",
                                    state.scheduler.slot_node(&finalizer.slot_name),
                                    model
                                ),
                            )))))
                        } else {
                            finalizer.finalize();
                            Poll::Ready(Some(Err(_err)))
                        }
                    }
                    Poll::Ready(None) => {
                        finalizer.finalize();
                        Poll::Ready(None)
                    }
                    Poll::Pending => Poll::Pending,
                },
            );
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

    // Non-stream: buffer the whole reply, absorb its usage, log it before the
    // client sees it (it may query /admin/usage the moment the reply lands),
    // then release the slot and send the bytes (spec 3.1). Issue #2: a
    // connection that dies mid-response retries once on a healthy sibling;
    // the client holds no bytes of the failed body yet, so a resend is safe.
    let (payload, collect_failed_slot) = match node_failover::collect_or_failover(
        &state,
        resp,
        &mut dispatch,
        &mut record,
        task_req.as_ref(),
        &model,
        &path,
        &raw,
        &headers,
        inference_started,
        failed_over_slot.is_none(),
    )
    .await
    {
        Ok(result) => result,
        Err(err_resp) => {
            if let Some(id) = live_req_id {
                state.live.remove_slot_if(&dispatch.slot_name, Some(id));
            }
            let node = state.scheduler.slot_node(&dispatch.slot_name);
            emit_task_outcome(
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
    // Issue #2: the body collect failed over to a sibling slot, so the
    // dispatch now points at the retry; refresh the slot/queue headers and
    // stamp the failover so the client sees which slot served the reply.
    if let Some(ref failed_slot) = collect_failed_slot {
        let _ = resp_headers.insert(
            "X-LOCAILITY-Slot",
            HeaderValue::from_str(&dispatch.slot_name)
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        let _ = resp_headers.insert("X-LOCAILITY-Queue-Ms", HeaderValue::from(dispatch.queue_ms));
        let _ = resp_headers.insert(
            "X-LOCAILITY-Failover",
            HeaderValue::from_str(&format!("{failed_slot}->{}", dispatch.slot_name))
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
    }
    absorb_usage(&payload, &mut record);
    record.latency_ms = Some(inference_started.elapsed().as_millis() as i64);
    let task_id = record.task_id.clone();
    // Task lifecycle (issue #34): terminal event before the usage row is
    // appended, so a coordinator woken by the callback can read /admin/usage.
    let node = state.scheduler.slot_node(&dispatch.slot_name);
    emit_task_outcome(
        &state.events,
        &state.scheduler,
        &record,
        Some(&node),
        &request_id,
        callback_url.as_deref(),
        record.status.is_some_and(|s| s >= 400),
    );
    state.usage.append_record(record).await;
    // Live view (issue #17): finalize before releasing the slot so the next
    // queued turn cannot race with this request's completion.
    finish_live_request(&state, &dispatch, &payload, live_req_id);
    state.scheduler.release(&dispatch.slot_name);
    // Task hold (issue #16): count this round; auto-release clears the claim.
    if let Some(task) = task_id {
        finalize_task_hold(&state, &task, &dispatch.slot_name).await;
    }
    let mut resp = match Response::builder().status(status).body(Body::from(payload)) {
        Ok(resp) => resp,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    *resp.headers_mut() = resp_headers;
    resp
}

/// Parse the request body exactly like the reference `_read_json`: empty, then
/// valid JSON, then a JSON object. Returns the raw bytes and the parsed object.
pub(crate) fn parse_json_body(body: &Bytes) -> Result<(Bytes, Value), GatewayError> {
    if body.is_empty() {
        return Err(GatewayError::invalid_request("empty request body"));
    }
    let value: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => {
            return Err(GatewayError::invalid_request(
                "request body is not valid JSON",
            ))
        }
    };
    if !value.is_object() {
        return Err(GatewayError::invalid_request(
            "request body is not a JSON object",
        ));
    }
    Ok((body.clone(), value))
}

/// The reporting agent: the X-LOCAILITY-Agent header, else the body "user"
/// string, else "unknown" (spec 3.1).
fn extract_agent(headers: &HeaderMap, body: &Value) -> String {
    if let Some(agent) = header_str(headers, "X-LOCAILITY-Agent") {
        return agent;
    }
    if let Some(user) = body.get("user").and_then(Value::as_str) {
        if !user.is_empty() {
            return user.to_string();
        }
    }
    "unknown".to_string()
}

/// The task id from the X-LOCAILITY-Task header: trimmed, capped at 128
/// characters, and None when absent or empty. Requests without it become their
/// own single-round task at record time.
fn extract_task(headers: &HeaderMap) -> Option<String> {
    let task = header_str(headers, "X-LOCAILITY-Task")?.trim().to_string();
    if task.is_empty() {
        return None;
    }
    Some(task.chars().take(128).collect())
}

/// The full task request from the X-LOCAILITY-Task* headers: id, the owning
/// client pid (for local crash detection), an optional declared step count, and
/// an optional current step marker. None when the request carries no task id.
pub(crate) fn extract_task_request(headers: &HeaderMap) -> Option<crate::task_holds::TaskRequest> {
    let id = extract_task(headers)?;
    let pid =
        header_str(headers, "X-LOCAILITY-Task-Pid").and_then(|v| v.trim().parse::<u32>().ok());
    let steps_declared = header_str(headers, "X-LOCAILITY-Task-Steps")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|n| *n > 0);
    let step = header_str(headers, "X-LOCAILITY-Task-Step")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|n| *n >= 0);
    Some(crate::task_holds::TaskRequest {
        id,
        pid,
        steps_declared,
        step,
    })
}

/// First value of a header as a UTF-8 string, or None when absent/empty.
fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// The one-shot callback URL from the X-LOCAILITY-Callback-Url header:
/// trimmed, and None when absent or empty. Issue #53: the caller validates
/// the URL against gateway.webhook_allowed_hosts at extraction time; the
/// URL is never logged.
fn extract_callback_url(headers: &HeaderMap) -> Option<String> {
    let url = header_str(headers, "X-LOCAILITY-Callback-Url")?;
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    Some(url.to_string())
}

/// Process-wide request id counter: unique per gateway process together with
/// the millisecond timestamp prefix. No external crate needed (issue #34).
static REQUEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A unique request id for one proxied request: `req-<ms>-<counter>`.
fn new_request_id() -> String {
    let seq = REQUEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("req-{ms}-{seq}")
}

/// (free_slots, queued) scheduler counts for event attachment (issue #34).
fn scheduler_counts(scheduler: &crate::scheduler::Scheduler) -> (usize, usize) {
    let free = scheduler
        .snapshot_slots()
        .iter()
        .filter(|slot| slot.get("state").and_then(Value::as_str) == Some("empty"))
        .count();
    (free, scheduler.total_queued())
}

/// Fire the one-shot callback on a spawned task so the inference reply is
/// never blocked (issue #34). Without a runtime handle (stream teardown
/// during shutdown) the event stays on the bus for replay instead.
fn spawn_callback(url: String, event: events::GatewayEvent) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        crate::events_io::dispatch_one_shot_callback(&url, &event).await;
    });
}

/// Emit the terminal task event for one request (issue #34): task.completed
/// when it finished ok, task.failed otherwise, then fire the one-shot
/// callback when the request carried X-LOCAILITY-Callback-Url. The event
/// carries the token counts and latency for the coordinator's wait/notify.
fn emit_task_outcome(
    events: &std::sync::Arc<crate::events::EventBus>,
    scheduler: &crate::scheduler::Scheduler,
    record: &UsageRecord,
    node: Option<&str>,
    request_id: &str,
    callback_url: Option<&str>,
    failed: bool,
) {
    let (free, queued) = scheduler_counts(scheduler);
    let event_type = if failed {
        events::TASK_FAILED
    } else {
        events::TASK_COMPLETED
    };
    let event = events.emit_fields(
        event_type,
        EventFields::new()
            .slot(record.slot.clone())
            .node(node)
            .model(record.model.clone())
            .task(record.task_id.clone())
            .request(Some(request_id))
            .counts(free, queued),
        json!({
            "status": record.status,
            "outcome": record.outcome,
            "prompt_tokens": record.prompt_tokens,
            "completion_tokens": record.completion_tokens,
            "latency_ms": record.latency_ms,
        }),
    );
    if let Some(url) = callback_url {
        spawn_callback(url.to_string(), event);
    }
}

/// JSON truthiness, matching Python's `bool(body.get("stream"))`.
pub(crate) fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// Rebuild the forwarding URL from the backend base URL: scheme and authority
/// come from the base URL, the path is the original request path (spec 3.1).
fn backend_url(base_url: &str, path: &str) -> Option<String> {
    let uri: Uri = base_url.parse().ok()?;
    let scheme = uri.scheme()?;
    let authority = uri.authority()?;
    Some(format!("{}://{}{}", scheme, authority, path))
}

/// Build the POST to send to the backend. Only Content-Type, Accept and (when
/// the gateway is told to) Authorization travel; the body length is derived
/// from the buffered request body.
fn build_forward_request(
    url: &str,
    raw: &Bytes,
    client_headers: &HeaderMap,
    stream: bool,
    forward_auth: bool,
) -> Result<Request<Full<Bytes>>, ()> {
    let uri: Uri = url.parse().map_err(|_| ())?;
    let mut builder = Request::builder().method(Method::POST).uri(uri);
    let content_type = client_headers
        .get(CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("application/json"));
    let accept = if stream {
        HeaderValue::from_static("text/event-stream")
    } else {
        HeaderValue::from_static("*/*")
    };
    {
        let headers = builder.headers_mut().ok_or(())?;
        headers.insert(CONTENT_TYPE, content_type);
        headers.insert(ACCEPT, accept);
        if forward_auth {
            if let Some(auth) = client_headers.get(AUTHORIZATION) {
                headers.insert(AUTHORIZATION, auth.clone());
            }
        }
    }
    builder.body(Full::from(raw.clone())).map_err(|_| ())
}

/// Resolve the request's model, expanding `auto[:task]` through the selector,
/// and write the resolved name back into `body_json["model"]`. Returns the
/// resolved model name; the caller re-serializes the body when it changed.
pub(crate) fn resolve_model_and_rewrite(
    state: &AppState,
    body_json: &mut Value,
) -> Result<String, GatewayError> {
    let mut model = match body_json.get("model").and_then(Value::as_str) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => {
            return Err(GatewayError::invalid_request(
                "request body has no \"model\"",
            ))
        }
    };
    if let Some((task, tier)) = crate::selector::parse_auto_target(&model) {
        let pick = {
            let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
            let slots = state.scheduler.slot_snapshots();
            let req = crate::selector::PickRequest {
                task,
                tier,
                allow_swap: false,
                require_downloaded: false,
                memory_budget_gib: None,
            };
            crate::selector::select_model(&cfg, &slots, &|_| true, &req)
        };
        match pick {
            Ok(picked) => {
                model = picked.model;
                if let Some(obj) = body_json.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(model.clone()));
                }
            }
            Err(msg) => return Err(GatewayError::unknown_model(msg)),
        }
    }
    Ok(model)
}

/// Apply the configured secret guard to a parsed request body. Ok(count) is
/// the number of tokens redacted (0 for "off" or a clean body); Err carries
/// the 400 response for "block"-mode detections. The error names the detected
/// kinds only, never the secret bytes (Phase D).
pub(crate) fn apply_secret_guard(
    state: &AppState,
    body_json: &mut Value,
) -> Result<usize, Response> {
    let mode = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        cfg.gateway.secret_guard.clone()
    };
    match crate::secrets::scan_and_apply(body_json, &mode) {
        Ok(count) => Ok(count),
        Err(kinds) => {
            let body = serde_json::json!({
                "error": {
                    "message": format!(
                        "request body contains secret material ({}) and was not forwarded",
                        kinds.join(", ")
                    ),
                    "type": "invalid_request_error",
                    "code": "secret_detected",
                }
            });
            Err(crate::error::json_response(StatusCode::BAD_REQUEST, &body))
        }
    }
}

/// The usage record every endpoint starts from: timestamp, agent, tag, model,
/// endpoint path, and stream flag (spec 3.1).
pub(crate) fn init_usage_record(
    headers: &HeaderMap,
    body_json: &Value,
    model: &str,
    endpoint: &str,
    stream: bool,
) -> UsageRecord {
    let agent = extract_agent(headers, body_json);
    let tag = header_str(headers, "X-LOCAILITY-Tag");
    UsageRecord {
        ts: Some(clock::utc_now_iso()),
        kind: "local".to_string(),
        agent: Some(agent),
        tag,
        task_id: extract_task(headers),
        model: Some(model.to_string()),
        endpoint: Some(endpoint.to_string()),
        stream,
        ..UsageRecord::default()
    }
}

/// Acquire a slot for `model` (spec 5.2). On failure the record is finalized
/// and appended to the usage log and the error response is returned, so every
/// caller (proxy and protocol adapters) behaves identically. On success the
/// record gains its slot and queue_ms and the inference clock starts. When the
/// request carries a task (issue #16), a blocked task is mirrored into the
/// persistent task queue, the queue ticket is cleared on dispatch or error, and
/// the persistent hold is bound to the dispatched slot.
pub(crate) async fn acquire_dispatch(
    state: &AppState,
    model: &str,
    record: &mut UsageRecord,
    task: Option<&crate::task_holds::TaskRequest>,
) -> Result<
    (
        crate::scheduler::Dispatch,
        crate::scheduler::SlotGuard,
        Instant,
    ),
    Response,
> {
    acquire_dispatch_inner(state, model, record, task, &[]).await
}

/// Like [`acquire_dispatch`] but the named slots are skipped while placing
/// (issue #2 failover retry): the failed slot of a dead node stays out of
/// the way while a healthy sibling is looked for.
pub(crate) async fn acquire_dispatch_excluding(
    state: &AppState,
    model: &str,
    record: &mut UsageRecord,
    task: Option<&crate::task_holds::TaskRequest>,
    exclude: &[String],
) -> Result<
    (
        crate::scheduler::Dispatch,
        crate::scheduler::SlotGuard,
        Instant,
    ),
    Response,
> {
    acquire_dispatch_inner(state, model, record, task, exclude).await
}

async fn acquire_dispatch_inner(
    state: &AppState,
    model: &str,
    record: &mut UsageRecord,
    task: Option<&crate::task_holds::TaskRequest>,
    exclude: &[String],
) -> Result<
    (
        crate::scheduler::Dispatch,
        crate::scheduler::SlotGuard,
        Instant,
    ),
    Response,
> {
    let acquire_started = Instant::now();
    let task_id = task.map(|t| t.id.as_str());
    // Contention: a task without a hold of its own is blocked behind another
    // task's claim on a slot that fits this model. Mirror it into the
    // persistent task queue so /admin/queue and the dashboard show what waits.
    if let Some(tid) = task_id {
        let blocked = !state.task_holds.has_hold(tid).await.unwrap_or(false)
            && state.scheduler.model_held_by_other(model, tid);
        if blocked {
            let _ = state.task_holds.enqueue(tid, model).await;
        }
    }
    let (dispatch, guard) = match state
        .scheduler
        .acquire_excluding(model, task_id, exclude)
        .await
    {
        Ok(pair) => pair,
        Err(err) => {
            if let Some(tid) = task_id {
                let _ = state.task_holds.dequeue(tid).await;
            }
            record.status = Some(err.status.as_u16() as i64);
            record.outcome = Some(err.code.to_string());
            record.latency_ms = Some(acquire_started.elapsed().as_millis() as i64);
            state.usage.append(record.clone()).await;
            return Err(err.into_response());
        }
    };
    // Dispatched: the scheduler already claimed the slot for the task; clear
    // the queue ticket and bind (or refresh) the persistent hold.
    if let (Some(t), Some(tid)) = (task, task_id) {
        let _ = state.task_holds.dequeue(tid).await;
        let _ = state
            .task_holds
            .bind(tid, &dispatch.slot_name, model, t)
            .await;
    }
    // Measure inference execution latency separately from queue + cold load wait (queue_ms).
    let inference_started = Instant::now();
    record.slot = Some(dispatch.slot_name.clone());
    record.queue_ms = Some(dispatch.queue_ms);
    Ok((dispatch, guard, inference_started))
}

/// The pure send step (issue #2 failover): build the forward request from the
/// buffered bytes and send it, with no record or slot side effects, so a
/// caller can retry on another slot before any bookkeeping happens.
/// `Ok(None)` means the URL or request could not be built; `Err` is a
/// transport failure from `state.client`.
pub(crate) async fn post_backend_raw(
    state: &AppState,
    base_url: &str,
    path: &str,
    raw: Bytes,
    headers: &HeaderMap,
    stream: bool,
) -> Result<Option<hyper::Response<hyper::body::Incoming>>, ()> {
    let Some(forward_url) = backend_url(base_url, path) else {
        return Ok(None);
    };
    let forward_auth = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .forward_auth;
    let req = match build_forward_request(&forward_url, &raw, headers, stream, forward_auth) {
        Ok(req) => req,
        Err(_) => return Ok(None),
    };
    match state.client.request(req).await {
        Ok(resp) => Ok(Some(resp)),
        Err(_) => Err(()),
    }
}

/// Stamp a sent backend response into the usage record: the status code and
/// the ok/backend_error outcome (spec 3.1).
pub(crate) fn stamp_record(
    record: &mut UsageRecord,
    resp: &hyper::Response<hyper::body::Incoming>,
) {
    let status = resp.status();
    record.status = Some(status.as_u16() as i64);
    record.outcome = Some(
        if status.as_u16() < 400 {
            "ok"
        } else {
            "backend_error"
        }
        .to_string(),
    );
}

/// Rewrite the body's "model" field to the name the backend knows (spec 3.1):
/// a hook runtime may serve the model under a different name. Returns the
/// re-serialized bytes when a rewrite happened, None when the body already
/// matches what the backend serves.
pub(crate) fn rewrite_api_model(
    body: &mut Value,
    api_model: Option<&str>,
    model: &str,
) -> Option<Bytes> {
    let api_model = api_model?;
    if api_model == model {
        return None;
    }
    if let Some(obj) = body.as_object_mut() {
        obj.insert("model".to_string(), Value::String(api_model.to_string()));
    }
    Some(Bytes::from(serde_json::to_vec(body).unwrap_or_default()))
}

/// Response headers for a proxied reply: the backend's headers minus the
/// hop-by-hop ones, plus the X-LOCAILITY-Model, X-LOCAILITY-Slot, and
/// X-LOCAILITY-Queue-Ms diagnostics (spec 3.1).
pub(crate) fn build_locaility_headers(
    backend_headers: Option<&HeaderMap>,
    model: &str,
    dispatch: &crate::scheduler::Dispatch,
) -> HeaderMap {
    let mut resp_headers = HeaderMap::new();
    if let Some(backend_headers) = backend_headers {
        for (name, value) in backend_headers {
            if HOP_BY_HOP.contains(&name.as_str()) {
                continue;
            }
            if let Ok(v) = HeaderValue::from_bytes(value.as_bytes()) {
                resp_headers.append(name.clone(), v);
            }
        }
    }
    let _ = resp_headers.insert(
        "X-LOCAILITY-Model",
        HeaderValue::from_str(model).unwrap_or(HeaderValue::from_static("")),
    );
    let _ = resp_headers.insert(
        "X-LOCAILITY-Slot",
        HeaderValue::from_str(&dispatch.slot_name).unwrap_or(HeaderValue::from_static("")),
    );
    let _ = resp_headers.insert("X-LOCAILITY-Queue-Ms", HeaderValue::from(dispatch.queue_ms));
    resp_headers
}

/// The backend could not be reached or replied in an unusable way: record a
/// 502, release the slot, and answer with the reference's backend_error body.
pub(crate) async fn backend_unreachable(
    state: &AppState,
    record: &mut UsageRecord,
    dispatch: &crate::scheduler::Dispatch,
    started: Instant,
) -> Response {
    record.status = Some(StatusCode::BAD_GATEWAY.as_u16() as i64);
    record.outcome = Some("backend_error".to_string());
    record.latency_ms = Some(started.elapsed().as_millis() as i64);
    state.usage.append(record.clone()).await;
    state.scheduler.release(&dispatch.slot_name);
    GatewayError::backend_error(format!(
        "backend at {} could not be reached",
        dispatch.base_url
    ))
    .into_response()
}

/// Whether the live view (issue #17) is on: the effective
/// dashboard.live_content setting. Serving is still gated per client at read
/// time by live::is_live_allowed.
pub(crate) fn live_enabled(state: &AppState) -> bool {
    state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .dashboard_live_content_enabled()
}

/// Start live-view tracking for a request the backend just accepted (issue
/// #17). `prompt_text` was captured before the body was forwarded; the task
/// fields and fix-round count come from the task headers and the task hold.
pub(crate) fn start_live_tracking(
    state: &AppState,
    dispatch: &crate::scheduler::Dispatch,
    model: &str,
    task_req: &Option<crate::task_holds::TaskRequest>,
    prompt_text: &str,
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
    state.live.start_request(
        &dispatch.slot_name,
        crate::live::StartMeta {
            model,
            task,
            step,
            steps_declared,
            round,
            node: &node,
            prompt: prompt_text,
        },
    )
}

/// Finalize the live view for a non-streamed reply (issue #17): record its
/// assistant text and keep the slot entry visible (marked done) briefly.
pub(crate) fn finish_live_request(
    state: &AppState,
    dispatch: &crate::scheduler::Dispatch,
    payload: &[u8],
    live_req_id: Option<u64>,
) {
    if !live_enabled(state) {
        return;
    }
    state.live.finish_request_if(
        &dispatch.slot_name,
        live_req_id,
        Some(crate::live::extract_final_text(payload)),
    );
}

/// Finalize a task's hold after a request completes (issue #16): count the
/// round, and when the hold auto-releases (declared steps done or the
/// fix-round cap reached), clear the scheduler's claim so the slot frees.
/// Best-effort: a hold-store error never breaks the reply.
pub(crate) async fn finalize_task_hold(state: &AppState, task: &str, slot: &str) {
    if let Ok(Some(released)) = state.task_holds.finalize(task, slot).await {
        state.scheduler.release_task_hold(&released);
    }
}

/// Writes the usage row and releases the slot exactly once, when a streamed
/// reply ends, fails, or is dropped because the client went away (spec 5.8).
/// Also emits the terminal task event and fires the one-shot callback (issue
/// #34); finalize runs in sync context (Drop and the stream poll), so the
/// callback is spawned through the current runtime handle when there is one.
pub(crate) struct StreamFinalizer {
    usage: std::sync::Arc<UsageDb>,
    scheduler: crate::scheduler::Scheduler,
    task_holds: crate::task_holds::TaskHolds,
    /// Event bus for the terminal task event (issue #34).
    events: std::sync::Arc<crate::events::EventBus>,
    /// Live view tracker (issue #17): the finished stream is marked done
    /// (with frozen elapsed/rate) before the slot is released so back-to-back
    /// turns update the column in place instead of flashing.
    live: std::sync::Arc<crate::live::LiveTracker>,
    live_req_id: Option<u64>,
    pub(crate) slot_name: String,
    /// Node serving the slot, captured at construction (issue #34).
    node: String,
    /// Request id of the streamed request (issue #34).
    request_id: String,
    /// One-shot callback URL from the request headers (issue #34).
    callback_url: Option<String>,
    /// Set when the stream died mid-flight: the terminal event is
    /// task.failed even though the reply headers were already 200.
    failed: bool,
    /// Mutable while the stream runs: the translating stream wrapper copies
    /// prompt/completion token counts into it as chunks pass through.
    pub(crate) record: UsageRecord,
    started: Instant,
    finalized: bool,
}

impl StreamFinalizer {
    pub(crate) fn new(
        state: &AppState,
        slot_name: String,
        record: UsageRecord,
        started: Instant,
        live_req_id: Option<u64>,
    ) -> Self {
        let node = state.scheduler.slot_node(&slot_name);
        Self {
            usage: std::sync::Arc::clone(&state.usage),
            scheduler: state.scheduler.clone(),
            task_holds: state.task_holds.clone(),
            events: std::sync::Arc::clone(&state.events),
            live: std::sync::Arc::clone(&state.live),
            live_req_id,
            slot_name,
            node,
            // Protocol adapters do not carry the task headers; they still get
            // a terminal event with a fresh request id and no callback.
            request_id: new_request_id(),
            callback_url: None,
            failed: false,
            record,
            started,
            finalized: false,
        }
    }

    /// Attach the request id and one-shot callback URL captured in
    /// [`crate::proxy::proxy`] so the terminal event matches task.started and
    /// the coordinator gets its notification (issue #34).
    pub(crate) fn with_task_events(
        mut self,
        request_id: String,
        callback_url: Option<String>,
    ) -> Self {
        self.request_id = request_id;
        self.callback_url = callback_url;
        self
    }

    /// Mark the stream as failed before [`StreamFinalizer::finalize`] so the
    /// terminal event is task.failed (issue #34).
    pub(crate) fn mark_failed(&mut self) {
        self.failed = true;
    }

    pub(crate) fn finalize(&mut self) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        self.record.latency_ms = Some(self.started.elapsed().as_millis() as i64);
        self.usage.append_record_sync(&mut self.record);
        // Finalize live state BEFORE releasing the slot so a queued turn
        // starting immediately cannot race with this completion.
        self.live
            .finish_request_if(&self.slot_name, self.live_req_id, None);
        self.scheduler.release(&self.slot_name);
        // Task hold (issue #16): count this round. finalize runs in sync
        // context (Drop and the stream poll), so use the sync core; an
        // auto-release (declared steps done or the fix-round cap) clears the
        // scheduler's claim on the slot.
        if let Some(task) = self.record.task_id.clone() {
            if let Ok(Some(released)) = self.task_holds.finalize_sync(&task, &self.slot_name) {
                self.scheduler.release_task_hold(&released);
            }
        }
        // Task lifecycle (issue #34): terminal event + one-shot callback.
        let failed = self.failed || self.record.status.is_some_and(|status| status >= 400);
        emit_task_outcome(
            &self.events,
            &self.scheduler,
            &self.record,
            Some(&self.node),
            &self.request_id,
            self.callback_url.as_deref(),
            failed,
        );
    }
}

impl Drop for StreamFinalizer {
    fn drop(&mut self) {
        self.finalize();
    }
}

/// Copy prompt and completion token counts from a parsed reply, plus the
/// cached prompt token count when the backend reports it (issue #18): OpenAI
/// `usage.prompt_tokens_details.cached_tokens`, `usage.cached_tokens`, or
/// llama.cpp `timings.cache_n`. Cached counts are clamped to the prompt total.
pub(crate) fn take_usage(obj: &Value, record: &mut UsageRecord) {
    if let Some(usage) = obj.get("usage").and_then(Value::as_object) {
        record.prompt_tokens = usage.get("prompt_tokens").and_then(Value::as_i64);
        record.completion_tokens = usage.get("completion_tokens").and_then(Value::as_i64);
        record.cached_prompt_tokens = usage
            .get("prompt_tokens_details")
            .and_then(Value::as_object)
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_i64)
            .or_else(|| usage.get("cached_tokens").and_then(Value::as_i64));
    }
    if record.cached_prompt_tokens.is_none() {
        record.cached_prompt_tokens = obj
            .get("timings")
            .and_then(Value::as_object)
            .and_then(|t| t.get("cache_n"))
            .and_then(Value::as_i64);
    }
    if let Some(cached) = record.cached_prompt_tokens {
        // Negative cache_n means "no cache" in llama.cpp; clamp below the
        // prompt total so a bogus count can never inflate the savings.
        let cached = cached.max(0);
        record.cached_prompt_tokens = Some(match record.prompt_tokens {
            Some(prompt) => cached.min(prompt),
            None => cached,
        });
    }
}

/// True when an SSE chunk object carries real content: any choice with a
/// non-empty `delta.content` or `delta.text` string (chat completions), or a
/// non-empty `text` string (completions). Role-only and empty deltas are not
/// content, so they never start the TTFT clock.
pub(crate) fn chunk_has_content(obj: &Value) -> bool {
    let nonempty =
        |value: Option<&Value>| value.and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let Some(choices) = obj.get("choices").and_then(Value::as_array) else {
        return nonempty(obj.get("text"));
    };
    choices.iter().any(|choice| {
        if nonempty(choice.get("text")) {
            return true;
        }
        let Some(delta) = choice.get("delta") else {
            return false;
        };
        nonempty(delta.get("content"))
            || nonempty(delta.get("text"))
            || nonempty(delta.get("reasoning_content"))
            || delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| !calls.is_empty())
    })
}

/// Look at one SSE line; a "data:" JSON payload with "usage" fills the record,
/// and the first payload with real content starts the TTFT clock (measured
/// against the same `started` instant as latency_ms).
fn scan_usage_line(line: &[u8], record: &mut UsageRecord, started: Instant) {
    let line = line.trim_ascii();
    let Some(payload) = line.strip_prefix(b"data:") else {
        return;
    };
    let payload = payload.trim_ascii();
    if payload.is_empty() || payload == b"[DONE]" {
        return;
    }
    if let Ok(obj) = serde_json::from_slice::<Value>(payload) {
        take_usage(&obj, record);
        if record.ttft_ms.is_none() && chunk_has_content(&obj) {
            record.ttft_ms = Some(started.elapsed().as_millis() as i64);
        }
    }
}

/// Absorb the "usage" object (or llama.cpp "timings") of a buffered
/// (non-stream) reply.
pub(crate) fn absorb_usage(payload: &[u8], record: &mut UsageRecord) {
    // llama.cpp reports cache hits in "timings" even without a "usage" object,
    // so both markers have to open the parse.
    if !payload.windows(7).any(|w| w == b"\"usage\"")
        && !payload.windows(9).any(|w| w == b"\"timings\"")
    {
        return;
    }
    if let Ok(obj) = serde_json::from_slice::<Value>(payload) {
        take_usage(&obj, record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_sse_usage_line() {
        let mut rec = UsageRecord::default();
        let started = Instant::now();
        scan_usage_line(b"data: [DONE]\n", &mut rec, started);
        assert_eq!(rec.prompt_tokens, None);
        scan_usage_line(
            b"data: {\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5}}\n",
            &mut rec,
            started,
        );
        assert_eq!(rec.prompt_tokens, Some(3));
        assert_eq!(rec.completion_tokens, Some(5));
    }

    #[test]
    fn records_ttft_on_first_content_chunk_only() {
        let mut rec = UsageRecord::default();
        let started = Instant::now();
        // Role-only and empty deltas must not start the clock.
        scan_usage_line(
            b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n",
            &mut rec,
            started,
        );
        scan_usage_line(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"\"}}]}\n",
            &mut rec,
            started,
        );
        assert_eq!(rec.ttft_ms, None);
        scan_usage_line(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n",
            &mut rec,
            started,
        );
        let first = rec.ttft_ms.expect("ttft set on first content chunk");
        // A later content chunk must not overwrite the first measurement.
        scan_usage_line(
            b"data: {\"choices\":[{\"delta\":{\"content\":\" there\"}}]}\n",
            &mut rec,
            started,
        );
        assert_eq!(rec.ttft_ms, Some(first));
        // Completions-style chunks count too.
        let mut rec2 = UsageRecord::default();
        scan_usage_line(b"data: {\"text\":\"hello\"}\n", &mut rec2, started);
        assert!(rec2.ttft_ms.is_some());
        scan_usage_line(b"data: {\"text\":\"\"}\n", &mut rec2, started);
        let mut rec3 = UsageRecord::default();
        scan_usage_line(b"data: {\"text\":\"\"}\n", &mut rec3, started);
        assert_eq!(rec3.ttft_ms, None);
    }

    #[test]
    fn chunk_has_content_cases() {
        assert!(chunk_has_content(&serde_json::json!({
            "choices": [{"delta": {"content": "x"}}]
        })));
        assert!(chunk_has_content(&serde_json::json!({
            "choices": [{"text": "x"}]
        })));
        assert!(chunk_has_content(&serde_json::json!({
            "choices": [{"delta": {"text": "x"}}]
        })));
        assert!(!chunk_has_content(&serde_json::json!({
            "choices": [{"delta": {"role": "assistant"}}]
        })));
        assert!(!chunk_has_content(&serde_json::json!({
            "choices": [{"delta": {"content": ""}}]
        })));
        assert!(!chunk_has_content(
            &serde_json::json!({"usage": {"prompt_tokens": 1}})
        ));
        assert!(!chunk_has_content(&serde_json::json!({"choices": []})));
    }

    #[test]
    fn task_header_trimmed_and_capped() {
        let mut headers = HeaderMap::new();
        assert_eq!(extract_task(&headers), None);
        headers.insert("X-LOCAILITY-Task", "  my-task  ".parse().unwrap());
        assert_eq!(extract_task(&headers).as_deref(), Some("my-task"));
        headers.insert("X-LOCAILITY-Task", "   ".parse().unwrap());
        assert_eq!(extract_task(&headers), None);
        let long: String = "t".repeat(200);
        headers.insert("X-LOCAILITY-Task", long.parse().unwrap());
        assert_eq!(extract_task(&headers).map(|t| t.len()), Some(128));
    }

    #[test]
    fn absorbs_buffered_usage() {
        let mut rec = UsageRecord::default();
        absorb_usage(
            br#"{"usage": {"prompt_tokens": 7, "completion_tokens": 1}}"#,
            &mut rec,
        );
        assert_eq!(rec.prompt_tokens, Some(7));
        assert_eq!(rec.completion_tokens, Some(1));
        assert_eq!(rec.cached_prompt_tokens, None);
    }

    #[test]
    fn absorbs_cached_tokens_from_usage_and_timings() {
        // OpenAI-style prompt_tokens_details.cached_tokens.
        let mut rec = UsageRecord::default();
        absorb_usage(
            br#"{"usage": {"prompt_tokens": 100, "completion_tokens": 5,
                           "prompt_tokens_details": {"cached_tokens": 40}}}"#,
            &mut rec,
        );
        assert_eq!(rec.prompt_tokens, Some(100));
        assert_eq!(rec.cached_prompt_tokens, Some(40));
        // Flat usage.cached_tokens.
        let mut rec = UsageRecord::default();
        absorb_usage(
            br#"{"usage": {"prompt_tokens": 10, "cached_tokens": 3}}"#,
            &mut rec,
        );
        assert_eq!(rec.cached_prompt_tokens, Some(3));
        // llama.cpp timings.cache_n, with no usage object at all.
        let mut rec = UsageRecord::default();
        absorb_usage(
            br#"{"timings": {"prompt_n": 100, "cached_n": 0, "cache_n": 60}}"#,
            &mut rec,
        );
        assert_eq!(rec.cached_prompt_tokens, Some(60));
        assert_eq!(rec.prompt_tokens, None);
        // A negative cache_n (llama.cpp "no cache") records as zero cached.
        let mut rec = UsageRecord::default();
        absorb_usage(br#"{"timings": {"cache_n": -1}}"#, &mut rec);
        assert_eq!(rec.cached_prompt_tokens, Some(0));
        // Cached counts above the prompt total clamp down.
        let mut rec = UsageRecord::default();
        absorb_usage(
            br#"{"usage": {"prompt_tokens": 5, "prompt_tokens_details": {"cached_tokens": 99}}}"#,
            &mut rec,
        );
        assert_eq!(rec.cached_prompt_tokens, Some(5));
    }

    #[test]
    fn agent_falls_back_to_user_then_unknown() {
        let headers = HeaderMap::new();
        assert_eq!(
            extract_agent(&headers, &serde_json::json!({"user": "bob"})),
            "bob"
        );
        assert_eq!(extract_agent(&headers, &serde_json::json!({})), "unknown");
    }

    #[test]
    fn backend_url_keeps_authority() {
        assert_eq!(
            backend_url("http://127.0.0.1:9000/v1", "/v1/chat/completions").as_deref(),
            Some("http://127.0.0.1:9000/v1/chat/completions")
        );
    }
}
