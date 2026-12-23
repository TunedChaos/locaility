// gateway/src/live.rs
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
    pub prompt: &'a str,
}

/// One slot's live view. All content is in memory only and bounded.
#[derive(Debug, Clone)]
pub struct LiveSlot {
    /// Per-request monotonic id so a finishing request never clears a newer one.
    pub request_id: u64,
    pub slot: String,
    pub model: String,
    pub task: Option<String>,
    pub step: Option<i64>,
    pub steps_declared: Option<i64>,
    /// Fix round of the task (issue #16); 0 when no hold reports one.
    pub round: i64,
    /// Node that owns the slot (issue #50); "local" for the coordinator host.
    pub node: String,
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
        Self {
            request_id,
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
        json!({
            "slot": self.slot,
            "model": self.model,
            "task": self.task,
            "step": self.step,
            "steps_declared": self.steps_declared,
            "round": self.round,
            "node": self.node,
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
        })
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
    pub fn finish_request_if(
        &self,
        slot: &str,
        request_id: Option<u64>,
        final_output: Option<String>,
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

/// Keep at most `max_lines` lines, dropping the oldest ones from the top.
pub fn trim_lines_tail(s: &str, max_lines: usize) -> String {
    let count = s.lines().count();
    if count <= max_lines || max_lines == 0 {
        return s.to_string();
    }
    let drop = count - max_lines;
    let mut idx = 0;
    let mut seen = 0;
    for (i, b) in s.bytes().enumerate() {
        if b == b'\n' {
            seen += 1;
            if seen == drop {
                idx = i + 1;
                break;
            }
        }
    }
    s[idx..].to_string()
}

/// Number of streamed pieces in a chunk that carry output (content,
/// reasoning, or tool-call arguments). Used as a token estimate while the
/// backend has not reported completion tokens.
fn count_delta_pieces(chunk: &[u8]) -> u64 {
    let Ok(text) = std::str::from_utf8(chunk) else {
        return 0;
    };
    let mut n = 0u64;
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("data:").map(str::trim).unwrap_or(line);
        if line.is_empty() || line == "[DONE]" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            if delta_text_of(&value).is_some_and(|d| !d.is_empty()) {
                n += 1;
            }
        }
    }
    n
}

/// Split a captured prompt into (most recent user or tool message, full
/// labeled transcript). `captured` is the raw JSON request body; plain text
/// that is not a JSON object is used as-is for both.
pub fn prompt_parts(captured: &str) -> (String, String) {
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(captured) else {
        return (captured.to_string(), captured.to_string());
    };
    let mut parts: Vec<String> = Vec::new();
    let mut latest: Option<String> = None;
    let mut last_any: Option<String> = None;
    if let Some(text) = obj.get("system").and_then(content_text) {
        parts.push(format!("system: {text}"));
    }
    if let Some(messages) = obj.get("messages").and_then(Value::as_array) {
        for message in messages {
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("message");
            let mut text = message
                .get("content")
                .and_then(content_text)
                .unwrap_or_default();
            if text.is_empty() {
                // Assistant tool calls carry no content; show what was called.
                if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                    let names: Vec<String> = calls
                        .iter()
                        .filter_map(|c| c.get("function"))
                        .map(|f| {
                            format!(
                                "{}({})",
                                f.get("name").and_then(Value::as_str).unwrap_or("tool"),
                                f.get("arguments").and_then(Value::as_str).unwrap_or("")
                            )
                        })
                        .collect();
                    text = names.join("\n");
                }
            }
            if text.is_empty() {
                continue;
            }
            if role == "user" || role == "tool" {
                latest = Some(text.clone());
            }
            last_any = Some(text.clone());
            parts.push(format!("{role}: {text}"));
        }
    }
    if parts.is_empty() {
        if let Some(prompt) = obj.get("prompt").and_then(Value::as_str) {
            return (prompt.to_string(), prompt.to_string());
        }
        return (String::new(), String::new());
    }
    let full = parts.join("\n\n");
    let latest = latest.or(last_any).unwrap_or_default();
    (latest, full)
}

/// Trim `s` to at most `max_bytes`, keeping the head or the tail and never
/// splitting a UTF-8 character.
fn truncate_bounded(s: &str, max_bytes: usize, keep: Keep) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    match keep {
        Keep::Head => {
            let mut end = max_bytes;
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            s[..end].to_string()
        }
        Keep::Tail => {
            let mut start = s.len().saturating_sub(max_bytes);
            while start < s.len() && !s.is_char_boundary(start) {
                start += 1;
            }
            s[start..].to_string()
        }
    }
}

/// The start and end of the prompt with the middle trimmed, once the prompt
/// is longer than PREVIEW_MAX_CHARS characters. Short prompts pass through.
fn preview_trim(prompt: &str) -> String {
    if prompt.chars().count() <= PREVIEW_MAX_CHARS {
        return prompt.to_string();
    }
    let head: String = prompt.chars().take(PREVIEW_HEAD_CHARS).collect();
    let tail: String = prompt
        .chars()
        .rev()
        .take(PREVIEW_TAIL_CHARS)
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    let trimmed = prompt.chars().count() - PREVIEW_HEAD_CHARS - PREVIEW_TAIL_CHARS;
    format!("{head}\n... [{trimmed} characters trimmed] ...\n{tail}")
}

/// The prompt text of a request body, for OpenAI chat-completions, Anthropic
/// messages, and Ollama generate/completions. Anything unparseable yields an
/// empty string: the live view is best-effort and never blocks a request.
#[cfg(test)]
pub fn extract_prompt_text(body: &[u8]) -> String {
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    // Anthropic system prompt first, then the messages array (OpenAI chat and
    // Anthropic messages share the same shape: string or text-block content).
    let mut parts: Vec<String> = Vec::new();
    if let Some(system) = obj.get("system") {
        if let Some(text) = content_text(system) {
            parts.push(format!("system: {text}"));
        }
    }
    if let Some(messages) = obj.get("messages").and_then(Value::as_array) {
        for message in messages {
            if let Some(content) = message.get("content").and_then(content_text) {
                parts.push(content);
            }
        }
    }
    if !parts.is_empty() {
        return parts.join("\n\n");
    }
    // Ollama /api/generate and /api/chat (non-message) carry a plain prompt.
    if let Some(prompt) = obj.get("prompt").and_then(Value::as_str) {
        return prompt.to_string();
    }
    String::new()
}

/// The text of a message or system content value: a bare string, or an array
/// of blocks with a "text" field (OpenAI and Anthropic block shapes).
fn content_text(content: &Value) -> Option<String> {
    match content {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Array(blocks) => {
            let texts: Vec<&str> = blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect();
            if texts.is_empty() {
                None
            } else {
                Some(texts.join(""))
            }
        }
        _ => None,
    }
}

/// The output text of one streamed chunk, which may be a single JSON object,
/// several JSONL lines, or SSE "data:" lines. Handles OpenAI chat-completions
/// deltas (content and reasoning_content), Anthropic content_block_delta
/// events, and Ollama response/message.content. Unparseable chunks yield an
/// empty string.
pub fn extract_delta_text(chunk: &[u8]) -> String {
    let Ok(text) = std::str::from_utf8(chunk) else {
        return String::new();
    };
    let mut out = String::new();
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("data:").map(str::trim).unwrap_or(line);
        if line.is_empty() || line == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(delta) = delta_text_of(&value) {
            // Deltas concatenate: each line carries the next piece of the
            // same output, so no separator is inserted.
            out.push_str(&delta);
        }
    }
    out
}

/// The text carried by one parsed stream chunk, across the three wire
/// protocols the gateway speaks.
fn delta_text_of(value: &Value) -> Option<String> {
    // OpenAI chat-completions chunk: choices[].delta.content / reasoning_content.
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        let mut texts: Vec<&str> = Vec::new();
        for choice in choices {
            let Some(delta) = choice.get("delta") else {
                continue;
            };
            texts.extend(
                ["content", "reasoning_content"]
                    .iter()
                    .filter_map(|key| delta.get(*key).and_then(Value::as_str)),
            );
        }
        for choice in choices {
            let Some(calls) = choice
                .get("delta")
                .and_then(|d| d.get("tool_calls"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for call in calls {
                if let Some(f) = call.get("function") {
                    for key in ["name", "arguments"] {
                        if let Some(t) = f.get(key).and_then(Value::as_str) {
                            texts.push(t);
                        }
                    }
                }
            }
        }
        if !texts.is_empty() {
            return Some(texts.concat());
        }
    }
    // Anthropic content_block_delta: delta.text or delta.thinking.
    if value.get("type").and_then(Value::as_str) == Some("content_block_delta") {
        if let Some(delta) = value.get("delta") {
            for key in ["text", "thinking"] {
                if let Some(text) = delta.get(key).and_then(Value::as_str) {
                    return Some(text.to_string());
                }
            }
        }
    }
    // Ollama: {"response": "..."} for generate, {"message": {"content": ...}}.
    if let Some(text) = value.get("response").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    if let Some(text) = value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
    {
        return Some(text.to_string());
    }
    None
}

/// The assistant text of a complete (non-streamed) reply: OpenAI
/// chat-completions `choices[0].message.content`, OpenAI completions
/// `choices[0].text`, or an Anthropic messages `content` block array. Empty
/// when the reply carries no text (errors, embeddings).
pub fn extract_final_text(body: &[u8]) -> String {
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    if let Some(choices) = obj.get("choices").and_then(Value::as_array) {
        if let Some(choice) = choices.first() {
            if let Some(text) = choice
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(content_text)
            {
                return text;
            }
            if let Some(text) = choice.get("text").and_then(Value::as_str) {
                return text.to_string();
            }
        }
    }
    // Anthropic messages: content is an array of text blocks.
    if let Some(content) = obj.get("content") {
        if let Some(text) = content_text(content) {
            return text;
        }
    }
    String::new()
}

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
mod tests {
    use super::*;

    #[test]
    fn bounded_truncation_keeps_tail_and_utf8() {
        // Multibyte characters around the cut must not be split.
        let s = "x".repeat(20 * 1024) + &"é".repeat(1000);
        let kept = truncate_bounded(&s, 1024, Keep::Tail);
        assert!(kept.len() <= 1024);
        assert!(s.ends_with(&kept));
        assert!(kept.chars().all(|c| c == 'x' || c == 'é'));
        let head = truncate_bounded(&s, 1024, Keep::Head);
        assert_eq!(head.len(), 1024);
        assert_eq!(head, &s[..1024]);
        // A cut inside a multibyte char backs off to the boundary.
        let s2 = "é".repeat(600); // 1200 bytes
        let kept2 = truncate_bounded(&s2, 1001, Keep::Tail);
        assert!(kept2.len() <= 1001 && kept2.len().is_multiple_of(2));
        // Short strings pass through unchanged.
        assert_eq!(truncate_bounded("abc", 16, Keep::Head), "abc");
    }

    #[test]
    fn preview_trim_shows_start_and_end() {
        let short = "hello".to_string();
        assert_eq!(preview_trim(&short), short);
        let long: String = (0..500).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let preview = preview_trim(&long);
        assert!(preview.starts_with(&long[..PREVIEW_HEAD_CHARS]));
        assert!(preview.ends_with(&long[500 - PREVIEW_TAIL_CHARS..]));
        assert!(preview.contains("trimmed"));
        assert!(preview.chars().count() < long.chars().count());
    }

    #[test]
    fn extracts_prompts_per_protocol() {
        // OpenAI chat-completions.
        let openai = br#"{"model":"m","messages":[{"role":"user","content":"hi there"},{"role":"user","content":[{"type":"text","text":"second block"}]}]}"#;
        assert_eq!(extract_prompt_text(openai), "hi there\n\nsecond block");
        // Anthropic messages with a system prompt.
        let anthropic = br#"{"model":"m","system":"be nice","messages":[{"role":"user","content":[{"type":"text","text":"question"}]}]}"#;
        let text = extract_prompt_text(anthropic);
        assert!(text.contains("system: be nice"));
        assert!(text.contains("question"));
        // Ollama.
        assert_eq!(
            extract_prompt_text(br#"{"prompt":"count to three"}"#),
            "count to three"
        );
        // Garbage and empty bodies never fail.
        assert_eq!(extract_prompt_text(b"not json"), "");
        assert_eq!(extract_prompt_text(b"[]"), "");
        assert_eq!(extract_prompt_text(br#"{"messages":[]}"#), "");
    }

    #[test]
    fn extracts_deltas_per_protocol() {
        // OpenAI SSE: content plus reasoning_content.
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"ans\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        assert_eq!(extract_delta_text(sse.as_bytes()), "think ans");
        // Anthropic content_block_delta.
        let anth = br#"{"type":"content_block_delta","index":0,"delta":{"text":"hello"}}"#;
        assert_eq!(extract_delta_text(anth), "hello");
        let anth_think = br#"{"type":"content_block_delta","delta":{"thinking":"hmm"}}"#;
        assert_eq!(extract_delta_text(anth_think), "hmm");
        // Ollama generate and chat shapes.
        assert_eq!(extract_delta_text(br#"{"response":"tok"}"#), "tok");
        assert_eq!(
            extract_delta_text(br#"{"message":{"content":"tok"}}"#),
            "tok"
        );
        // JSONL with several lines, and unparseable input.
        let jsonl = "{\"response\":\"a\"}\n{\"response\":\"b\"}\n";
        assert_eq!(extract_delta_text(jsonl.as_bytes()), "ab");
        assert_eq!(extract_delta_text(b"garbage\n\xfe\xff"), "");
        // Chunks without text carry nothing.
        assert_eq!(extract_delta_text(br#"{"choices":[{"delta":{}}]}"#), "");
    }

    #[test]
    fn slot_lifecycle_start_stream_finish_remove() {
        let tracker = LiveTracker::new();
        assert!(tracker.snapshot().is_empty());
        tracker.start_request(
            "qwen4",
            StartMeta {
                model: "qwen4-35b",
                task: Some("task-1".into()),
                step: Some(2),
                steps_declared: Some(5),
                round: 1,
                node: "local",
                prompt: "the prompt",
            },
        );
        let snap = tracker.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0]["slot"], "qwen4");
        assert_eq!(snap[0]["task"], "task-1");
        assert_eq!(snap[0]["step"], 2);
        assert_eq!(snap[0]["steps_declared"], 5);
        assert_eq!(snap[0]["round"], 1);
        assert_eq!(snap[0]["node"], "local");
        assert_eq!(snap[0]["prompt_preview"], "the prompt");
        assert_eq!(snap[0]["prompt"], "the prompt");
        assert_eq!(snap[0]["active"], true);

        tracker.append_output("qwen4", "hello ", 2);
        tracker.append_output("qwen4", "world", 1);
        let snap = tracker.snapshot();
        assert_eq!(snap[0]["output"], "hello world");
        assert_eq!(snap[0]["tokens"], 3);

        // Finish with a final output replaces the streamed text and idles.
        tracker.finish_request("qwen4", Some("final answer".into()));
        let snap = tracker.snapshot();
        // A finished non-streamed request stays visible (marked done) briefly.
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0]["done"], true);
        assert_eq!(snap[0]["output"], "final answer");
        tracker.remove_slot("qwen4");
        assert!(
            tracker.snapshot().is_empty(),
            "removed slots leave the snapshot"
        );

        // A finished streamed request also stays visible (marked done) with
        // frozen elapsed/rate so back-to-back turns do not flash.
        let req1 = tracker.start_request(
            "qwen4",
            StartMeta {
                model: "qwen4-35b",
                task: None,
                step: None,
                steps_declared: None,
                round: 0,
                node: "local",
                prompt: "again",
            },
        );
        tracker.append_output("qwen4", "partial", 2);
        tracker.finish_request_if("qwen4", Some(req1), None);
        let snap = tracker.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0]["done"], true);
        assert_eq!(snap[0]["active"], false);
        assert_eq!(snap[0]["phase"], "done");
        assert_eq!(snap[0]["output"], "partial");
        let frozen_elapsed = snap[0]["elapsed_ms"].as_u64().unwrap();
        let frozen_rate = snap[0]["tok_per_s"].as_f64().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(15));
        let snap2 = tracker.snapshot();
        assert_eq!(snap2[0]["elapsed_ms"].as_u64().unwrap(), frozen_elapsed);
        assert_eq!(snap2[0]["tok_per_s"].as_f64().unwrap(), frozen_rate);
        tracker.remove_slot("qwen4");
        assert!(tracker.snapshot().is_empty());

        // Stale request ids never finish or remove a newer request.
        let old_id = tracker.start_request("qwen4", meta("first"));
        let new_id = tracker.start_request("qwen4", meta("second"));
        assert_ne!(old_id, new_id);
        tracker.finish_request_if("qwen4", Some(old_id), None);
        tracker.remove_slot_if("qwen4", Some(old_id));
        let snap = tracker.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0]["active"], true);
        assert_eq!(snap[0]["prompt"], "second");
        tracker.finish_request_if("qwen4", Some(new_id), None);
        assert_eq!(tracker.snapshot()[0]["done"], true);

        // clear_done removes only inactive entries and leaves active ones.
        tracker.start_request("active-slot", meta("still running"));
        tracker.clear_done();
        let snap = tracker.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0]["slot"], "active-slot");
        assert_eq!(snap[0]["active"], true);
        tracker.remove_slot("active-slot");

        // Unknown slots are ignored by every mutation.
        tracker.append_output("nope", "x", 1);
        tracker.finish_request("nope", None);
        tracker.remove_slot("nope");
    }

    #[test]
    fn node_field_reports_owner_and_defaults_to_local() {
        let tracker = LiveTracker::new();
        // An empty node name falls back to "local".
        tracker.start_request(
            "s1",
            StartMeta {
                node: "",
                ..meta("p")
            },
        );
        tracker.start_request("s2", meta_node("p", "worker-b"));
        tracker.start_request("s3", meta_node("p", "worker-a"));
        let snap = tracker.snapshot();
        assert_eq!(snap[0]["node"], "local");
        assert_eq!(snap[1]["node"], "worker-b");
        assert_eq!(snap[2]["node"], "worker-a");
        // The sort stays slot-name order regardless of node.
        let names: Vec<&str> = snap.iter().map(|v| v["slot"].as_str().unwrap()).collect();
        assert_eq!(names, ["s1", "s2", "s3"]);
    }

    #[test]
    fn output_buffer_stays_bounded() {
        let tracker = LiveTracker::new();
        tracker.start_request(
            "s",
            StartMeta {
                model: "m",
                task: None,
                step: None,
                steps_declared: None,
                round: 0,
                node: "local",
                prompt: "p",
            },
        );
        let chunk = "y".repeat(4096);
        for _ in 0..8 {
            tracker.append_output("s", &chunk, 1000);
        }
        // Backdate the tracked start instead of sleeping: elapsed_ms becomes
        // nonzero and the rate is defined without timing-dependent flakiness.
        if let Some(entry) = tracker.inner.lock().unwrap().get_mut("s") {
            entry.started -= std::time::Duration::from_secs(1);
        }
        let snap = tracker.snapshot();
        let output = snap[0]["output"].as_str().unwrap();
        assert!(output.len() <= HARD_MAX_BYTES);
        assert_eq!(snap[0]["tokens"], 8000);
        assert!(snap[0]["tok_per_s"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn extracts_final_text_per_protocol() {
        // OpenAI chat-completions.
        let chat = br#"{"choices":[{"message":{"role":"assistant","content":"the answer"}}]}"#;
        assert_eq!(extract_final_text(chat), "the answer");
        // OpenAI completions.
        let comp = br#"{"choices":[{"text":"plain text"}]}"#;
        assert_eq!(extract_final_text(comp), "plain text");
        // Anthropic messages.
        let anth =
            br#"{"content":[{"type":"text","text":"hello "},{"type":"text","text":"world"}]}"#;
        assert_eq!(extract_final_text(anth), "hello world");
        // Error and empty bodies carry no text.
        assert_eq!(extract_final_text(br#"{"error":{"message":"x"}}"#), "");
        assert_eq!(extract_final_text(b"garbage"), "");
    }

    #[test]
    fn preview_is_latest_user_or_tool_message() {
        let body = r#"{"messages":[{"role":"system","content":"You are an AI agent running in OpenCode"},{"role":"user","content":"first question"},{"role":"assistant","content":"answer"},{"role":"user","content":"second question"},{"role":"tool","content":"tool result text"}]}"#;
        let (latest, full) = prompt_parts(body);
        assert_eq!(latest, "tool result text");
        assert!(full.starts_with("system: You are an AI agent"));
        assert!(full.contains("user: second question"));
        let tracker = LiveTracker::new();
        tracker.start_request("s", meta(body));
        let snap = tracker.snapshot();
        assert_eq!(snap[0]["prompt_preview"], "tool result text");
        assert_eq!(snap[0]["phase"], "processing");
    }

    fn meta(prompt: &'static str) -> StartMeta<'static> {
        StartMeta {
            model: "m",
            task: None,
            step: None,
            steps_declared: None,
            round: 0,
            node: "local",
            prompt,
        }
    }

    fn meta_node(prompt: &'static str, node: &'static str) -> StartMeta<'static> {
        StartMeta {
            node,
            ..meta(prompt)
        }
    }

    #[test]
    fn line_cap_trims_oldest_lines() {
        let text = (0..10)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(trim_lines_tail(&text, 4), "line 6\nline 7\nline 8\nline 9");
        assert_eq!(trim_lines_tail(&text, 50), text);

        let tracker = LiveTracker::new();
        tracker.set_max_lines(20);
        assert_eq!(tracker.max_lines(), 20);
        tracker.start_request("s", meta("p"));
        for i in 0..60 {
            tracker.append_output("s", &format!("out {i}\n"), 1);
        }
        let snap = tracker.snapshot();
        let out = snap[0]["output"].as_str().unwrap();
        assert_eq!(out.lines().count(), 20);
        assert!(out.starts_with("out 40\n"));
        assert!(out.ends_with("out 59\n"));

        let prompt = (0..100)
            .map(|i| format!("p {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let leaked: &'static str = Box::leak(prompt.into_boxed_str());
        tracker.start_request("t", meta(leaked));
        let snap = tracker.snapshot();
        let t = snap.iter().find(|v| v["slot"] == "t").unwrap();
        let prompt_kept = t["prompt"].as_str().unwrap();
        assert_eq!(prompt_kept.lines().count(), 20);
        assert!(prompt_kept.ends_with("p 99"));
    }

    #[test]
    fn pieces_count_until_usage_total_arrives() {
        let tracker = LiveTracker::new();
        tracker.start_request("s", meta("p"));
        let mut folded = 0u64;
        tracker.fold_chunk(
            "s",
            br#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
            None,
            &mut folded,
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        let snap = tracker.snapshot();
        assert_eq!(snap[0]["tokens"], 1);
        assert_eq!(snap[0]["phase"], "generating");
        assert!(snap[0]["tok_per_s"].as_f64().unwrap() > 0.0);
        tracker.fold_chunk(
            "s",
            br#"data: {"choices":[],"usage":{"completion_tokens":7}}"#,
            Some(7),
            &mut folded,
        );
        assert_eq!(tracker.snapshot()[0]["tokens"], 7);
    }

    #[test]
    fn live_allowed_matrix() {
        assert!(is_live_allowed(true, true, false, false));
        assert!(is_live_allowed(true, true, true, true));
        assert!(is_live_allowed(true, false, true, true));
        // A configured admin token must be presented even from loopback.
        assert!(!is_live_allowed(true, true, true, false));
        // Without a token configured, non-loopback peers never get content.
        assert!(!is_live_allowed(true, false, false, false));
        assert!(!is_live_allowed(true, false, true, false));
        assert!(!is_live_allowed(false, true, true, true));
        assert!(!is_live_allowed(false, false, false, false));
    }
}
