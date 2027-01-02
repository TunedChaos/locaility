// crates/locaility-server/src/proxy/inflight_cancel.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Active in-flight request cancellation registry and `POST /admin/live/{target}/cancel`.
//!
//! Tracks dispatched requests while they are actively generating (both streaming
//! SSE and buffered non-streaming responses) without mutating the v1 queue-only
//! `POST /admin/queue/{request_id}/cancel` (`409 prompt_already_running`) contract.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Waker;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::task::AtomicWaker;
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::admin::authorized;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::scheduler::Dispatch;
use crate::state::AppState;
use crate::usage::UsageRecord;

const DEFAULT_CANCEL_REASON: &str = "user_cancelled";
const MAX_CANCEL_BODY_BYTES: usize = 64 * 1024;

/// Shared one-shot cancellation signal polled by active SSE streams (`AtomicWaker`)
/// and awaited by buffered non-streaming requests (`Notify`).
#[derive(Default)]
pub struct AbortSignal {
    reason: OnceLock<String>,
    stream_waker: AtomicWaker,
    async_notify: Notify,
}

impl AbortSignal {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Trigger cancellation once; returns `true` if this call set the reason.
    pub fn trigger(&self, reason: &str) -> bool {
        let clean = sanitize_reason(reason);
        let won = self.reason.set(clean).is_ok();
        self.stream_waker.wake();
        self.async_notify.notify_waiters();
        won
    }

    /// Register the stream task waker before checking [`Self::reason`].
    pub fn register_waker(&self, waker: &Waker) {
        self.stream_waker.register(waker);
    }

    /// Non-blocking check returning the cancellation reason once triggered.
    pub fn reason(&self) -> Option<String> {
        self.reason.get().cloned()
    }

    /// Async wait used in `tokio::select!` around buffered upstream calls.
    pub async fn wait(&self) -> String {
        loop {
            let notified = self.async_notify.notified();
            if let Some(r) = self.reason() {
                return r;
            }
            notified.await;
            if let Some(r) = self.reason() {
                return r;
            }
        }
    }
}

#[derive(Clone)]
struct InFlightEntry {
    request_id: String,
    slot_name: String,
    slot_uuid: String,
    node_name: String,
    model: String,
    task_id: Option<String>,
    signal: Arc<AbortSignal>,
}

/// Snapshot returned when an active generation is cancelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelledLiveInfo {
    pub request_id: String,
    pub slot: String,
    pub node: String,
    pub model: String,
    pub task_id: Option<String>,
    pub reason: String,
}

/// Outcome of `InFlightRegistry::cancel_target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveCancelOutcome {
    Cancelled(CancelledLiveInfo),
    Superseded { active_request_id: String },
    NotFound,
}

/// Process-wide registry of actively executing requests on `AppState`.
#[derive(Default)]
pub struct InFlightRegistry {
    entries: Mutex<HashMap<String, InFlightEntry>>,
}

/// RAII guard unregistering a finished or dropped request from [`InFlightRegistry`].
pub struct InFlightCancelGuard {
    registry: Arc<InFlightRegistry>,
    request_id: String,
    armed: bool,
}

impl Drop for InFlightCancelGuard {
    fn drop(&mut self) {
        if self.armed {
            self.armed = false;
            self.registry.remove(&self.request_id);
        }
    }
}

impl InFlightRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn register(
        self: &Arc<Self>,
        request_id: &str,
        dispatch: &Dispatch,
        model: &str,
        task_id: Option<String>,
    ) -> (InFlightCancelGuard, Arc<AbortSignal>) {
        let signal = AbortSignal::new();
        let entry = InFlightEntry {
            request_id: request_id.to_string(),
            slot_name: dispatch.slot_name.clone(),
            slot_uuid: dispatch.slot_uuid.clone(),
            node_name: dispatch.node_name.clone(),
            model: model.to_string(),
            task_id,
            signal: Arc::clone(&signal),
        };
        self.lock().insert(request_id.to_string(), entry);
        (
            InFlightCancelGuard {
                registry: Arc::clone(self),
                request_id: request_id.to_string(),
                armed: true,
            },
            signal,
        )
    }

    /// Refresh slot/node attribution if `send_with_failover` retried on a sibling slot.
    pub fn update_dispatch(&self, request_id: &str, dispatch: &Dispatch, model: &str) {
        let mut map = self.lock();
        if let Some(entry) = map.get_mut(request_id) {
            entry.slot_name = dispatch.slot_name.clone();
            entry.slot_uuid = dispatch.slot_uuid.clone();
            entry.node_name = dispatch.node_name.clone();
            entry.model = model.to_string();
        }
    }

    pub fn remove(&self, request_id: &str) {
        self.lock().remove(request_id);
    }

    /// Cancel every actively generating request dispatched onto `node_name`
    /// (issue #168 M4: default `cancel` policy when a paired worker is revoked).
    pub fn cancel_all_for_node(&self, node_name: &str, reason: &str) -> usize {
        let trimmed = node_name.trim();
        if trimmed.is_empty() {
            return 0;
        }
        let clean_reason = sanitize_reason(reason);
        let matches: Vec<InFlightEntry> = {
            let map = self.lock();
            map.values()
                .filter(|e| e.node_name == trimmed)
                .cloned()
                .collect()
        };
        let mut count = 0usize;
        for entry in matches {
            if entry.signal.trigger(&clean_reason) {
                count += 1;
            }
        }
        count
    }

    /// Cancel an active request matched by `request_id`, `slot_name`, or `slot_uuid`.
    pub fn cancel_target(
        &self,
        target: &str,
        reason: &str,
        expected_request_id: Option<&str>,
    ) -> LiveCancelOutcome {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return LiveCancelOutcome::NotFound;
        }
        let clean_reason = sanitize_reason(reason);
        let found = {
            let map = self.lock();
            if let Some(exact) = map.get(trimmed) {
                Some(exact.clone())
            } else {
                let mut by_slot: Vec<&InFlightEntry> = map
                    .values()
                    .filter(|e| {
                        crate::slot_identity::matches_entity_ref(
                            &e.slot_name,
                            &e.slot_uuid,
                            trimmed,
                        )
                    })
                    .collect();
                by_slot.sort_by(|a, b| a.request_id.cmp(&b.request_id));
                by_slot.last().copied().cloned()
            }
        };
        let Some(entry) = found else {
            return LiveCancelOutcome::NotFound;
        };
        if let Some(exp) = expected_request_id.map(str::trim).filter(|s| !s.is_empty()) {
            if entry.request_id != exp {
                return LiveCancelOutcome::Superseded {
                    active_request_id: entry.request_id,
                };
            }
        }
        entry.signal.trigger(&clean_reason);
        let eff_reason = entry.signal.reason().unwrap_or(clean_reason);
        LiveCancelOutcome::Cancelled(CancelledLiveInfo {
            request_id: entry.request_id,
            slot: entry.slot_name,
            node: entry.node_name,
            model: entry.model,
            task_id: entry.task_id,
            reason: eff_reason,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, InFlightEntry>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn sanitize_reason(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_CANCEL_REASON.to_string()
    } else {
        trimmed.chars().take(128).collect()
    }
}

fn parse_live_cancel_body(body: &Bytes) -> Result<(String, Option<String>), GatewayError> {
    if body.is_empty() {
        return Ok((DEFAULT_CANCEL_REASON.to_string(), None));
    }
    let val: Value = crate::safe_json::parse_bounded_json_object(body, MAX_CANCEL_BODY_BYTES)
        .map_err(GatewayError::invalid_request)?;
    let reason = val
        .get("reason")
        .and_then(Value::as_str)
        .map(sanitize_reason)
        .unwrap_or_else(|| DEFAULT_CANCEL_REASON.to_string());
    let expected = val
        .get("expected_request_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok((reason, expected))
}

/// `POST /admin/live/{target}/cancel`: abort an actively generating request by
/// `request_id` or `slot` name/UUID. Emits user-cancellation semantics (`do_not_resubmit`)
/// without marking worker nodes down or penalizing model scorecards.
pub async fn admin_live_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(target): Path<String>,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (reason, expected_req) = match parse_live_cancel_body(&body) {
        Ok(pair) => pair,
        Err(err) => return err.into_response(),
    };
    match state
        .inflight
        .cancel_target(&target, &reason, expected_req.as_deref())
    {
        LiveCancelOutcome::Cancelled(info) => json_response(
            StatusCode::OK,
            &json!({
                "cancelled": true,
                "request_id": info.request_id,
                "slot": info.slot,
                "node": info.node,
                "model": info.model,
                "task_id": info.task_id,
                "reason": info.reason,
            }),
        ),
        LiveCancelOutcome::Superseded { active_request_id } => json_response(
            StatusCode::CONFLICT,
            &json!({
                "error": {
                    "message": "target slot has already moved on to a newer request_id",
                    "type": "gateway",
                    "code": "request_superseded",
                },
                "active_request_id": active_request_id,
            }),
        ),
        LiveCancelOutcome::NotFound => json_response(
            StatusCode::NOT_FOUND,
            &json!({
                "error": {
                    "message": format!("no active in-flight generation matching '{target}'"),
                    "type": "invalid_request_error",
                    "code": "not_found",
                },
                "target": target,
            }),
        ),
    }
}

/// Finalize a buffered (`stream: false`) request that was cancelled mid-flight by operator abort.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn finalize_buffered_user_cancel(
    state: &AppState,
    in_flight: &mut crate::proxy::InFlightGuard,
    record: &mut UsageRecord,
    dispatch: &Dispatch,
    request_id: &str,
    callback_url: Option<&str>,
    started: Instant,
    reason: &str,
    cancel_fmt: Option<fn(&GatewayError) -> Response>,
) -> Response {
    let live_id = in_flight.live_req_id();
    state
        .live
        .append_output(&dispatch.slot_name, &format!("\n[cancelled: {reason}]"), 0);
    state.live.finish_request_with_stop_reason(
        &dispatch.slot_name,
        live_id,
        None,
        Some("cancelled"),
    );
    in_flight.finish_queue_tracking(false);
    record.status = Some(StatusCode::GONE.as_u16() as i64);
    record.outcome = Some("cancelled".to_string());
    record.latency_ms = Some(started.elapsed().as_millis() as i64);
    let task_id = record.task_id.clone();
    state.scheduler.release(&dispatch.slot_name);
    if let Some(ref task) = task_id {
        let _ = state.task_holds.release(task).await;
        state.scheduler.release_task_hold(task);
    }
    crate::proxy::emit_task_cancelled(state, record, request_id, callback_url, reason);
    state.usage.append_record(record.clone()).await;
    let err = GatewayError::prompt_cancelled(reason);
    match cancel_fmt {
        Some(fmt) => fmt(&err),
        None => err.into_response(),
    }
}

/// Client helper calling `POST /admin/live/{target}/cancel` on the configured gateway
/// (shared by `locaility tui` `[x]` abort and MCP `locaility_unload` `abort`).
pub async fn abort_live_target_http(
    cfg: &crate::config::Config,
    target: &str,
    reason: &str,
) -> Result<Value, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("abort target must be a non-empty slot name or request_id".to_string());
    }
    let url = format!(
        "{}/admin/live/{}/cancel",
        crate::cli_use::gateway_url(cfg),
        crate::http_client::url_encode_component(trimmed)
    );
    let body = json!({ "reason": sanitize_reason(reason) });
    match crate::http_client::post_json(&url, &crate::cli_use::admin_headers(cfg), &body, 15.0)
        .await
    {
        Ok((200..=299, res)) => Ok(res),
        Ok((404, _)) => Err(format!("no active generation matching '{trimmed}'")),
        Ok((code, res)) => {
            let msg = res
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("abort failed");
            Err(format!("gateway HTTP {code}: {msg}"))
        }
        Err(e) => Err(format!("gateway request failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dispatch(slot: &str) -> Dispatch {
        Dispatch {
            slot_name: slot.to_string(),
            slot_uuid: "86e51369-3d87-4a7b-adce-82d97f82a907".to_string(),
            node_name: "worker-3900x".to_string(),
            node_uuid: "a8f9c35e-2c59-4421-9bbd-5d7f8366d689".to_string(),
            base_url: "http://127.0.0.1:18766".to_string(),
            queue_ms: 0,
            api_model: None,
            route_kind: "single-slot",
        }
    }

    #[tokio::test]
    async fn registry_cancels_by_request_id_or_slot_and_guards_superseded_id() {
        let reg = InFlightRegistry::new();
        let disp = sample_dispatch("worker-gpu");
        let (guard, sig) = reg.register("req_alpha", &disp, "qwen3-4b", Some("t1".into()));

        assert!(matches!(
            reg.cancel_target("worker-gpu", "stop", Some("req_stale")),
            LiveCancelOutcome::Superseded { ref active_request_id } if active_request_id == "req_alpha"
        ));
        assert!(sig.reason().is_none());

        let out = reg.cancel_target("worker-gpu", "  operator_stop  ", Some("req_alpha"));
        assert!(matches!(
            out,
            LiveCancelOutcome::Cancelled(ref c)
                if c.request_id == "req_alpha" && c.slot == "worker-gpu" && c.reason == "operator_stop"
        ));
        assert_eq!(sig.wait().await, "operator_stop");

        drop(guard);
        assert_eq!(
            reg.cancel_target("req_alpha", "again", None),
            LiveCancelOutcome::NotFound
        );
    }
}
