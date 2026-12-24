// gateway/src/proxy_stream.rs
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
