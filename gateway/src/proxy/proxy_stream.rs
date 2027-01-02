// gateway/src/proxy/proxy_stream.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streaming response finalization and SSE usage extraction for `crate::proxy`.

use std::time::Instant;

use serde_json::Value;

use crate::state::AppState;
use crate::usage::{UsageDb, UsageRecord};

use super::{emit_task_outcome, new_request_id};

/// Writes the usage row and releases the slot exactly once, when a streamed
/// reply ends, fails, or is dropped because the client went away (spec 5.8).
/// Also emits the terminal task event and fires the one-shot callback (issue
/// #34); finalize runs in sync context (Drop and the stream poll), so the
/// callback is spawned through the current runtime handle when there is one.
pub(crate) struct StreamFinalizer {
    usage: std::sync::Arc<UsageDb>,
    scheduler: crate::scheduler::Scheduler,
    lb: std::sync::Arc<crate::lb::LoadBalancer>,
    task_holds: crate::task_holds::TaskHolds,
    /// Event bus for the terminal task event (issue #34).
    events: std::sync::Arc<crate::events::EventBus>,
    queue_store: std::sync::Arc<crate::queue_store::QueueStore>,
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
    /// Set when dropped before the stream finished (client disconnected or
    /// cancelled mid-stream): marks outcome as "disconnected" and releases any
    /// active task hold so cancelled clients never strand slots.
    disconnected: bool,
    /// Set when aborted mid-stream by operator cancellation (`POST /admin/live/{target}/cancel`).
    user_cancelled: Option<String>,
    /// Optional non-normal terminal reason (`"loop_aborted"` or `"cancelled"`) stamped onto `LiveTracker`.
    stop_reason: Option<String>,
    /// Mutable while the stream runs: the translating stream wrapper copies
    /// prompt/completion token counts into it as chunks pass through.
    pub(crate) record: UsageRecord,
    started: Instant,
    finalized: bool,
    /// RAII cleanup handle for the crash-durable queue store (issue #45).
    queue_guard: Option<crate::queue_store::QueueGuard>,
    /// Optional per-model profile `max_rounds` cap override.
    max_rounds_override: Option<i64>,
    passive_joint: Option<(String, String)>,
}

struct LiveTrackingCtx {
    prompt_text: String,
    task_req: Option<crate::task_holds::TaskRequest>,
    headers: axum::http::HeaderMap,
}

/// RAII cancellation guard covering the window between `acquire_dispatch`
/// (which increments `in_flight` and may bind a task hold) and either stream
/// handoff (`StreamFinalizer`) or explicit `scheduler.release`. If the client
/// disconnects while awaiting backend headers or a buffered response body,
/// dropping this guard frees `in_flight`, clears live view state, records
/// `outcome = "disconnected"`, and releases the cancelled task's hold.
pub(crate) struct InFlightGuard {
    usage: std::sync::Arc<UsageDb>,
    scheduler: crate::scheduler::Scheduler,
    task_holds: crate::task_holds::TaskHolds,
    live: std::sync::Arc<crate::live::LiveTracker>,
    slot_name: String,
    live_req_id: Option<u64>,
    live_ctx: Option<LiveTrackingCtx>,
    record: UsageRecord,
    started: Instant,
    armed: bool,
    request_id: Option<String>,
    queue_guard: Option<crate::queue_store::QueueGuard>,
}

impl InFlightGuard {
    pub(crate) fn new(
        state: &AppState,
        slot_name: String,
        record: UsageRecord,
        started: Instant,
    ) -> Self {
        Self {
            usage: std::sync::Arc::clone(&state.usage),
            scheduler: state.scheduler.clone(),
            task_holds: state.task_holds.clone(),
            live: std::sync::Arc::clone(&state.live),
            slot_name,
            live_req_id: None,
            live_ctx: None,
            record,
            started,
            armed: true,
            request_id: None,
            queue_guard: None,
        }
    }

    pub(crate) fn with_queue(
        mut self,
        request_id: String,
        queue_guard: crate::queue_store::QueueGuard,
    ) -> Self {
        let node = self.scheduler.slot_node(&self.slot_name);
        queue_guard.mark_running(&self.slot_name, &node);
        self.request_id = Some(request_id);
        self.queue_guard = Some(queue_guard);
        self
    }

    /// Start live-view tracking as soon as the slot is acquired (before awaiting
    /// upstream response headers) so non-streamed and prefilling requests appear
    /// actively serving immediately, and retain context for sibling failover.
    pub(crate) fn begin_live(
        &mut self,
        state: &AppState,
        dispatch: &crate::scheduler::Dispatch,
        model: &str,
        task_req: &Option<crate::task_holds::TaskRequest>,
        prompt_text: Option<String>,
        headers: &axum::http::HeaderMap,
    ) -> Option<u64> {
        let prompt = prompt_text?;
        let id = super::start_live_tracking(state, dispatch, model, task_req, &prompt, headers);
        if let Some(ref req_id) = self.request_id {
            state
                .live
                .attach_gateway_request_id(&dispatch.slot_name, id, req_id);
        }
        self.live_req_id = Some(id);
        self.live_ctx = Some(LiveTrackingCtx {
            prompt_text: prompt,
            task_req: task_req.clone(),
            headers: headers.clone(),
        });
        Some(id)
    }

    pub(crate) fn live_req_id(&self) -> Option<u64> {
        self.live_req_id
    }

    pub(crate) fn rearm_with_live(
        &mut self,
        state: &AppState,
        dispatch: &crate::scheduler::Dispatch,
        model: &str,
        started: Instant,
    ) {
        self.slot_name = dispatch.slot_name.clone();
        self.record.slot = Some(dispatch.slot_name.clone());
        self.live_req_id = self.live_ctx.as_ref().map(|ctx| {
            let id = super::start_live_tracking(
                state,
                dispatch,
                model,
                &ctx.task_req,
                &ctx.prompt_text,
                &ctx.headers,
            );
            if let Some(ref req_id) = self.request_id {
                state
                    .live
                    .attach_gateway_request_id(&dispatch.slot_name, id, req_id);
            }
            id
        });
        self.started = started;
        self.armed = true;
        if let Some(ref qg) = self.queue_guard {
            let node = self.scheduler.slot_node(&dispatch.slot_name);
            qg.mark_running(&dispatch.slot_name, &node);
        }
    }

    pub(crate) fn set_model(&mut self, model: &str) {
        self.record.model = Some(model.to_string());
    }

    pub(crate) fn disarm_and_clear_live(&mut self) {
        self.armed = false;
        if let Some(id) = self.live_req_id.take() {
            self.live.remove_slot_if(&self.slot_name, Some(id));
        }
    }

    /// Transfer queue-store and running-request ownership to `StreamFinalizer`.
    pub(crate) fn handoff_to_stream(&mut self) -> Option<crate::queue_store::QueueGuard> {
        self.armed = false;
        self.request_id = None;
        self.queue_guard.take()
    }

    /// Clear running-request and queue-store bookkeeping on non-stream finish.
    pub(crate) fn finish_queue_tracking(&mut self, succeeded: bool) {
        self.armed = false;
        if let Some(rid) = self.request_id.take() {
            self.scheduler.clear_running(&rid);
        }
        if let Some(mut qg) = self.queue_guard.take() {
            qg.finish_with_outcome(succeeded, None);
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Some(rid) = self.request_id.take() {
            self.scheduler.clear_running(&rid);
        }
        if let Some(mut qg) = self.queue_guard.take() {
            qg.finish();
        }
        if !self.armed {
            return;
        }
        self.armed = false;
        self.record.outcome = Some("disconnected".to_string());
        self.record.latency_ms = Some(self.started.elapsed().as_millis() as i64);
        self.usage.append_sync(&self.record);
        if let Some(id) = self.live_req_id {
            self.live.remove_slot_if(&self.slot_name, Some(id));
        }
        self.scheduler.release(&self.slot_name);
        if let Some(task) = self.record.task_id.clone() {
            let _ = self.task_holds.release_sync(&task);
            self.scheduler.release_task_hold(&task);
        }
    }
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
            lb: std::sync::Arc::clone(&state.lb),
            task_holds: state.task_holds.clone(),
            events: std::sync::Arc::clone(&state.events),
            queue_store: std::sync::Arc::clone(&state.queue_store),
            live: std::sync::Arc::clone(&state.live),
            live_req_id,
            slot_name,
            node,
            // Protocol adapters do not carry the task headers; they still get
            // a terminal event with a fresh request id and no callback.
            request_id: new_request_id(),
            callback_url: None,
            failed: false,
            disconnected: false,
            user_cancelled: None,
            stop_reason: None,
            record,
            started,
            finalized: false,
            queue_guard: None,
            max_rounds_override: None,
            passive_joint: None,
        }
    }

    pub(crate) fn with_passive_joint(mut self, passive_joint: Option<(String, String)>) -> Self {
        self.passive_joint = passive_joint;
        self
    }

    /// Override the task-hold fix-round cap with the resolved model profile's `max_rounds`.
    pub(crate) fn with_max_rounds(mut self, cap: Option<i64>) -> Self {
        self.max_rounds_override = cap.filter(|&n| n > 0);
        self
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

    /// Attach the queue-store guard transferred from `InFlightGuard` (issue #45).
    pub(crate) fn with_queue_guard(
        mut self,
        queue_guard: Option<crate::queue_store::QueueGuard>,
    ) -> Self {
        self.queue_guard = queue_guard;
        self
    }

    /// Mark the stream as failed before [`StreamFinalizer::finalize`] so the
    /// terminal event is task.failed (issue #34).
    pub(crate) fn mark_failed(&mut self) {
        self.failed = true;
    }

    /// Mark the stream aborted by [`crate::loop_guard::StreamLoopWatchdog`]:
    /// records `outcome = "loop_aborted"`, populates fallback token estimate if
    /// no backend usage chunk arrived yet, and flags failure for LB/scorecard feedback.
    pub(crate) fn mark_loop_aborted(&mut self, estimated_tokens: u64) {
        self.failed = true;
        self.stop_reason = Some("loop_aborted".to_string());
        self.record.outcome = Some("loop_aborted".to_string());
        if self.record.completion_tokens.unwrap_or(0) <= 0 && estimated_tokens > 0 {
            self.record.completion_tokens = Some(estimated_tokens as i64);
        }
    }

    /// Mark the stream cancelled by an operator (`POST /admin/live/{target}/cancel`):
    /// records `outcome = "cancelled"`, skips model scorecard/LB error penalties,
    /// releases active task holds, and emits `task.cancelled`.
    pub(crate) fn mark_user_cancelled(&mut self, reason: &str, estimated_tokens: u64) {
        self.failed = false;
        self.user_cancelled = Some(reason.to_string());
        self.stop_reason = Some("cancelled".to_string());
        self.record.outcome = Some("cancelled".to_string());
        if self.record.completion_tokens.unwrap_or(0) <= 0 && estimated_tokens > 0 {
            self.record.completion_tokens = Some(estimated_tokens as i64);
        }
    }

    pub(crate) fn finalize(&mut self) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        let cancel_reason = self.user_cancelled.clone();
        if self.disconnected && cancel_reason.is_none() {
            self.failed = true;
            self.record.outcome = Some("disconnected".to_string());
        }
        self.record.latency_ms = Some(self.started.elapsed().as_millis() as i64);
        if cancel_reason.is_none() {
            if let Some(model) = self.record.model.as_deref() {
                crate::lb::record_usage_feedback(
                    &self.lb,
                    &self.slot_name,
                    model,
                    &self.record,
                    self.failed,
                );
            }
        }
        self.usage
            .append_record_sync_with_joint(&mut self.record, self.passive_joint.as_ref());
        // Finalize live state BEFORE releasing the slot so a queued turn
        // starting immediately cannot race with this completion.
        if self.disconnected && cancel_reason.is_none() {
            if let Some(id) = self.live_req_id {
                self.live.remove_slot_if(&self.slot_name, Some(id));
            }
        } else {
            self.live.finish_request_with_stop_reason(
                &self.slot_name,
                self.live_req_id,
                None,
                self.stop_reason.as_deref(),
            );
        }
        let succeeded = cancel_reason.is_none()
            && !self.failed
            && !self.disconnected
            && !self.record.status.is_some_and(|status| status >= 400);
        self.scheduler.clear_running(&self.request_id);
        if let Some(mut qg) = self.queue_guard.take() {
            qg.finish_with_outcome(succeeded, None);
        }
        self.scheduler.release(&self.slot_name);
        // Task hold (issue #16 / #55): on normal completion count one round and
        // preserve multi-round holds until steps_done or fix_round_cap; on
        // client disconnect or operator cancellation release the task's hold so a
        // cancelled client never strands the slot.
        if let Some(task) = self.record.task_id.clone() {
            if self.disconnected || cancel_reason.is_some() {
                let _ = self.task_holds.release_sync(&task);
                self.scheduler.release_task_hold(&task);
            } else if let Ok(Some(released)) = self.task_holds.finalize_sync_with_cap(
                &task,
                &self.slot_name,
                self.max_rounds_override,
            ) {
                self.scheduler.release_task_hold(&released);
                self.queue_store.mark_interrupted_task_complete(&released);
            }
        }
        if let Some(reason) = cancel_reason {
            super::emit_task_cancelled_fields(
                &self.events,
                &self.scheduler,
                &self.record,
                &self.request_id,
                self.callback_url.as_deref(),
                &reason,
            );
            return;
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
        if !self.finalized {
            self.disconnected = true;
            self.finalize();
        }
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
            || nonempty(delta.get("reasoning"))
            || delta
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| !calls.is_empty())
    })
}

/// Look at one SSE line; a "data:" JSON payload with "usage" fills the record,
/// and the first payload with real content starts the TTFT clock (measured
/// against the same `started` instant as latency_ms).
pub(super) fn scan_usage_line(line: &[u8], record: &mut UsageRecord, started: Instant) {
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
