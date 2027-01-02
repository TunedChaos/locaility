// crates/locaility-server/src/proxy/loop_guard_text.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure text, inline `<think>` tag boundary splitting, and periodic suffix
//! repetition helpers for `crate::loop_guard`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde_json::Value;

/// Extracted text deltas from one OpenAI-compatible SSE JSON payload.
#[derive(Default)]
pub(crate) struct ChunkDeltas {
    pub reasoning: String,
    pub raw_content: String,
    pub tool_args: String,
    pub has_tools: bool,
}

pub(crate) fn extract_deltas(obj: &Value) -> ChunkDeltas {
    let mut out = ChunkDeltas::default();
    if let Some(choices) = obj.get("choices").and_then(Value::as_array) {
        if let Some(choice) = choices.first() {
            if let Some(t) = choice.get("text").and_then(Value::as_str) {
                out.raw_content.push_str(t);
            }
            if let Some(delta) = choice.get("delta") {
                if let Some(r) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                {
                    out.reasoning.push_str(r);
                }
                if let Some(c) = delta
                    .get("content")
                    .or_else(|| delta.get("text"))
                    .and_then(Value::as_str)
                {
                    out.raw_content.push_str(c);
                }
                if let Some(fc_args) = delta
                    .get("function_call")
                    .and_then(|fc| fc.get("arguments"))
                    .and_then(Value::as_str)
                {
                    out.has_tools = true;
                    out.tool_args.push_str(fc_args);
                }
                if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    if !calls.is_empty() {
                        out.has_tools = true;
                        for call in calls {
                            if let Some(args) = call
                                .get("function")
                                .and_then(|f| f.get("arguments"))
                                .and_then(Value::as_str)
                            {
                                out.tool_args.push_str(args);
                            }
                        }
                    }
                }
            }
        }
    } else if let Some(t) = obj.get("text").and_then(Value::as_str) {
        out.raw_content.push_str(t);
    }
    out
}

/// Split streamed `content` chunks containing inline `<think>...</think>` tags,
/// buffering partial tag prefixes across chunk boundaries.
pub(crate) fn split_inline_think(
    chunk: &str,
    in_think: &mut bool,
    pending: &mut String,
) -> (String, String) {
    if chunk.is_empty() {
        return (String::new(), String::new());
    }
    let combined = if pending.is_empty() {
        chunk.to_string()
    } else {
        let mut s = std::mem::take(pending);
        s.push_str(chunk);
        s
    };

    let mut reasoning = String::new();
    let mut content = String::new();
    let mut rest = combined.as_str();

    while !rest.is_empty() {
        let marker = if *in_think { "</think>" } else { "<think>" };
        if let Some(idx) = rest.find(marker) {
            let before = &rest[..idx];
            if *in_think {
                reasoning.push_str(before);
            } else {
                content.push_str(before);
            }
            *in_think = !*in_think;
            rest = &rest[idx + marker.len()..];
            continue;
        }
        let hold = trailing_tag_prefix_len(rest, marker);
        let emit = &rest[..rest.len() - hold];
        if *in_think {
            reasoning.push_str(emit);
        } else {
            content.push_str(emit);
        }
        if hold > 0 {
            pending.push_str(&rest[rest.len() - hold..]);
        }
        break;
    }

    (reasoning, content)
}

fn trailing_tag_prefix_len(s: &str, tag: &str) -> usize {
    let max_k = (tag.len() - 1).min(s.len());
    for k in (1..=max_k).rev() {
        if s.as_bytes().ends_with(&tag.as_bytes()[..k]) {
            return k;
        }
    }
    0
}

/// Detect whether the suffix of `buf` consists of `repeats` consecutive identical
/// copies of a substring of length `L` (`min_len..=max_len`) with sufficient word diversity.
pub(crate) fn find_periodic_tail_repeat(
    buf: &str,
    min_len: usize,
    max_len: usize,
    repeats: usize,
    min_distinct_words: usize,
) -> Option<usize> {
    let repeats = repeats.max(2);
    let bytes = buf.as_bytes();
    let n = bytes.len();
    let max_l = max_len.min(n / repeats);
    if max_l < min_len {
        return None;
    }
    for l in min_len..=max_l {
        if bytes[n - 1] != bytes[n - 1 - l] || bytes[n - l] != bytes[n - 2 * l] {
            continue;
        }
        if !buf.is_char_boundary(n - l) {
            continue;
        }
        let unit = &bytes[n - l..n];
        let all_match = (2..=repeats).all(|k| &bytes[n - k * l..n - (k - 1) * l] == unit);
        if !all_match {
            continue;
        }
        let unit_str = &buf[n - l..n];
        if distinct_alnum_words(unit_str) >= min_distinct_words {
            return Some(l);
        }
    }
    None
}

pub(crate) fn estimate_delta_tokens(s: &str) -> u64 {
    let chars = s.chars().count();
    if chars == 0 {
        0
    } else if chars <= 6 {
        1
    } else {
        (chars.div_ceil(4)) as u64
    }
}

pub(crate) fn trim_utf8_head(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut cut = s.len() - max_bytes;
    while cut < s.len() && !s.is_char_boundary(cut) {
        cut += 1;
    }
    s.drain(..cut);
}

pub(crate) fn normalize_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Count distinct alphanumeric word stems (splitting on whitespace and JSON/code punctuation
/// so compact JSON like `{"path":"foo","path":"foo"}` exposes its distinct identifiers).
pub(crate) fn distinct_alnum_words(s: &str) -> usize {
    let mut seen: Vec<u64> = Vec::new();
    for tok in s.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if !tok.chars().any(char::is_alphanumeric) {
            continue;
        }
        let h = hash_ascii_ci(tok);
        if !seen.contains(&h) {
            seen.push(h);
            if seen.len() >= 8 {
                return seen.len();
            }
        }
    }
    seen.len()
}

pub(crate) fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn hash_ascii_ci(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    for b in s.bytes() {
        b.to_ascii_lowercase().hash(&mut h);
    }
    h.finish()
}
