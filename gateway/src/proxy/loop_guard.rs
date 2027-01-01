// gateway/src/proxy/loop_guard.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded-memory mid-stream repetition, tool-call argument loop, reasoning-starvation,
//! and post-TTFT inter-token stall watchdog (`gateway.loop_guard`).

#[path = "loop_guard_text.rs"]
mod text;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use text::{
    distinct_alnum_words, estimate_delta_tokens, extract_deltas, hash_str, normalize_whitespace,
    trim_utf8_head,
};
#[cfg(test)]
pub(crate) use text::{find_periodic_tail_repeat, split_inline_think};

/// Request header allowing callers to opt out of automatic loop abortion per request.
pub const LOOP_GUARD_HEADER: &str = "X-LOCAILITY-Loop-Guard";

const MAX_TAIL_BYTES: usize = 4096;
const MAX_LINE_BUF_BYTES: usize = 1024;
const LINE_WINDOW_CAP: usize = 32;
const PERIODIC_CHECK_STRIDE_TOKENS: u64 = 8;

/// Gateway configuration block (`gateway.loop_guard` in `config.json`).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct LoopGuardConfig {
    /// Enable automatic mid-stream loop, reasoning-starvation, and stall detection.
    pub enabled: bool,
    /// Minimum generated tokens before repetition checks activate.
    pub min_tokens_before_check: u64,
    /// Consecutive periodic block repeats inside reasoning text that trigger abort.
    pub reasoning_repeat_threshold: usize,
    /// Consecutive periodic block repeats inside answer content or tool calls that trigger abort.
    pub content_repeat_threshold: usize,
    /// Minimum normalized character length of a repeating phrase/block.
    pub min_pattern_chars: usize,
    /// Maximum normalized character length inspected for periodic suffix loops.
    pub max_pattern_chars: usize,
    /// Fraction of `max_tokens` (`0.5..=0.99`) that reasoning may consume with zero answer tokens.
    pub reasoning_starvation_ratio: f64,
    /// Minimum `max_tokens` budget required before reasoning-starvation checks apply.
    pub reasoning_starvation_min_budget: u32,
    /// Maximum seconds between tokens once the first token has arrived (`<= 0` disables).
    pub post_ttft_stall_timeout_s: f64,
}

impl Default for LoopGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_tokens_before_check: 128,
            reasoning_repeat_threshold: 4,
            content_repeat_threshold: 6,
            min_pattern_chars: 24,
            max_pattern_chars: 512,
            reasoning_starvation_ratio: 0.85,
            reasoning_starvation_min_budget: 1024,
            post_ttft_stall_timeout_s: 120.0,
        }
    }
}

/// True when the caller explicitly passed `X-LOCAILITY-Loop-Guard: off|false|0|none`.
pub fn loop_guard_bypassed(headers: &HeaderMap) -> bool {
    headers
        .get(LOOP_GUARD_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| {
            v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("none")
                || v == "0"
        })
}

/// Classification of why the stream watchdog tripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopTripKind {
    RepetitionLoop,
    ReasoningStarvation,
    PostTtftStall,
}

impl LoopTripKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RepetitionLoop => "repetition_loop",
            Self::ReasoningStarvation => "reasoning_starvation",
            Self::PostTtftStall => "post_ttft_stall",
        }
    }
}

/// Diagnostic details emitted when `StreamLoopWatchdog` aborts a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopTrip {
    pub kind: LoopTripKind,
    pub summary: String,
    pub reasoning_tokens: u64,
    pub content_tokens: u64,
}

impl LoopTrip {
    pub fn total_tokens(&self) -> u64 {
        self.reasoning_tokens.saturating_add(self.content_tokens)
    }

    pub fn message(&self) -> String {
        format!(
            "generation aborted by loop_guard ({}): {}",
            self.kind.as_str(),
            self.summary
        )
    }
}

/// Format an OpenAI-compatible SSE error chunk for a watchdog abort.
pub fn openai_loop_error_sse(trip: &LoopTrip) -> Bytes {
    let payload = json!({
        "error": {
            "message": trip.message(),
            "type": "server_error",
            "code": "loop_aborted",
            "reason": trip.kind.as_str(),
        }
    });
    Bytes::from(format!(
        "data: {}\n\n",
        serde_json::to_string(&payload).unwrap_or_default()
    ))
}

/// Format an OpenAI-compatible SSE error chunk for an operator in-flight cancel.
pub fn openai_user_cancel_sse(reason: &str) -> Bytes {
    let clean = if reason.trim().is_empty() {
        "user_cancelled"
    } else {
        reason.trim()
    };
    let payload = json!({
        "error": {
            "message": crate::error::CANCELLED_PROMPT_MESSAGE,
            "type": "gateway",
            "code": "prompt_cancelled_by_user",
            "cancel_reason": clean,
            "do_not_resubmit": true,
        }
    });
    Bytes::from(format!(
        "data: {}\n\n",
        serde_json::to_string(&payload).unwrap_or_default()
    ))
}

struct ChannelCheckParams<'a> {
    min_pat: usize,
    max_pat: usize,
    repeat_thresh: usize,
    min_distinct_words: usize,
    can_check: bool,
    label: &'a str,
}

#[derive(Default)]
struct ChannelWindow {
    norm_tail: String,
    last_was_space: bool,
    cur_line: String,
    recent_line_hashes: VecDeque<u64>,
    tokens_since_periodic: u64,
}

impl ChannelWindow {
    fn push_text(
        &mut self,
        text: &str,
        token_delta: u64,
        params: ChannelCheckParams<'_>,
    ) -> Option<String> {
        if text.is_empty() {
            return None;
        }
        let mut saw_newline = false;
        for ch in text.chars() {
            if ch == '\n' {
                saw_newline = true;
                if let Some(hit) = self.finish_line(
                    params.min_pat,
                    params.repeat_thresh,
                    params.min_distinct_words,
                ) {
                    if params.can_check {
                        return Some(format!(
                            "repeated {} line {hit}x in last {LINE_WINDOW_CAP} lines",
                            params.label
                        ));
                    }
                }
            } else if self.cur_line.len() < MAX_LINE_BUF_BYTES {
                self.cur_line.push(ch);
            }

            if ch.is_ascii_whitespace() {
                if !self.last_was_space && !self.norm_tail.is_empty() {
                    self.norm_tail.push(' ');
                    self.last_was_space = true;
                }
            } else {
                self.norm_tail.push(ch);
                self.last_was_space = false;
            }
        }
        trim_utf8_head(&mut self.norm_tail, MAX_TAIL_BYTES);

        self.tokens_since_periodic = self.tokens_since_periodic.saturating_add(token_delta);
        if params.can_check
            && (saw_newline || self.tokens_since_periodic >= PERIODIC_CHECK_STRIDE_TOKENS)
        {
            self.tokens_since_periodic = 0;
            if let Some(period) = text::find_periodic_tail_repeat(
                &self.norm_tail,
                params.min_pat,
                params.max_pat,
                params.repeat_thresh,
                params.min_distinct_words,
            ) {
                return Some(format!(
                    "repeated {period}-char {} block {}x consecutively",
                    params.label, params.repeat_thresh
                ));
            }
        }
        None
    }

    fn finish_line(
        &mut self,
        min_pat: usize,
        repeat_thresh: usize,
        min_distinct_words: usize,
    ) -> Option<usize> {
        let raw = std::mem::take(&mut self.cur_line);
        let norm = normalize_whitespace(&raw);
        if norm.len() < min_pat || distinct_alnum_words(&norm) < min_distinct_words {
            return None;
        }
        let h = hash_str(&norm);
        if self.recent_line_hashes.len() >= LINE_WINDOW_CAP {
            self.recent_line_hashes.pop_front();
        }
        self.recent_line_hashes.push_back(h);
        let count = self.recent_line_hashes.iter().filter(|&&x| x == h).count();
        let line_thresh = repeat_thresh.saturating_add(2).max(4);
        (count >= line_thresh).then_some(count)
    }
}

/// Per-stream state tracking reasoning, answer, and tool-argument tokens plus post-TTFT stalls.
pub struct StreamLoopWatchdog {
    cfg: LoopGuardConfig,
    active: bool,
    thinking_model: bool,
    effective_max_tokens: Option<u32>,
    in_inline_think: bool,
    pending_tag: String,
    reasoning_tokens: u64,
    content_tokens: u64,
    saw_tool_call: bool,
    last_token_at: Option<Instant>,
    reasoning_win: ChannelWindow,
    content_win: ChannelWindow,
    tool_win: ChannelWindow,
    tripped: bool,
}

impl StreamLoopWatchdog {
    pub fn new(
        cfg: LoopGuardConfig,
        headers: &HeaderMap,
        effective_max_tokens: Option<u32>,
        thinking_model: bool,
    ) -> Self {
        let active = cfg.enabled && !loop_guard_bypassed(headers);
        Self {
            cfg,
            active,
            thinking_model,
            effective_max_tokens,
            in_inline_think: false,
            pending_tag: String::new(),
            reasoning_tokens: 0,
            content_tokens: 0,
            saw_tool_call: false,
            last_token_at: None,
            reasoning_win: ChannelWindow::default(),
            content_win: ChannelWindow::default(),
            tool_win: ChannelWindow::default(),
            tripped: false,
        }
    }

    pub fn total_estimated_tokens(&self) -> u64 {
        self.reasoning_tokens.saturating_add(self.content_tokens)
    }

    /// Next post-TTFT stall deadline, if the first token has arrived and stall timeout is > 0.
    pub fn next_stall_deadline(&self) -> Option<tokio::time::Instant> {
        if !self.active || self.tripped {
            return None;
        }
        let secs = self.cfg.post_ttft_stall_timeout_s;
        if !secs.is_finite() || secs <= 0.0 {
            return None;
        }
        let last = self.last_token_at?;
        Some(tokio::time::Instant::from_std(last) + Duration::from_secs_f64(secs))
    }

    /// Check whether post-TTFT inter-token silence has exceeded `post_ttft_stall_timeout_s`.
    pub fn check_stall(&mut self, now: Instant) -> Option<LoopTrip> {
        if !self.active || self.tripped {
            return None;
        }
        let secs = self.cfg.post_ttft_stall_timeout_s;
        if !secs.is_finite() || secs <= 0.0 {
            return None;
        }
        let last = self.last_token_at?;
        let elapsed = now.saturating_duration_since(last);
        if elapsed >= Duration::from_secs_f64(secs) {
            return self.trip(
                LoopTripKind::PostTtftStall,
                format!(
                    "stream stalled for {:.1}s without tokens after TTFT ({} tokens generated)",
                    elapsed.as_secs_f64(),
                    self.total_estimated_tokens()
                ),
            );
        }
        None
    }

    /// Inspect one raw SSE line (`data: {...}`) and return `Some(LoopTrip)` if degenerate.
    pub fn inspect_sse_line(
        &mut self,
        line: &[u8],
        reported_completion_tokens: Option<i64>,
    ) -> Option<LoopTrip> {
        if !self.active || self.tripped {
            return None;
        }
        let trimmed = line.trim_ascii();
        let payload = trimmed.strip_prefix(b"data:")?.trim_ascii();
        if payload.is_empty() || payload == b"[DONE]" {
            return None;
        }
        let obj = serde_json::from_slice::<Value>(payload).ok()?;
        self.inspect_chunk_value(&obj, reported_completion_tokens)
    }

    /// Inspect an already-parsed OpenAI SSE JSON payload (`protocols/stream_adapter.rs`).
    pub fn inspect_chunk_value(
        &mut self,
        obj: &Value,
        reported_completion_tokens: Option<i64>,
    ) -> Option<LoopTrip> {
        if !self.active || self.tripped {
            return None;
        }
        let deltas = extract_deltas(obj);
        if deltas.has_tools {
            self.saw_tool_call = true;
        }

        let (inline_reasoning, answer_delta) = text::split_inline_think(
            &deltas.raw_content,
            &mut self.in_inline_think,
            &mut self.pending_tag,
        );

        let mut r_tok_delta = 0u64;
        if !deltas.reasoning.is_empty() {
            r_tok_delta += estimate_delta_tokens(&deltas.reasoning);
        }
        if !inline_reasoning.is_empty() {
            r_tok_delta += estimate_delta_tokens(&inline_reasoning);
        }
        let ans_tok_delta = estimate_delta_tokens(&answer_delta);
        let tool_tok_delta = estimate_delta_tokens(&deltas.tool_args);
        let c_tok_delta = ans_tok_delta.saturating_add(tool_tok_delta);

        if r_tok_delta > 0 || c_tok_delta > 0 || deltas.has_tools {
            self.last_token_at = Some(Instant::now());
        }

        self.reasoning_tokens = self.reasoning_tokens.saturating_add(r_tok_delta);
        self.content_tokens = self.content_tokens.saturating_add(c_tok_delta);

        if let Some(rep) = reported_completion_tokens
            .filter(|&t| t > 0)
            .map(|t| t as u64)
        {
            let cur_total = self.total_estimated_tokens();
            if rep > cur_total {
                let diff = rep - cur_total;
                if self.content_tokens == 0 && (self.thinking_model || self.reasoning_tokens > 0) {
                    self.reasoning_tokens += diff;
                } else {
                    self.content_tokens += diff;
                }
            }
        }

        let total = self.total_estimated_tokens();
        let can_check = total >= self.cfg.min_tokens_before_check;
        let min_pat = self.cfg.min_pattern_chars.max(12);
        let max_pat = self.cfg.max_pattern_chars.max(min_pat);

        for r_part in [&deltas.reasoning, &inline_reasoning] {
            if !r_part.is_empty() {
                if let Some(detail) = self.reasoning_win.push_text(
                    r_part,
                    r_tok_delta.max(1),
                    ChannelCheckParams {
                        min_pat,
                        max_pat,
                        repeat_thresh: self.cfg.reasoning_repeat_threshold.max(2),
                        min_distinct_words: 3,
                        can_check,
                        label: "reasoning",
                    },
                ) {
                    return self.trip(
                        LoopTripKind::RepetitionLoop,
                        format!("{detail} after {total} tokens"),
                    );
                }
            }
        }

        if !answer_delta.is_empty() {
            if let Some(detail) = self.content_win.push_text(
                &answer_delta,
                ans_tok_delta.max(1),
                ChannelCheckParams {
                    min_pat: min_pat.max(28),
                    max_pat,
                    repeat_thresh: self.cfg.content_repeat_threshold.max(3),
                    min_distinct_words: 4,
                    can_check,
                    label: "content",
                },
            ) {
                return self.trip(
                    LoopTripKind::RepetitionLoop,
                    format!("{detail} after {total} tokens"),
                );
            }
        }

        if !deltas.tool_args.is_empty() {
            if let Some(detail) = self.tool_win.push_text(
                &deltas.tool_args,
                tool_tok_delta.max(1),
                ChannelCheckParams {
                    min_pat: min_pat.clamp(12, 20),
                    max_pat,
                    repeat_thresh: self.cfg.content_repeat_threshold.max(3),
                    min_distinct_words: 2,
                    can_check,
                    label: "tool_arguments",
                },
            ) {
                return self.trip(
                    LoopTripKind::RepetitionLoop,
                    format!("{detail} after {total} tokens"),
                );
            }
        }

        if let Some(max_tok) = self
            .effective_max_tokens
            .filter(|&m| m >= self.cfg.reasoning_starvation_min_budget)
        {
            if (self.thinking_model || self.reasoning_tokens > 0)
                && self.content_tokens == 0
                && !self.saw_tool_call
            {
                let ratio = self.cfg.reasoning_starvation_ratio.clamp(0.5, 0.99);
                let cap = ((max_tok as f64) * ratio).ceil() as u64;
                if self.reasoning_tokens >= cap {
                    return self.trip(
                        LoopTripKind::ReasoningStarvation,
                        format!(
                            "reasoning consumed {} of {} max_tokens ({:.0}% cap) with 0 answer tokens",
                            self.reasoning_tokens,
                            max_tok,
                            ratio * 100.0
                        ),
                    );
                }
            }
        }

        None
    }

    fn trip(&mut self, kind: LoopTripKind, summary: String) -> Option<LoopTrip> {
        self.tripped = true;
        Some(LoopTrip {
            kind,
            summary,
            reasoning_tokens: self.reasoning_tokens,
            content_tokens: self.content_tokens,
        })
    }
}

#[cfg(test)]
#[path = "loop_guard_tests.rs"]
mod tests;
