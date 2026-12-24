// gateway/src/proxy_helpers.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Request parsing, model resolution, dispatch, live tracking, and task-hold helpers for `crate::proxy`.

use std::time::Instant;

use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http_body_util::Full;
use serde_json::{json, Value};

use crate::clock;
use crate::error::GatewayError;
use crate::events::{self, EventFields};
use crate::state::AppState;
use crate::usage::UsageRecord;

use super::HOP_BY_HOP;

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
pub(super) fn extract_agent(headers: &HeaderMap, body: &Value) -> String {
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
pub(super) fn extract_task(headers: &HeaderMap) -> Option<String> {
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
pub(super) fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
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
pub(super) fn extract_callback_url(headers: &HeaderMap) -> Option<String> {
    let url = header_str(headers, "X-LOCAILITY-Callback-Url")?;
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    Some(url.to_string())
}

/// Extract and validate `X-LOCAILITY-Callback-Url` against
/// `gateway.webhook_allowed_hosts` (issues #34, #53). Rejections log only the
/// host name and return None.
pub(crate) fn extract_callback_url_validated(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<String> {
    let url = extract_callback_url(headers)?;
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

/// Process-wide request id counter: unique per gateway process together with
/// the millisecond timestamp prefix. No external crate needed (issue #34).
static REQUEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A unique request id for one proxied request: `req-<ms>-<counter>`.
pub(crate) fn new_request_id() -> String {
    let seq = REQUEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("req-{ms}-{seq}")
}

/// (free_slots, queued) scheduler counts for event attachment (issue #34).
pub(crate) fn scheduler_counts(scheduler: &crate::scheduler::Scheduler) -> (usize, usize) {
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
pub(super) fn spawn_callback(url: String, event: events::GatewayEvent) {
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
pub(crate) fn emit_task_outcome(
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

/// Emit `task.cancelled` when a queued prompt is cancelled by the user
/// (issue #46), firing the one-shot callback when present.
pub(crate) fn emit_task_cancelled(
    state: &AppState,
    record: &UsageRecord,
    request_id: &str,
    callback_url: Option<&str>,
    reason: &str,
) {
    let (free, queued) = scheduler_counts(&state.scheduler);
    let event = state.events.emit_fields(
        events::TASK_CANCELLED,
        EventFields::new()
            .model(record.model.clone())
            .task(record.task_id.clone())
            .request(Some(request_id))
            .counts(free, queued),
        json!({
            "status": "cancelled",
            "outcome": "cancelled",
            "do_not_resubmit": true,
            "cancel_reason": reason,
        }),
    );
    if let Some(url) = callback_url {
        spawn_callback(url.to_string(), event);
    }
}

/// Record a sanitized, model-resolved prompt into `QueueStore` before
/// acquiring a scheduler slot (issue #45).
pub(crate) fn enqueue_queued_prompt(
    state: &AppState,
    request_id: &str,
    model: &str,
    endpoint: &str,
    record: &UsageRecord,
    task_req: Option<&crate::task_holds::TaskRequest>,
    body_json: &Value,
) -> crate::queue_store::QueueGuard {
    let serialized = serde_json::to_string(body_json).unwrap_or_default();
    let (latest, full) = crate::live::prompt_parts(&serialized);
    let preview = latest.trim().to_string();
    let (step, steps_declared) = match task_req {
        Some(t) => (t.step, t.steps_declared),
        None => (None, None),
    };
    let rec = crate::queue_store::QueuedPromptRecord::new(
        request_id.to_string(),
        model.to_string(),
        endpoint.to_string(),
        record
            .agent
            .clone()
            .unwrap_or_else(|| "unknown".to_string()),
        record.task_id.clone(),
        step,
        steps_declared,
        preview,
        full,
    );
    state.queue_store.enqueue_guarded(rec)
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
pub(super) fn backend_url(base_url: &str, path: &str) -> Option<String> {
    let uri: Uri = base_url.parse().ok()?;
    let scheme = uri.scheme()?;
    let authority = uri.authority()?;
    Some(format!("{}://{}{}", scheme, authority, path))
}

/// Build the POST to send to the backend. Only Content-Type, Accept and (when
/// the gateway is told to) Authorization travel; the body length is derived
/// from the buffered request body.
pub(super) fn build_forward_request(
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

/// Acquire a slot for `model` with request-id cancellation tracking (issues
/// #45, #46). Optional `cancel_fmt` lets native protocol adapters format
/// `410 Gone` cancellation responses in their wire shape.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn acquire_dispatch_for_request(
    state: &AppState,
    model: &str,
    record: &mut UsageRecord,
    task: Option<&crate::task_holds::TaskRequest>,
    request_id: &str,
    callback_url: Option<&str>,
    cancel_fmt: Option<fn(&GatewayError) -> Response>,
) -> Result<
    (
        crate::scheduler::Dispatch,
        crate::scheduler::SlotGuard,
        Instant,
    ),
    Response,
> {
    acquire_dispatch_inner(
        state,
        model,
        record,
        task,
        &[],
        Some(request_id),
        callback_url,
        cancel_fmt,
    )
    .await
}

/// Like [`acquire_dispatch_for_request`] but the named slots are skipped while
/// placing (issue #2 failover retry).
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
    acquire_dispatch_inner(state, model, record, task, exclude, None, None, None).await
}

#[allow(clippy::too_many_arguments)]
async fn acquire_dispatch_inner(
    state: &AppState,
    model: &str,
    record: &mut UsageRecord,
    task: Option<&crate::task_holds::TaskRequest>,
    exclude: &[String],
    request_id: Option<&str>,
    callback_url: Option<&str>,
    cancel_fmt: Option<fn(&GatewayError) -> Response>,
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
        .acquire_excluding_with_request(model, task_id, exclude, request_id)
        .await
    {
        Ok(pair) => pair,
        Err(err) => {
            if let Some(tid) = task_id {
                let _ = state.task_holds.dequeue(tid).await;
            }
            if let Some(reason) = err.cancel_reason.clone() {
                record.status = Some(err.status.as_u16() as i64);
                record.outcome = Some("cancelled".to_string());
                record.latency_ms = Some(acquire_started.elapsed().as_millis() as i64);
                state.usage.append(record.clone()).await;
                if let Some(rid) = request_id {
                    emit_task_cancelled(state, record, rid, callback_url, &reason);
                }
                let resp = match cancel_fmt {
                    Some(fmt) => fmt(&err),
                    None => err.into_response(),
                };
                return Err(resp);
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
