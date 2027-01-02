// crates/locaility-server/src/admin/live.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live view of the slots that are running right now (issue #17, part 1).
//!
//! Every proxied request is tapped for its prompt and its streamed (or final)
//! output, and the result is kept per slot in memory only: bounded buffers,
//! never written to the usage database, never logged, and gone when the
//! gateway process exits. The dashboard reads the snapshot over GET
//! /admin/live or the /dashboard/ws stream; the access rules live in
//! [`is_live_allowed`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::clock;

/// Per-slot prompt and output buffers are capped so a long session cannot
/// grow memory without bound.
/// The prompt preview shows the start and the end of the prompt with the
/// middle trimmed once the text is longer than this many characters.
const PREVIEW_MAX_CHARS: usize = 400;
/// Characters kept at the start and at the end of the trimmed preview.
const PREVIEW_HEAD_CHARS: usize = 200;
const PREVIEW_TAIL_CHARS: usize = 150;
/// Change notifications are broadcast to dashboard WebSocket subscribers;
/// slow subscribers that lag behind simply miss intermediate states.
const NOTIFY_CAPACITY: usize = 128;
/// Default line cap per live pane (dashboard.live_max_lines). Prompt and
/// output buffers keep at most this many lines, matching the dashboard.
pub const DEFAULT_MAX_LINES: usize = 500;
/// Hard byte ceiling per buffer, a safety net for pathological single lines.
const HARD_MAX_BYTES: usize = 1024 * 1024;
/// How long a finished non-streamed request stays visible with its final
/// output before the slot entry is dropped.
const DONE_KEEP: std::time::Duration = std::time::Duration::from_secs(60);

/// Request metadata for a live slot entry (issue #17): the task fields come
/// from the X-LOCAILITY task headers, the fix-round count from the task hold,
/// and the node from the scheduler (issue #50).
pub struct StartMeta<'a> {
    pub model: &'a str,
    pub task: Option<String>,
    pub step: Option<i64>,
    pub steps_declared: Option<i64>,
    pub round: i64,
    /// Node that owns the slot; empty falls back to "local".
    pub node: &'a str,
    /// Execution device of the slot ("gpu", "hybrid", "cpu", "nvme"); empty falls back to "gpu".
    pub device: &'a str,
    /// Effective 4-tier execution mode ("gpu", "hybrid", "cpu", "nvme"); empty falls back to `device`.
    pub execution_mode: &'a str,
    /// Effective runtime engine (for example "llamacpp", "ktransformers", "airllm"); empty omits.
    pub runtime: &'a str,
    /// Request urgency ("interactive", "normal", "background"); empty omits.
    pub urgency: &'a str,
    pub prompt: &'a str,
}

/// One slot's live view. All content is in memory only and bounded.
#[derive(Debug, Clone)]
pub struct LiveSlot {
    /// Per-request monotonic id so a finishing request never clears a newer one.
    pub request_id: u64,
    /// Gateway request id (`req_...`) used by `POST /admin/live/{target}/cancel`.
    pub gateway_request_id: Option<String>,
    /// Non-normal terminal reason (`"loop_aborted"` or `"cancelled"`) shown during `DONE_KEEP`.
    pub stop_reason: Option<String>,
    pub slot: String,
    pub model: String,
    pub task: Option<String>,
    pub step: Option<i64>,
    pub steps_declared: Option<i64>,
    /// Fix round of the task (issue #16); 0 when no hold reports one.
    pub round: i64,
    /// Node that owns the slot (issue #50); "local" for the coordinator host.
    pub node: String,
    /// Execution device of the slot ("gpu" or "cpu"; issue #48).
    pub device: String,
    /// Effective 4-tier execution mode ("gpu", "hybrid", "cpu", "nvme").
    pub execution_mode: String,
    /// Effective runtime engine when known.
    pub runtime: Option<String>,
    /// Per-request or router default urgency when known.
    pub urgency: Option<String>,
    /// When the tracked request started, as a UTC ISO timestamp.
    pub started_at: String,
    /// Wall-clock start of the tracked request, for elapsed and rate math.
    started: Instant,
    /// Milliseconds since the tracked request started; refreshed on mutation
    /// and right before serialization.
    pub elapsed_ms: u64,
    /// Output tokens reported by the backend so far.
    pub tokens: u64,
    /// tokens / elapsed seconds, rounded to one decimal; 0 before any token.
    pub tok_per_s: f64,
    /// The most recent user or tool message, trimmed when long.
    pub prompt_preview: String,
    /// The prompt itself, bounded to MAX_PROMPT_BYTES (head kept).
    pub prompt_full: String,
    /// The output so far, bounded to MAX_OUTPUT_BYTES (tail kept).
    pub output: String,
    /// False once the request finished; the slot is removed when it goes idle.
    pub active: bool,
    /// True once a non-streamed request finished and its final output was
    /// recorded; the entry stays visible for DONE_KEEP.
    pub done: bool,
    finished: Option<Instant>,
}

impl LiveSlot {
    fn new(slot: &str, request_id: u64, meta: StartMeta<'_>) -> Self {
        let (latest, full) = prompt_parts(meta.prompt);
        let prompt_full = truncate_bounded(&full, HARD_MAX_BYTES, Keep::Tail);
        let prompt_preview = preview_trim(&latest);
        let dev = if meta.device.is_empty() {
            "gpu".to_string()
        } else {
            meta.device.to_ascii_lowercase()
        };
        let exec_mode = if meta.execution_mode.trim().is_empty() {
            dev.clone()
        } else {
            meta.execution_mode.trim().to_ascii_lowercase()
        };
        let runtime = (!meta.runtime.trim().is_empty()).then(|| meta.runtime.trim().to_string());
        let urgency = (!meta.urgency.trim().is_empty()).then(|| meta.urgency.trim().to_string());
        Self {
            request_id,
            gateway_request_id: None,
            stop_reason: None,
            slot: slot.to_string(),
            model: meta.model.to_string(),
            task: meta.task,
            step: meta.step,
            steps_declared: meta.steps_declared,
            round: meta.round,
            node: if meta.node.is_empty() {
                "local".to_string()
            } else {
                meta.node.to_string()
            },
            device: dev,
            execution_mode: exec_mode,
            runtime,
            urgency,
            started_at: clock::utc_now_iso(),
            started: Instant::now(),
            elapsed_ms: 0,
            tokens: 0,
            tok_per_s: 0.0,
            prompt_preview,
            prompt_full,
            output: String::new(),
            active: true,
            done: false,
            finished: None,
        }
    }

    /// Refresh elapsed time and token rate. Called on every mutation and by
    /// snapshot() so the numbers stay current without a background task.
    /// Done entries stay frozen so their final values do not churn the UI.
    fn refresh(&mut self) {
        if !self.active {
            return;
        }
        self.elapsed_ms = self.started.elapsed().as_millis() as u64;
        self.tok_per_s = if self.elapsed_ms > 0 {
            let secs = self.elapsed_ms as f64 / 1000.0;
            ((self.tokens as f64) / secs * 10.0).round() / 10.0
        } else {
            0.0
        };
    }

    /// The JSON shape served by GET /admin/live and the dashboard stream.
    /// Takes &mut self because it refreshes elapsed/rate before serializing.
    pub fn snapshot_json(&mut self) -> Value {
        self.refresh();
        let mut out = json!({
            "slot": self.slot,
            "model": self.model,
            "task": self.task,
            "step": self.step,
            "steps_declared": self.steps_declared,
            "round": self.round,
            "node": self.node,
            "device": self.device,
            "execution_mode": self.execution_mode,
            "started_at": self.started_at,
            "elapsed_ms": self.elapsed_ms,
            "tokens": self.tokens,
            "tok_per_s": self.tok_per_s,
            "prompt_preview": self.prompt_preview,
            "prompt": self.prompt_full,
            "output": self.output,
            "active": self.active,
            "done": self.done,
            "phase": if !self.active {
                "done"
            } else if self.output.is_empty() && self.tokens == 0 {
                "processing"
            } else {
                "generating"
            },
        });
        if let Some(obj) = out.as_object_mut() {
            if let Some(req_id) = &self.gateway_request_id {
                obj.insert("request_id".to_string(), json!(req_id));
            }
            if let Some(reason) = &self.stop_reason {
                obj.insert("stop_reason".to_string(), json!(reason));
            }
            if let Some(rt) = &self.runtime {
                obj.insert("runtime".to_string(), json!(rt));
            }
            if let Some(urg) = &self.urgency {
                obj.insert("urgency".to_string(), json!(urg));
            }
        }
        out
    }
}

/// Which end of an over-long string a bounded buffer keeps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keep {
    /// Keep the first max_bytes (prompts do not change once started).
    #[cfg_attr(not(test), allow(dead_code))]
    Head,
    /// Keep the last max_bytes (output grows; the newest text matters).
    Tail,
}

/// Tracks the live view of every slot, in memory only. Cloning is cheap: the
/// state is behind an Arc<Mutex<..>> plus a broadcast channel for change
/// notifications.
#[derive(Clone)]
pub struct LiveTracker {
    inner: Arc<Mutex<HashMap<String, LiveSlot>>>,
    notify: broadcast::Sender<()>,
    max_lines: Arc<AtomicUsize>,
    next_id: Arc<AtomicU64>,
}

impl LiveTracker {
    pub fn new() -> Self {
        let (notify, _) = broadcast::channel(NOTIFY_CAPACITY);
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            notify,
            max_lines: Arc::new(AtomicUsize::new(DEFAULT_MAX_LINES)),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Set the per-pane line cap (dashboard.live_max_lines).
    pub fn set_max_lines(&self, n: usize) {
        self.max_lines.store(n.clamp(20, 20_000), Ordering::Relaxed);
    }

    pub fn max_lines(&self) -> usize {
        self.max_lines.load(Ordering::Relaxed)
    }

    /// Subscribe to change notifications. The payload is empty; receivers
    /// re-snapshot. Lagging receivers get a RecvError::Lagged and can resume.
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.notify.subscribe()
    }

    fn notify_change(&self) {
        // No receiver is fine: the dashboard polls or reconnects anyway.
        let _ = self.notify.send(());
    }

    /// Begin tracking a request on `slot`. Any previous view of the slot is
    /// replaced: a new request means a new prompt and a fresh output buffer.
    /// Returns the request id used to guard later finish/remove calls.
    pub fn start_request(&self, slot: &str, meta: StartMeta<'_>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut slots = self.lock();
        let mut entry = LiveSlot::new(slot, id, meta);
        let max_lines = self.max_lines.load(Ordering::Relaxed);
        entry.prompt_full = trim_lines_tail(&entry.prompt_full, max_lines);
        slots.insert(slot.to_string(), entry);
        drop(slots);
        self.notify_change();
        id
    }

    /// Append a streamed (or partial) output delta and its token count.
    pub fn append_output(&self, slot: &str, delta_text: &str, token_delta: u64) {
        let mut slots = self.lock();
        let Some(entry) = slots.get_mut(slot) else {
            return;
        };
        entry.output.push_str(delta_text);
        let max_lines = self.max_lines.load(Ordering::Relaxed);
        entry.output = trim_lines_tail(&entry.output, max_lines);
        if entry.output.len() > HARD_MAX_BYTES {
            entry.output = truncate_bounded(&entry.output, HARD_MAX_BYTES, Keep::Tail);
        }
        entry.tokens = entry.tokens.saturating_add(token_delta);
        entry.refresh();
        drop(slots);
        self.notify_change();
    }

    /// Fold one consumed backend chunk (an SSE line or JSONL payload) into the
    /// live view: appends the delta text and any completion-token total that
    /// arrived with it. `completion_tokens` is the running total the usage
    /// scanner has seen so far; `tokens_folded` is the running total already
    /// added to this slot, updated in place so repeated chunks with the same
    /// total add nothing. Nothing is written when the chunk carries neither
    /// text nor new tokens.
    pub fn fold_chunk(
        &self,
        slot: &str,
        chunk: &[u8],
        completion_tokens: Option<i64>,
        tokens_folded: &mut u64,
    ) {
        let delta = extract_delta_text(chunk);
        let pieces = count_delta_pieces(chunk);
        let mut token_delta = 0u64;
        let reported = completion_tokens.filter(|t| *t > 0).map(|t| t as u64);
        if let Some(total) = reported {
            // The reported total replaces the estimate; do not add it on top.
            let _ = total;
            token_delta = 0;
            *tokens_folded = total;
        } else if pieces > 0 {
            // No usage total yet (most backends only report it at the end):
            // count streamed pieces so tok/s moves while tokens arrive.
            token_delta = pieces;
        }
        if !delta.is_empty() || token_delta > 0 {
            self.append_output(slot, &delta, token_delta);
        }
        if let Some(total) = reported {
            // The reported total wins over the piece estimate once final.
            let mut slots = self.lock();
            if let Some(entry) = slots.get_mut(slot) {
                if total != entry.tokens {
                    entry.tokens = total;
                    entry.refresh();
                }
            }
        }
    }

    /// Mark a request finished. `final_output` carries the assistant text of
    /// a non-streamed reply (None for streamed requests, whose output is
    /// already accumulated). Both streamed and non-streamed entries remain
    /// visible (marked done, with frozen elapsed/rate) for DONE_KEEP so
    /// back-to-back turns update the column in place instead of flashing.
    /// When `request_id` is Some, stale calls for a superseded request are ignored.
    /// Stamp the gateway request ID (`req_...`) onto an active live slot entry.
    pub fn attach_gateway_request_id(&self, slot: &str, live_id: u64, gateway_request_id: &str) {
        if gateway_request_id.trim().is_empty() {
            return;
        }
        let mut slots = self.lock();
        if let Some(entry) = slots.get_mut(slot) {
            if entry.request_id == live_id {
                entry.gateway_request_id = Some(gateway_request_id.to_string());
            }
        }
    }

    pub fn finish_request_if(
        &self,
        slot: &str,
        request_id: Option<u64>,
        final_output: Option<String>,
    ) {
        self.finish_request_with_stop_reason(slot, request_id, final_output, None);
    }

    /// Mark a request finished with an optional non-normal terminal `stop_reason`
    /// (`"loop_aborted"` or `"cancelled"`).
    pub fn finish_request_with_stop_reason(
        &self,
        slot: &str,
        request_id: Option<u64>,
        final_output: Option<String>,
        stop_reason: Option<&str>,
    ) {
        let mut slots = self.lock();
        let Some(entry) = slots.get_mut(slot) else {
            return;
        };
        if request_id.is_some_and(|id| entry.request_id != id) {
            return;
        }
        if let Some(text) = final_output {
            if !text.is_empty() {
                entry.output = truncate_bounded(&text, HARD_MAX_BYTES, Keep::Tail);
                let max_lines = self.max_lines.load(Ordering::Relaxed);
                entry.output = trim_lines_tail(&entry.output, max_lines);
            }
        }
        if let Some(reason) = stop_reason.map(str::trim).filter(|s| !s.is_empty()) {
            entry.stop_reason = Some(reason.to_string());
        }
        entry.refresh();
        entry.active = false;
        entry.done = true;
        entry.finished = Some(Instant::now());
        drop(slots);
        self.notify_change();
    }

    pub fn finish_request(&self, slot: &str, final_output: Option<String>) {
        self.finish_request_if(slot, None, final_output);
    }

    /// Drop a slot if `request_id` is None or matches the current entry.
    pub fn remove_slot_if(&self, slot: &str, request_id: Option<u64>) {
        let removed = {
            let mut slots = self.lock();
            if let Some(entry) = slots.get(slot) {
                if request_id.is_some_and(|id| entry.request_id != id) {
                    return;
                }
            }
            slots.remove(slot).is_some()
        };
        if removed {
            self.notify_change();
        }
    }

    /// Drop a slot entirely (unloaded or failed before a reply landed).
    pub fn remove_slot(&self, slot: &str) {
        self.remove_slot_if(slot, None);
    }

    /// Drop all inactive (done) entries while leaving active requests intact.
    pub fn clear_done(&self) {
        let removed = {
            let mut slots = self.lock();
            let before = slots.len();
            slots.retain(|_, entry| entry.active);
            slots.len() != before
        };
        if removed {
            self.notify_change();
        }
    }

    /// Snapshot of the slots that are still serving a request, in slot-name
    /// order for a stable grid layout.
    pub fn snapshot(&self) -> Vec<Value> {
        let mut slots = self.lock();
        // Drop finished non-streamed entries after the grace period.
        slots.retain(|_, e| e.active || !e.finished.is_some_and(|f| f.elapsed() > DONE_KEEP));
        let mut active: Vec<&mut LiveSlot> = slots
            .values_mut()
            .filter(|entry| entry.active || entry.done)
            .collect();
        active.sort_by(|a, b| a.slot.cmp(&b.slot));
        active.into_iter().map(LiveSlot::snapshot_json).collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, LiveSlot>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for LiveTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[path = "live_extract.rs"]
mod extract;

#[cfg(test)]
pub use extract::extract_prompt_text;
use extract::{count_delta_pieces, preview_trim, truncate_bounded};
pub use extract::{
    extract_delta_text, extract_final_text, prompt_parts, summarize_media_output, trim_lines_tail,
};

/// Whether live content may be served to a client: the dashboard.live_content
/// setting must be on, and access then depends on whether an admin token is
/// configured. With a token required, only a client carrying a valid admin
/// token gets content (a loopback peer no longer bypasses the token); with
/// no token configured, loopback peers pass.
pub fn is_live_allowed(
    enabled: bool,
    peer_is_loopback: bool,
    admin_token_required: bool,
    has_valid_admin_token: bool,
) -> bool {
    if !enabled {
        return false;
    }
    if admin_token_required {
        return has_valid_admin_token;
    }
    peer_is_loopback
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
