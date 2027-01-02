// crates/locaility-server/src/admin/live_extract.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Prompt and response text extraction, line trimming, and bounded truncation for `crate::live`.

use serde_json::Value;

use super::{Keep, PREVIEW_HEAD_CHARS, PREVIEW_MAX_CHARS, PREVIEW_TAIL_CHARS};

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
pub(super) fn count_delta_pieces(chunk: &[u8]) -> u64 {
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
        if let Some(input) = obj.get("input") {
            return input_parts(input);
        }
        return (String::new(), String::new());
    }
    let full = parts.join("\n\n");
    let latest = latest.or(last_any).unwrap_or_default();
    (latest, full)
}

fn input_parts(input: &Value) -> (String, String) {
    match input {
        Value::String(s) => (s.clone(), s.clone()),
        Value::Array(items) => {
            let collected: Vec<String> = items
                .iter()
                .filter_map(|item| match item {
                    Value::String(s) if !s.is_empty() => Some(s.clone()),
                    Value::Object(_) => item
                        .get("content")
                        .and_then(content_text)
                        .or_else(|| item.get("text").and_then(Value::as_str).map(str::to_string)),
                    _ => None,
                })
                .filter(|s| !s.is_empty())
                .collect();
            let latest = collected.last().cloned().unwrap_or_default();
            (latest, collected.join("\n\n"))
        }
        _ => (String::new(), String::new()),
    }
}

/// Trim `s` to at most `max_bytes`, keeping the head or the tail and never
/// splitting a UTF-8 character.
pub(super) fn truncate_bounded(s: &str, max_bytes: usize, keep: Keep) -> String {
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
pub(super) fn preview_trim(prompt: &str) -> String {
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
    // OpenAI chat-completions / completions chunk: choices[].delta.{content,reasoning_content,reasoning,text} or choices[].text.
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        let mut texts: Vec<&str> = Vec::new();
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                texts.extend(
                    ["content", "reasoning_content", "reasoning", "text"]
                        .iter()
                        .filter_map(|key| delta.get(*key).and_then(Value::as_str)),
                );
            } else if let Some(text) = choice.get("text").and_then(Value::as_str) {
                texts.push(text);
            }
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
            if let Some(msg) = choice.get("message") {
                if let Some(text) = msg.get("content").and_then(content_text) {
                    return text;
                }
                for key in ["reasoning_content", "reasoning"] {
                    if let Some(r) = msg
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        return r.to_string();
                    }
                }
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
    // Whisper /v1/audio/transcriptions & /v1/audio/translations JSON replies.
    if let Some(text) = obj.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    String::new()
}

/// Format a compact, human-readable output preview for generative media & audio routes
/// so `/dashboard/live` shows transcripts or summaries instead of raw WAV/base64 bytes.
pub fn summarize_media_output(endpoint: &str, content_type: Option<&str>, body: &[u8]) -> String {
    let extracted = extract_final_text(body);
    if !extracted.is_empty() {
        return extracted;
    }
    if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body) {
        if endpoint == "/v1/images/generations" {
            if let Some(arr) = obj.get("data").and_then(Value::as_array) {
                let n = arr.len();
                return format!("[generated {n} image{}]", if n == 1 { "" } else { "s" });
            }
        }
        if endpoint == "/v1/3d/generations" {
            if let Some(arr) = obj.get("data").and_then(Value::as_array) {
                let n = arr.len();
                return format!("[generated {n} 3D mesh{}]", if n == 1 { "" } else { "es" });
            }
        }
        if endpoint == "/v1/videos/generations" {
            if let Some(arr) = obj.get("data").and_then(Value::as_array) {
                let n = arr.len();
                return format!("[generated {n} video{}]", if n == 1 { "" } else { "s" });
            }
        }
    }
    let ct_low = content_type
        .map(|ct| ct.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if (endpoint == "/v1/3d/generations" || ct_low.starts_with("model/")) && !body.is_empty() {
        return format!("[generated 3D mesh ({} bytes)]", body.len());
    }
    if (endpoint == "/v1/videos/generations" || ct_low.starts_with("video/")) && !body.is_empty() {
        return format!("[generated video ({} bytes)]", body.len());
    }
    let is_audio = endpoint == "/v1/audio/speech" || ct_low.starts_with("audio/");
    if is_audio && !body.is_empty() {
        return format!("[generated audio ({} bytes)]", body.len());
    }
    String::new()
}
