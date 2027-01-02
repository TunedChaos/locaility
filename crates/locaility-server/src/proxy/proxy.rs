// crates/locaility-server/src/proxy/proxy.rs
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
//! exposed as pub helpers so the native protocol adapters in
//! protocols/ can reuse them unchanged.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::State;
use axum::http::header::CONNECTION;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use futures_util::{stream, Stream};
use http_body_util::BodyExt;
use serde_json::{json, Value};

use crate::events::{self, EventFields};
use crate::node_failover;
use crate::state::AppState;
#[cfg(test)]
use crate::usage::UsageRecord;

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
    if let Some(resp) = crate::lan::forwarder::maybe_forward_proxy_request(
        &state,
        "POST",
        &path,
        &headers,
        Some(&body_json),
    )
    .await
    {
        return resp;
    }
    // Privacy-safe KV-prefix routing hint (issue #78): hashes normalized
    // prompt prefix (after redaction/sanitization) and drops raw text immediately.
    let hint = crate::lb::extract_routing_hint(&headers, &body_json, &state.lb.config());
    // Remember the client's model string: raw is only re-serialized when
    // pool/auto-target resolution actually rewrites it (identical bytes otherwise).
    let requested_model = body_json
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let target = match resolve_model_and_rewrite(&state, &headers, &mut body_json) {
        Ok(target) => target,
        Err(err) => return err.into_response(),
    };
    let mut model = target.model;
    let profile_report =
        crate::admin_profiles::apply_for_state(&state, &headers, &path, &model, &mut body_json);
    if requested_model.as_deref() != Some(model.as_str())
        || secrets_redacted > 0
        || stripped > 0
        || profile_report.modified()
    {
        raw = Bytes::from(serde_json::to_vec(&body_json).unwrap_or_default());
    }
    let stream = json_truthy(body_json.get("stream"));
    let passive_joint = extract_passive_joint(&headers, &body_json);
    let mut record = init_usage_record(&headers, &body_json, &model, &path, stream);
    if record.reason.is_none() {
        record.reason = target.routing_source.map(|s| s.as_str().to_string());
    }
    let task_req = extract_task_request(&headers);
    // Issue #34: every proxied request gets a unique request id and an
    // optional one-shot callback URL for task-outcome notifications.
    let request_id = new_request_id();
    let callback_url = extract_callback_url_validated(&state, &headers);
    // Issue #45: persist sanitized, resolved prompt before acquiring a slot;
    // RAII guard deletes the row on completion, error, disconnect, or cancel.
    let queue_guard = enqueue_queued_prompt(
        &state,
        &request_id,
        &model,
        &path,
        &record,
        task_req.as_ref(),
        &body_json,
        &headers,
    );
    let prompt_uuid = queue_guard.prompt_uuid().to_string();

    let (mut dispatch, _guard, inference_started) = match acquire_dispatch_for_request(
        &state,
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
    let mut in_flight = InFlightGuard::new(
        &state,
        dispatch.slot_name.clone(),
        record.clone(),
        inference_started,
    )
    .with_queue(request_id.clone(), queue_guard);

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

    // Live view (issue #17): register active serving immediately once the slot
    // is dispatched (before awaiting upstream response headers) so non-streamed
    // and prefilling requests appear in /admin/live and /dashboard/ws right away;
    // transport failures clear the slot entry via InFlightGuard.
    let live_prompt = live_enabled(&state).then(|| String::from_utf8_lossy(&raw).into_owned());
    in_flight.begin_live(&state, &dispatch, &model, &task_req, live_prompt, &headers);
    let (cancel_guard, abort_sig) =
        state
            .inflight
            .register(&request_id, &dispatch, &model, record.task_id.clone());
    // Issue #2: a transport failure from a configured remote node marks the
    // node down and retries the request once on a healthy sibling; the local
    // backend keeps the plain 502 behavior.
    let send_res = tokio::select! {
        biased;
        reason = abort_sig.wait() => {
            drop(cancel_guard);
            return crate::inflight_cancel::finalize_buffered_user_cancel(
                &state,
                &mut in_flight,
                &mut record,
                &dispatch,
                &request_id,
                callback_url.as_deref(),
                inference_started,
                &reason,
                None,
            )
            .await;
        }
        sent = node_failover::send_with_failover(
            &state,
            &dispatch,
            &mut record,
            task_req.as_ref(),
            &mut model,
            target.pool.as_deref(),
            Some(&hint),
            &path,
            &raw,
            &headers,
            stream,
            inference_started,
            &mut in_flight,
        ) => sent,
    };
    let (resp, mut dispatch, inference_started, failed_over_slot) = match send_res {
        Ok(sent) => sent,
        Err(err_resp) => {
            drop(cancel_guard);
            in_flight.disarm_and_clear_live();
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
    state
        .inflight
        .update_dispatch(&request_id, &dispatch, &model);
    let live_req_id = in_flight.live_req_id();
    let status = resp.status();
    let mut resp_headers = build_locaility_headers(Some(resp.headers()), &model, &dispatch);
    if let Ok(hv) = HeaderValue::from_str(&prompt_uuid) {
        let _ = resp_headers.insert("X-LOCAILITY-Prompt-Id", hv);
    }
    crate::lb::stamp_lb_headers(
        &mut resp_headers,
        dispatch.route_kind,
        target.pool.as_deref(),
        target.resolved_via_alias_or_pool.then_some(model.as_str()),
    );
    crate::profiles::apply::stamp_profile_header(&mut resp_headers, &profile_report);
    if let Some(src) = target.routing_source {
        if let Ok(hv) = HeaderValue::from_str(src.as_str()) {
            let _ = resp_headers.insert("X-LOCAILITY-Routing-Source", hv);
        }
    }
    if target.cloud_bypass {
        let _ = resp_headers.insert("X-LOCAILITY-Cloud-Bypass", HeaderValue::from_static("true"));
    }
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
        // scanner watches for the usage chunk and the loop/abort watchdogs.
        let _ = resp_headers.insert(CONNECTION, HeaderValue::from_static("close"));
        let mut source = Some(Box::pin(resp.into_body().into_data_stream()));
        let mut held_cancel = Some(cancel_guard);
        let handed_queue = in_flight.handoff_to_stream();
        let mut finalizer = StreamFinalizer::new(
            &state,
            dispatch.slot_name.clone(),
            record,
            inference_started,
            live_req_id,
        )
        .with_task_events(request_id.clone(), callback_url)
        .with_queue_guard(handed_queue)
        .with_max_rounds(profile_report.max_rounds)
        .with_passive_joint(passive_joint);
        let eff_max_tokens = body_json
            .get("max_tokens")
            .or_else(|| body_json.get("max_completion_tokens"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        let loop_cfg = state
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .gateway
            .loop_guard
            .clone();
        let mut watchdog = crate::loop_guard::StreamLoopWatchdog::new(
            loop_cfg,
            &headers,
            eff_max_tokens,
            profile_report.thinking_model,
        );
        // Live view (issue #17): tap the same lines the usage scanner reads.
        let live = live_enabled(&state).then(|| state.live.clone());
        let mut live_tokens = 0u64;
        let mut buf = BytesMut::new();
        let mut stall_timer: Option<Pin<Box<tokio::time::Sleep>>> = None;
        // Issue #2: set when a mid-stream failure was handled (node marked
        // down, error event emitted) so later polls close the stream cleanly
        // instead of re-reporting the same transport error.
        let mut stream_failed = false;
        let out = stream::poll_fn(move |cx: &mut Context<'_>| {
            let Some(src) = source.as_mut() else {
                drop(held_cancel.take());
                finalizer.finalize();
                return Poll::Ready(None);
            };
            abort_sig.register_waker(cx.waker());
            if let Some(reason) = abort_sig.reason() {
                source = None;
                drop(held_cancel.take());
                if let Some(tracker) = &live {
                    tracker.append_output(
                        &finalizer.slot_name,
                        &format!("\n[cancelled: {reason}]"),
                        0,
                    );
                }
                finalizer.mark_user_cancelled(&reason, watchdog.total_estimated_tokens());
                finalizer.finalize();
                return Poll::Ready(Some(Ok(crate::loop_guard::openai_user_cancel_sse(&reason))));
            }
            match src.as_mut().poll_next(cx) {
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
                        if let Some(trip) =
                            watchdog.inspect_sse_line(&line, finalizer.record.completion_tokens)
                        {
                            source = None;
                            drop(held_cancel.take());
                            if let Some(tracker) = &live {
                                tracker.append_output(
                                    &finalizer.slot_name,
                                    &format!("\n[{}]", trip.message()),
                                    0,
                                );
                            }
                            finalizer.mark_loop_aborted(trip.total_tokens());
                            finalizer.finalize();
                            return Poll::Ready(Some(Ok(
                                crate::loop_guard::openai_loop_error_sse(&trip),
                            )));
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
                    drop(held_cancel.take());
                    if stream_failed {
                        source = None;
                        return Poll::Ready(None);
                    }
                    // A mid-stream drop is a failure regardless of the
                    // failover outcome: emit task.failed at finalize.
                    finalizer.mark_failed();
                    let shard_nodes = state.scheduler.slot_shard_nodes(&finalizer.slot_name);
                    if !shard_nodes.is_empty() {
                        stream_failed = true;
                        source = None;
                        finalizer.finalize();
                        let dropped = crate::sharding::health::mark_failed_sharded_slot(
                            &state,
                            &finalizer.slot_name,
                            &shard_nodes,
                            "mid-stream shard drop",
                        );
                        Poll::Ready(Some(Ok(Bytes::from(
                            crate::sharding::health::shard_stream_error_event(&dropped, &model),
                        ))))
                    } else if node_failover::failover_applies(&state, &finalizer.slot_name) {
                        stream_failed = true;
                        source = None;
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
                        source = None;
                        finalizer.finalize();
                        Poll::Ready(Some(Err(_err)))
                    }
                }
                Poll::Ready(None) => {
                    source = None;
                    drop(held_cancel.take());
                    finalizer.finalize();
                    Poll::Ready(None)
                }
                Poll::Pending => {
                    if let Some(deadline) = watchdog.next_stall_deadline() {
                        match stall_timer.as_mut() {
                            Some(t) => t.as_mut().reset(deadline),
                            None => {
                                stall_timer = Some(Box::pin(tokio::time::sleep_until(deadline)))
                            }
                        }
                        if let Some(t) = stall_timer.as_mut() {
                            if t.as_mut().poll(cx).is_ready() {
                                if let Some(trip) = watchdog.check_stall(std::time::Instant::now())
                                {
                                    source = None;
                                    drop(held_cancel.take());
                                    if let Some(tracker) = &live {
                                        tracker.append_output(
                                            &finalizer.slot_name,
                                            &format!("\n[{}]", trip.message()),
                                            0,
                                        );
                                    }
                                    finalizer.mark_loop_aborted(trip.total_tokens());
                                    finalizer.finalize();
                                    return Poll::Ready(Some(Ok(
                                        crate::loop_guard::openai_loop_error_sse(&trip),
                                    )));
                                }
                            }
                        }
                    }
                    Poll::Pending
                }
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

    // Non-stream: buffer the whole reply, absorb its usage, log it before the
    // client sees it (it may query /admin/usage the moment the reply lands),
    // then release the slot and send the bytes (spec 3.1). Issue #2: a
    // connection that dies mid-response retries once on a healthy sibling;
    // the client holds no bytes of the failed body yet, so a resend is safe.
    let collect_res = tokio::select! {
        biased;
        reason = abort_sig.wait() => {
            drop(cancel_guard);
            return crate::inflight_cancel::finalize_buffered_user_cancel(
                &state,
                &mut in_flight,
                &mut record,
                &dispatch,
                &request_id,
                callback_url.as_deref(),
                inference_started,
                &reason,
                None,
            )
            .await;
        }
        res = node_failover::collect_or_failover(
            &state,
            resp,
            &mut dispatch,
            &mut record,
            task_req.as_ref(),
            &mut model,
            target.pool.as_deref(),
            Some(&hint),
            &path,
            &raw,
            &headers,
            inference_started,
            failed_over_slot.is_none(),
            &mut in_flight,
        ) => res,
    };
    drop(cancel_guard);
    let (payload, collect_failed_slot) = match collect_res {
        Ok(result) => result,
        Err(err_resp) => {
            in_flight.disarm_and_clear_live();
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
    let live_req_id = in_flight.live_req_id();
    // Issue #2 / #78: the body collect failed over to a sibling or pool member,
    // so refresh model/slot/queue/LB headers and stamp the failover.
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
    absorb_usage(&payload, &mut record);
    record.latency_ms = Some(inference_started.elapsed().as_millis() as i64);
    crate::lb::record_usage_feedback(
        &state.lb,
        &dispatch.slot_name,
        &model,
        &record,
        record.status.is_some_and(|s| s >= 500),
    );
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
    state
        .usage
        .append_record_with_joint(record, passive_joint)
        .await;
    // Live view (issue #17): finalize before releasing the slot so the next
    // queued turn cannot race with this request's completion.
    finish_live_request(&state, &dispatch, &payload, live_req_id);
    in_flight.finish_queue_tracking(status.as_u16() < 400);
    state.scheduler.release(&dispatch.slot_name);
    // Task hold (issue #16): count this round; auto-release clears the claim.
    if let Some(task) = task_id {
        finalize_task_hold_with_cap(
            &state,
            &task,
            &dispatch.slot_name,
            profile_report.max_rounds,
        )
        .await;
    }
    let mut resp = match Response::builder().status(status).body(Body::from(payload)) {
        Ok(resp) => resp,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    *resp.headers_mut() = resp_headers;
    resp
}

/// Same as `finalize_task_hold`, honoring an optional per-model profile `max_rounds` cap.
pub async fn finalize_task_hold_with_cap(
    state: &AppState,
    task: &str,
    slot: &str,
    cap: Option<i64>,
) {
    if let Ok(Some(released)) = state.task_holds.finalize_with_cap(task, slot, cap).await {
        state.scheduler.release_task_hold(&released);
        state.queue_store.mark_interrupted_task_complete(&released);
    }
}

#[path = "proxy_helpers.rs"]
mod helpers;
#[path = "proxy_stream.rs"]
mod stream_util;

pub(crate) use helpers::post_backend_raw;
pub use helpers::{
    acquire_dispatch_excluding, acquire_dispatch_for_request, apply_secret_guard,
    backend_unreachable, build_locaility_headers, emit_task_cancelled, emit_task_cancelled_fields,
    emit_task_outcome, enqueue_queued_prompt, extract_callback_url_validated,
    extract_passive_joint, extract_task_request, finalize_task_hold, finish_live_request,
    init_usage_record, json_truthy, live_enabled, new_request_id, parse_json_body,
    resolve_model_and_rewrite, rewrite_api_model, scheduler_counts, stamp_record,
    start_live_tracking,
};
#[cfg(test)]
use helpers::{backend_url, extract_agent, extract_task};
use stream_util::scan_usage_line;
pub use stream_util::{
    absorb_usage, chunk_has_content, take_usage, InFlightGuard, StreamFinalizer,
};

#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;
