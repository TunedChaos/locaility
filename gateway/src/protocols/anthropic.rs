// gateway/src/protocols/anthropic.rs
//! Anthropic Messages adapter: POST /v1/messages. Requests are translated to
//! OpenAI chat-completions and run through the shared pipeline in
//! super::run_translated_chat; replies (JSON and SSE) are translated back to
//! the Anthropic wire format. Errors use the Anthropic error shape.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use serde_json::{json, Map, Value};

use crate::protocols;
use crate::state::AppState;

#[path = "anthropic_stream.rs"]
mod stream;
pub(crate) use stream::AnthropicTranslator;

/// POST /v1/messages handler.
pub async fn handle(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let mut req: Value = match crate::safe_json::parse_bounded_json_object_with_limits(
        &body,
        128 * 1024 * 1024,
        64,
        65_536,
    ) {
        Ok(req) => req,
        Err(_) => {
            return anthropic_error_response(
                StatusCode::BAD_REQUEST,
                "request body is not a JSON object",
            )
        }
    };
    let Some(requested_model) = protocols::requested_model(&req).map(str::to_string) else {
        return anthropic_error_response(StatusCode::BAD_REQUEST, "request body has no \"model\"");
    };
    protocols::sanitize_request_if_enabled(&state, &mut req);
    let stream = crate::proxy::json_truthy(req.get("stream"));
    let chat_body = match translate_request(&req) {
        Ok(chat_body) => chat_body,
        Err(message) => {
            return anthropic_error_response(StatusCode::BAD_REQUEST, &message);
        }
    };
    protocols::run_translated_chat(
        &state,
        &headers,
        chat_body,
        &requested_model,
        "/v1/messages",
        stream,
        protocols::ReplyTranslator {
            buffered: translate_response,
            streaming: Box::new(AnthropicTranslator::new(&requested_model)),
            error_response: anthropic_error_response,
            cancel_response: Some(anthropic_cancelled_response),
        },
    )
    .await
}

/// Anthropic-style non-retryable 410 Gone response when a queued prompt is
/// cancelled by the user (issue #46).
pub(crate) fn anthropic_cancelled_response(err: &crate::error::GatewayError) -> Response {
    let reason = err.cancel_reason.as_deref().unwrap_or("user_cancelled");
    let body = json!({
        "type": "error",
        "error": {
            "type": "cancelled_error",
            "code": err.code,
            "retryable": false,
            "do_not_resubmit": true,
            "cancel_reason": reason,
            "message": err.message,
        }
    });
    let mut resp = crate::error::json_response(StatusCode::GONE, &body);
    let headers = resp.headers_mut();
    let _ = headers.insert(
        "X-LOCAILITY-Cancelled",
        axum::http::HeaderValue::from_static("true"),
    );
    let _ = headers.insert(
        "X-LOCAILITY-Do-Not-Retry",
        axum::http::HeaderValue::from_static("true"),
    );
    if let Ok(val) = axum::http::HeaderValue::from_str(reason) {
        let _ = headers.insert("X-LOCAILITY-Cancel-Reason", val);
    }
    resp
}

/// Anthropic-style error JSON: {"type":"error","error":{"type":...,"message":...}}.
pub(crate) fn anthropic_error_response(status: StatusCode, message: &str) -> Response {
    let err_type = match status.as_u16() {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        _ => "api_error",
    };
    let body = json!({
        "type": "error",
        "error": { "type": err_type, "message": message },
    });
    crate::error::json_response(status, &body)
}

// -- request translation -----------------------------------------------------

/// Translate an Anthropic Messages request into an OpenAI chat-completions
/// request. Returns Err(message) for anything the backend cannot serve.
pub(crate) fn translate_request(req: &Value) -> Result<Value, String> {
    let model = protocols::requested_model(req).ok_or("request body has no \"model\"")?;
    let mut messages = translate_messages(req.get("messages"))?;

    // system: a string or an array of text blocks, prepended as a system message.
    if let Some(system) = req.get("system") {
        let text = system_text(system)?;
        if !text.is_empty() {
            messages.insert(0, json!({"role": "system", "content": text}));
        }
    }

    let mut obj = serde_json::Map::new();
    obj.insert("model".to_string(), Value::String(model.to_string()));
    obj.insert("messages".to_string(), Value::Array(messages));
    for (from, to) in [
        ("max_tokens", "max_tokens"),
        ("temperature", "temperature"),
        ("top_p", "top_p"),
        ("stop_sequences", "stop"),
    ] {
        if let Some(value) = req.get(from) {
            obj.insert(to.to_string(), value.clone());
        }
    }
    if let Some(tools) = req.get("tools") {
        obj.insert("tools".to_string(), translate_tools(tools)?);
    }
    if let Some(choice) = req.get("tool_choice") {
        if choice
            .get("disable_parallel_tool_use")
            .and_then(Value::as_bool)
            == Some(true)
        {
            obj.insert("parallel_tool_calls".to_string(), Value::Bool(false));
        }
        obj.insert("tool_choice".to_string(), translate_tool_choice(choice)?);
    }
    if let Some(rf) = req.get("response_format") {
        obj.insert("response_format".to_string(), rf.clone());
    } else if let Some(fmt) = req
        .get("output_config")
        .and_then(|c| c.get("format"))
        .or_else(|| req.get("output_format"))
    {
        if let Some(rf) = translate_output_format(fmt)? {
            obj.insert("response_format".to_string(), rf);
        }
    }
    if let Some(user) = protocols::body_user(req) {
        obj.insert("user".to_string(), Value::String(user));
    }
    if crate::proxy::json_truthy(req.get("stream")) {
        // Plain "stream": true is enough; simple backends may reject
        // stream_options, and usage is absorbed from whatever chunks arrive.
        obj.insert("stream".to_string(), Value::Bool(true));
    }
    Ok(Value::Object(obj))
}

/// Content as blocks: a plain string becomes one text block, an array passes
/// through. `what` names the field for error messages.
fn content_blocks(content: &Value, what: &str) -> Result<Vec<Value>, String> {
    match content {
        Value::Array(blocks) => Ok(blocks.clone()),
        Value::String(_) => Ok(vec![content.clone()]),
        _ => Err(format!("{what} must be a string or an array of blocks")),
    }
}

/// One block's text: a plain string block, or a block's "text" field.
fn block_text(block: &Value, what: &str) -> Result<String, String> {
    match block {
        Value::String(text) => Ok(text.clone()),
        _ => block
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("{what} block has no \"text\"")),
    }
}

/// All of `blocks`' texts joined with newlines.
fn blocks_text(blocks: &[Value], what: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for block in blocks {
        parts.push(block_text(block, what)?);
    }
    Ok(parts.join("\n"))
}

/// The system prompt as one string: a string itself, or text blocks joined
/// with newlines.
fn system_text(system: &Value) -> Result<String, String> {
    blocks_text(&content_blocks(system, "\"system\"")?, "system")
}

/// The messages array: user and assistant roles, string or block content.
fn translate_messages(messages: Option<&Value>) -> Result<Vec<Value>, String> {
    let messages = messages
        .and_then(Value::as_array)
        .ok_or("request body has no \"messages\"")?;
    let mut out = Vec::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .ok_or("message has no \"role\"")?;
        let content = message.get("content").ok_or("message has no \"content\"")?;
        match role {
            "user" => out.extend(translate_user_content(content)?),
            "assistant" => out.extend(translate_assistant_content(content)?),
            other => {
                return Err(format!("unsupported message role \"{other}\""));
            }
        }
    }
    Ok(out)
}

/// User content: tool_result blocks become tool messages first (immediately
/// following the assistant tool_calls turn, per OpenAI chat-completions rules),
/// followed by one user message for any text blocks.
fn translate_user_content(content: &Value) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut text_parts = Vec::new();
    for block in content_blocks(content, "user \"content\"")? {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_result") => {
                let tool_call_id = block
                    .get("tool_use_id")
                    .or_else(|| block.get("tool_call_id"))
                    .and_then(Value::as_str)
                    .ok_or("tool_result block has no \"tool_use_id\"")?;
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": block_content_text(block.get("content"))?,
                }));
            }
            _ => text_parts.push(block_text(&block, "user")?),
        }
    }
    if !text_parts.is_empty() {
        out.push(json!({"role": "user", "content": text_parts.join("\n")}));
    }
    Ok(out)
}

/// Assistant content: text and tool_use blocks combine into one assistant
/// message (as OpenAI chat-completions backends expect). Thinking and
/// redacted_thinking blocks are skipped cleanly.
fn translate_assistant_content(content: &Value) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    for block in content_blocks(content, "assistant \"content\"")? {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_use") => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or("tool_use block has no \"id\"")?;
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or("tool_use block has no \"name\"")?;
                let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                let arguments =
                    serde_json::to_string(&input).map_err(|_| "tool_use input is not JSON")?;
                tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": arguments },
                }));
            }
            // Thinking and redacted_thinking blocks carry reasoning material
            // the backend cannot serve; skip them instead of failing (issue #40).
            Some("thinking") | Some("redacted_thinking") => {}
            _ => text_parts.push(block_text(&block, "assistant")?),
        }
    }
    if !tool_calls.is_empty() {
        let content_val = if text_parts.is_empty() {
            Value::Null
        } else {
            Value::String(text_parts.join("\n"))
        };
        out.push(json!({
            "role": "assistant",
            "content": content_val,
            "tool_calls": tool_calls,
        }));
    } else if !text_parts.is_empty() {
        out.push(json!({"role": "assistant", "content": text_parts.join("\n")}));
    }
    Ok(out)
}

/// The text of a tool_result content: a string, text/mixed blocks joined, or
/// a JSON fallback so non-text tool results never crash multi-turn replay.
fn block_content_text(content: Option<&Value>) -> Result<String, String> {
    match content {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::new();
            for block in blocks {
                if let Value::String(text) = block {
                    parts.push(text.clone());
                } else if let Some(text) = block.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                } else {
                    parts.push(serde_json::to_string(block).unwrap_or_default());
                }
            }
            Ok(parts.join("\n"))
        }
        Some(other) => Ok(serde_json::to_string(other).unwrap_or_default()),
    }
}

/// Translate Anthropic structured-output config (`output_config.format` or
/// `output_format`) into OpenAI `response_format`.
fn translate_output_format(fmt: &Value) -> Result<Option<Value>, String> {
    let Some(map) = fmt.as_object() else {
        return Err("output format must be a JSON object".to_string());
    };
    match map.get("type").and_then(Value::as_str) {
        Some("text") => Ok(None),
        Some("json_object") => Ok(Some(json!({"type": "json_object"}))),
        Some("json_schema") => {
            let schema = map
                .get("schema")
                .or_else(|| map.get("json_schema").and_then(|j| j.get("schema")))
                .cloned()
                .ok_or("json_schema output format has no \"schema\"")?;
            let name = map
                .get("name")
                .or_else(|| map.get("json_schema").and_then(|j| j.get("name")))
                .and_then(Value::as_str)
                .unwrap_or("response");
            let strict = map
                .get("strict")
                .or_else(|| map.get("json_schema").and_then(|j| j.get("strict")))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            Ok(Some(json!({
                "type": "json_schema",
                "json_schema": {
                    "name": name,
                    "strict": strict,
                    "schema": schema,
                }
            })))
        }
        Some(other) => Err(format!("unsupported output format type \"{other}\"")),
        None => Err("output format has no \"type\"".to_string()),
    }
}

/// Anthropic tools -> OpenAI function tools.
fn translate_tools(tools: &Value) -> Result<Value, String> {
    let tools = tools.as_array().ok_or("\"tools\" must be an array")?;
    let mut out = Vec::new();
    for tool in tools {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .ok_or("tool has no \"name\"")?;
        let description = tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let schema = tool
            .get("input_schema")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object"}));
        out.push(json!({
            "type": "function",
            "function": {"name": name, "description": description, "parameters": schema},
        }));
    }
    Ok(Value::Array(out))
}

/// Anthropic tool_choice -> OpenAI tool_choice.
fn translate_tool_choice(choice: &Value) -> Result<Value, String> {
    match choice {
        Value::String(text) => Ok(Value::String(text.clone())),
        Value::Object(map) => match map.get("type").and_then(Value::as_str) {
            Some("auto") => Ok(json!("auto")),
            Some("any") => Ok(json!("required")),
            Some("none") => Ok(json!("none")),
            Some("tool") => {
                let name = map
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or("tool_choice \"tool\" has no \"name\"")?;
                Ok(json!({"type": "function", "function": {"name": name}}))
            }
            Some(other) => Err(format!("unsupported tool_choice type \"{other}\"")),
            None => Err("tool_choice object has no \"type\"".to_string()),
        },
        _ => Err("\"tool_choice\" must be an object or a string".to_string()),
    }
}

// -- response translation ----------------------------------------------------

/// OpenAI finish_reason -> Anthropic stop_reason.
pub(super) fn map_finish_reason(reason: &str) -> &'static str {
    match reason {
        "stop" => "end_turn",
        "length" => "max_tokens",
        "tool_calls" | "function_call" => "tool_use",
        "content_filter" => "refusal",
        "stop_sequence" => "stop_sequence",
        _ => "end_turn",
    }
}

/// Extract reasoning text from an OpenAI-compatible message or delta object.
pub(super) fn reasoning_text(obj: &Value) -> Option<&str> {
    obj.get("reasoning_content")
        .or_else(|| obj.get("reasoning"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Translate a buffered OpenAI chat-completions reply into Anthropic Messages
/// JSON. `requested_model` is the model the client asked for.
pub(crate) fn translate_response(openai_json: &Value, requested_model: &str) -> Value {
    let choice = openai_json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first());
    let message = choice.and_then(|choice| choice.get("message"));
    let mut blocks = Vec::new();
    let mut saw_tool_use = false;
    if let Some(message) = message {
        if let Some(thinking) = reasoning_text(message) {
            blocks.push(json!({"type": "thinking", "thinking": thinking}));
        }
        if let Some(text) = message.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                blocks.push(json!({"type": "text", "text": text}));
            }
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                blocks.push(tool_use_block(call));
                saw_tool_use = true;
            }
        }
    }
    let mut stop_reason = choice
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(Value::as_str)
        .map(map_finish_reason)
        .unwrap_or("end_turn");
    if saw_tool_use && stop_reason == "end_turn" {
        stop_reason = "tool_use";
    }
    let (input_tokens, output_tokens, cached_tokens) = usage_counts_with_cache(openai_json);
    let mut usage = Map::new();
    usage.insert("input_tokens".to_string(), json!(input_tokens));
    usage.insert("output_tokens".to_string(), json!(output_tokens));
    if cached_tokens > 0 {
        usage.insert("cache_read_input_tokens".to_string(), json!(cached_tokens));
    }
    json!({
        "id": protocols::make_id("msg"),
        "type": "message",
        "role": "assistant",
        "model": requested_model,
        "content": blocks,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": Value::Object(usage),
    })
}

/// One OpenAI tool_call -> Anthropic tool_use block with parsed object input.
/// Empty arguments become `{}`; valid non-object JSON is wrapped under `_value`;
/// malformed JSON is preserved under `_raw` with `_parse_error: true` rather
/// than silently discarding truncated arguments.
fn tool_use_block(call: &Value) -> Value {
    let id = call.get("id").and_then(Value::as_str).unwrap_or("");
    let function = call.get("function");
    let name = function
        .and_then(|function| function.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let arguments = function
        .and_then(|function| function.get("arguments"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let trimmed = arguments.trim();
    let input: Value = if trimmed.is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Object(map)) => Value::Object(map),
            Ok(other) => json!({"_value": other}),
            Err(_) => json!({"_raw": arguments, "_parse_error": true}),
        }
    };
    json!({
        "type": "tool_use",
        "id": id,
        "name": name,
        "input": input,
    })
}

/// Prompt, completion, and cached prompt token counts from an OpenAI reply or
/// SSE chunk (supporting OpenAI `prompt_tokens_details.cached_tokens`,
/// `cached_tokens`, `cache_read_input_tokens`, and llama.cpp `timings.cache_n`).
pub(super) fn usage_counts_with_cache(obj: &Value) -> (i64, i64, i64) {
    let usage = obj.get("usage");
    let input = usage
        .and_then(|u| u.get("prompt_tokens").or_else(|| u.get("input_tokens")))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output = usage
        .and_then(|u| {
            u.get("completion_tokens")
                .or_else(|| u.get("output_tokens"))
        })
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cached_raw = usage
        .and_then(|u| {
            u.get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .or_else(|| u.get("cached_tokens"))
                .or_else(|| u.get("cache_read_input_tokens"))
                .and_then(Value::as_i64)
        })
        .or_else(|| {
            obj.get("timings")
                .and_then(|t| t.get("cache_n"))
                .and_then(Value::as_i64)
        })
        .unwrap_or(0)
        .max(0);
    let cached = if input > 0 {
        cached_raw.min(input)
    } else {
        cached_raw
    };
    (input, output, cached)
}

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
