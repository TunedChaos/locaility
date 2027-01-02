// crates/locaility-server/src/protocols/stream_adapter.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streaming SSE translation pipeline for native protocol adapters
//! (`/v1/messages` and `/v1/responses`), integrating `StreamLoopWatchdog`,
//! operator in-flight cancellation, `LiveTracker`, and node failover.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Instant;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use futures_util::{stream, Stream};
use http_body_util::BodyExt;
use serde_json::Value;

use super::{next_sse_data_line, ChunkTranslator, SseLine};
use crate::inflight_cancel::{AbortSignal, InFlightCancelGuard};
use crate::loop_guard::StreamLoopWatchdog;
use crate::node_failover;
use crate::proxy;
use crate::state::AppState;

/// Build a streaming translated `Response` from an upstream OpenAI SSE response.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_translated_stream_response(
    state: &AppState,
    status: StatusCode,
    mut resp_headers: HeaderMap,
    resp: hyper::Response<hyper::body::Incoming>,
    mut translator: Box<dyn ChunkTranslator>,
    mut finalizer: proxy::StreamFinalizer,
    mut watchdog: StreamLoopWatchdog,
    cancel_guard: InFlightCancelGuard,
    abort_sig: Arc<AbortSignal>,
    inference_started: Instant,
    model: String,
) -> Response {
    resp_headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    let _ = resp_headers.insert(
        axum::http::header::CONNECTION,
        HeaderValue::from_static("close"),
    );
    let mut source = Some(Box::pin(resp.into_body().into_data_stream()));
    let mut held_cancel = Some(cancel_guard);
    let live = proxy::live_enabled(state).then(|| state.live.clone());
    let failover_state = AppState::clone(state);
    let mut live_tokens = 0u64;
    let mut buf = BytesMut::new();
    let mut stall_timer: Option<Pin<Box<tokio::time::Sleep>>> = None;
    let mut finished = false;

    let out = stream::poll_fn(move |cx| loop {
        if finished {
            source = None;
            drop(held_cancel.take());
            finalizer.finalize();
            return Poll::Ready(None);
        }
        abort_sig.register_waker(cx.waker());
        if let Some(reason) = abort_sig.reason() {
            source = None;
            drop(held_cancel.take());
            finished = true;
            if let Some(tracker) = &live {
                tracker.append_output(&finalizer.slot_name, &format!("\n[cancelled: {reason}]"), 0);
            }
            finalizer.mark_user_cancelled(&reason, watchdog.total_estimated_tokens());
            finalizer.finalize();
            let mut events = Vec::new();
            translator.translate_error(
                "prompt_cancelled_by_user",
                crate::error::CANCELLED_PROMPT_MESSAGE,
                true,
                &mut events,
            );
            return Poll::Ready(Some(Ok(Bytes::from(events))));
        }
        let Some(src) = source.as_mut() else {
            finished = true;
            finalizer.finalize();
            return Poll::Ready(None);
        };
        match src.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                buf.extend_from_slice(&chunk);
                let mut events = Vec::new();
                let mut saw_done = false;
                while let Some(line) = next_sse_data_line(&mut buf) {
                    match line {
                        SseLine::Done => saw_done = true,
                        SseLine::Data(payload) => {
                            if let Some(tracker) = &live {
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
                                translator.absorb_usage(&obj, &mut finalizer.record);
                                if let Some(trip) = watchdog
                                    .inspect_chunk_value(&obj, finalizer.record.completion_tokens)
                                {
                                    source = None;
                                    drop(held_cancel.take());
                                    finished = true;
                                    if let Some(tracker) = &live {
                                        tracker.append_output(
                                            &finalizer.slot_name,
                                            &format!("\n[{}]", trip.message()),
                                            0,
                                        );
                                    }
                                    finalizer.mark_loop_aborted(trip.total_tokens());
                                    finalizer.finalize();
                                    translator.translate_error(
                                        "loop_aborted",
                                        &trip.message(),
                                        false,
                                        &mut events,
                                    );
                                    return Poll::Ready(Some(Ok(Bytes::from(events))));
                                }
                                translator.translate_chunk(&obj, &mut events);
                            }
                        }
                    }
                }
                if saw_done {
                    translator.translate_done(&mut events);
                    source = None;
                    drop(held_cancel.take());
                    finalizer.finalize();
                    finished = true;
                }
                if !events.is_empty() {
                    return Poll::Ready(Some(Ok(Bytes::from(events))));
                }
            }
            Poll::Ready(Some(Err(_err))) => {
                source = None;
                drop(held_cancel.take());
                if node_failover::failover_applies(&failover_state, &finalizer.slot_name) {
                    finalizer.mark_failed();
                    finalizer.finalize();
                    node_failover::mark_failed_slot(
                        &failover_state,
                        &finalizer.slot_name,
                        "mid-stream failure",
                    );
                    finished = true;
                    return Poll::Ready(Some(Ok(Bytes::from(node_failover::stream_error_event(
                        &format!(
                            "node '{}' dropped mid-stream while serving '{}'",
                            failover_state.scheduler.slot_node(&finalizer.slot_name),
                            model
                        ),
                    )))));
                }
                finalizer.mark_failed();
                finalizer.finalize();
                finished = true;
                return Poll::Ready(Some(Err(_err)));
            }
            Poll::Ready(None) => {
                source = None;
                drop(held_cancel.take());
                let mut events = Vec::new();
                translator.translate_done(&mut events);
                finalizer.finalize();
                finished = true;
                if events.is_empty() {
                    return Poll::Ready(None);
                }
                return Poll::Ready(Some(Ok(Bytes::from(events))));
            }
            Poll::Pending => {
                if let Some(deadline) = watchdog.next_stall_deadline() {
                    match stall_timer.as_mut() {
                        Some(t) => t.as_mut().reset(deadline),
                        None => stall_timer = Some(Box::pin(tokio::time::sleep_until(deadline))),
                    }
                    if let Some(t) = stall_timer.as_mut() {
                        if t.as_mut().poll(cx).is_ready() {
                            if let Some(trip) = watchdog.check_stall(Instant::now()) {
                                source = None;
                                drop(held_cancel.take());
                                finished = true;
                                if let Some(tracker) = &live {
                                    tracker.append_output(
                                        &finalizer.slot_name,
                                        &format!("\n[{}]", trip.message()),
                                        0,
                                    );
                                }
                                finalizer.mark_loop_aborted(trip.total_tokens());
                                finalizer.finalize();
                                let mut events = Vec::new();
                                translator.translate_error(
                                    "loop_aborted",
                                    &trip.message(),
                                    false,
                                    &mut events,
                                );
                                return Poll::Ready(Some(Ok(Bytes::from(events))));
                            }
                        }
                    }
                }
                return Poll::Pending;
            }
        }
    });

    let mut out_resp = match Response::builder()
        .status(status)
        .body(Body::from_stream(out))
    {
        Ok(r) => r,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    *out_resp.headers_mut() = resp_headers;
    out_resp
}
