// gateway/src/protocols/anthropic.rs
//! Anthropic Messages adapter: POST /v1/messages. Requests are translated to
//! OpenAI chat-completions and run through the shared pipeline in
//! super::run_translated_chat; replies (JSON and SSE) are translated back to
//! the Anthropic wire format. Errors use the Anthropic error shape.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use serde_json::{json, Value};

use crate::protocols::{self, ChunkTranslator};
use crate::state::AppState;

/// POST /v1/messages handler.
pub async fn handle(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let mut req: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(req) if req.is_object() => req,
        _ => {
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
        },
    )
    .await
}

/// Anthropic-style error JSON: {"type":"error","error":{"type":...,"message":...}}.
fn anthropic_error_response(status: StatusCode, message: &str) -> Response {
    let body = json!({
        "type": "error",
        "error": { "type": "invalid_request_error", "message": message },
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
        obj.insert("tool_choice".to_string(), translate_tool_choice(choice)?);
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

/// User content: text blocks become one user message, tool_result blocks
/// become tool messages (each with its own tool_call_id).
fn translate_user_content(content: &Value) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut text_parts = Vec::new();
    for block in content_blocks(content, "user \"content\"")? {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_result") => {
                let tool_call_id = block
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .ok_or("tool_result block has no \"tool_call_id\"")?;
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
        out.insert(0, json!({"role": "user", "content": text_parts.join("\n")}));
    }
    Ok(out)
}

/// Assistant content: text becomes one assistant message, tool_use blocks
/// become one assistant message carrying the tool_calls array.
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
    if !text_parts.is_empty() {
        out.push(json!({"role": "assistant", "content": text_parts.join("\n")}));
    }
    if !tool_calls.is_empty() {
        out.push(json!({
            "role": "assistant",
            "content": Value::Null,
            "tool_calls": tool_calls,
        }));
    }
    Ok(out)
}

/// The text of a tool_result content: a string or text blocks joined.
fn block_content_text(content: Option<&Value>) -> Result<String, String> {
    match content {
        None | Some(Value::Null) => Ok(String::new()),
        Some(content) => blocks_text(
            &content_blocks(content, "tool_result \"content\"")?,
            "tool_result",
        ),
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
fn map_finish_reason(reason: &str) -> &'static str {
    match reason {
        "stop" => "end_turn",
        "length" => "max_tokens",
        "tool_calls" | "function_call" => "tool_use",
        _ => "end_turn",
    }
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
    if let Some(message) = message {
        if let Some(text) = message.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                blocks.push(json!({"type": "text", "text": text}));
            }
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                blocks.push(tool_use_block(call));
            }
        }
    }
    let stop_reason = choice
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(Value::as_str)
        .map(map_finish_reason)
        .unwrap_or("end_turn");
    let (input_tokens, output_tokens) = usage_counts(openai_json.get("usage"));
    json!({
        "id": protocols::make_id("msg"),
        "type": "message",
        "role": "assistant",
        "model": requested_model,
        "content": blocks,
        "stop_reason": stop_reason,
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
        },
    })
}

/// One OpenAI tool_call -> Anthropic tool_use block with parsed input.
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
        .unwrap_or("{}");
    let input: Value = serde_json::from_str(arguments).unwrap_or_else(|_| json!({}));
    json!({
        "type": "tool_use",
        "id": id,
        "name": name,
        "input": input,
    })
}

/// prompt/completion token counts from an OpenAI usage object (0 when absent).
fn usage_counts(usage: Option<&Value>) -> (i64, i64) {
    let input = usage
        .and_then(|usage| usage.get("prompt_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output = usage
        .and_then(|usage| usage.get("completion_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    (input, output)
}

// -- streaming translation ---------------------------------------------------

/// Translates OpenAI chat-completions SSE chunks into Anthropic Messages
/// events. Emits message_start on the first chunk, content_block_start /
/// content_block_delta for text and tool calls, then content_block_stop,
/// message_delta, and message_stop when the backend says [DONE].
pub(crate) struct AnthropicTranslator {
    msg_id: String,
    model: String,
    started: bool,
    /// Index of the currently open content block, or None when none is open.
    open_index: Option<u32>,
    /// True while the open block is a tool_use block receiving input_json_delta.
    open_tool: bool,
    next_index: u32,
    /// The OpenAI tool_calls index of the open tool block, for delta matching.
    open_call_index: Option<u64>,
    stop_reason: &'static str,
    output_tokens: Option<i64>,
}

impl AnthropicTranslator {
    pub(crate) fn new(model: &str) -> Self {
        Self {
            msg_id: protocols::make_id("msg"),
            model: model.to_string(),
            started: false,
            open_index: None,
            open_tool: false,
            next_index: 0,
            open_call_index: None,
            stop_reason: "end_turn",
            output_tokens: None,
        }
    }

    fn message_start(&mut self, out: &mut Vec<u8>) {
        out.extend_from_slice(&protocols::sse_event(
            Some("message_start"),
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.msg_id,
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "model": self.model,
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": {"input_tokens": 0, "output_tokens": 0},
                },
            }),
        ));
        self.started = true;
    }

    fn open_text_block(&mut self, out: &mut Vec<u8>) {
        if self.open_index.is_some() {
            self.close_block(out);
        }
        let index = self.next_index;
        self.next_index += 1;
        self.open_index = Some(index);
        self.open_tool = false;
        self.open_call_index = None;
        out.extend_from_slice(&protocols::sse_event(
            Some("content_block_start"),
            &json!({
                "type": "content_block_start",
                "index": index,
                "content_block": {"type": "text", "text": ""},
            }),
        ));
    }

    fn open_tool_block(&mut self, out: &mut Vec<u8>, call: &Value, call_index: u64) {
        if self.open_index.is_some() {
            self.close_block(out);
        }
        let index = self.next_index;
        self.next_index += 1;
        self.open_index = Some(index);
        self.open_tool = true;
        self.open_call_index = Some(call_index);
        let id = call.get("id").and_then(Value::as_str).unwrap_or("");
        let name = call
            .get("function")
            .and_then(|function| function.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        out.extend_from_slice(&protocols::sse_event(
            Some("content_block_start"),
            &json!({
                "type": "content_block_start",
                "index": index,
                "content_block": {
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": {},
                },
            }),
        ));
    }

    fn close_block(&mut self, out: &mut Vec<u8>) {
        if let Some(index) = self.open_index.take() {
            out.extend_from_slice(&protocols::sse_event(
                Some("content_block_stop"),
                &json!({"type": "content_block_stop", "index": index}),
            ));
            self.open_tool = false;
            self.open_call_index = None;
        }
    }
}

impl ChunkTranslator for AnthropicTranslator {
    fn translate_chunk(&mut self, chunk: &Value, out: &mut Vec<u8>) {
        if !self.started {
            self.message_start(out);
        }
        if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            if let Some(tokens) = usage.get("completion_tokens").and_then(Value::as_i64) {
                self.output_tokens = Some(tokens);
            }
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return;
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(text) = delta.get("content").and_then(Value::as_str) {
                if !text.is_empty() {
                    if self.open_index.is_none() || self.open_tool {
                        self.open_text_block(out);
                    }
                    let index = self.open_index.unwrap_or(0);
                    out.extend_from_slice(&protocols::sse_event(
                        Some("content_block_delta"),
                        &json!({
                            "type": "content_block_delta",
                            "index": index,
                            "delta": {"type": "text_delta", "text": text},
                        }),
                    ));
                }
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let call_index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                    let same_tool = self.open_tool && self.open_call_index == Some(call_index);
                    if !same_tool {
                        self.open_tool_block(out, call, call_index);
                    }
                    let arguments = call
                        .get("function")
                        .and_then(|function| function.get("arguments"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !arguments.is_empty() {
                        let index = self.open_index.unwrap_or(0);
                        out.extend_from_slice(&protocols::sse_event(
                            Some("content_block_delta"),
                            &json!({
                                "type": "content_block_delta",
                                "index": index,
                                "delta": {
                                    "type": "input_json_delta",
                                    "partial_json": arguments,
                                },
                            }),
                        ));
                    }
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.stop_reason = map_finish_reason(reason);
        }
    }

    fn translate_done(&mut self, out: &mut Vec<u8>) {
        self.close_block(out);
        out.extend_from_slice(&protocols::sse_event(
            Some("message_delta"),
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": self.stop_reason,
                    "stop_sequence": Value::Null,
                },
                "usage": {"output_tokens": self.output_tokens.unwrap_or(0)},
            }),
        ));
        out.extend_from_slice(&protocols::sse_event(
            Some("message_stop"),
            &json!({"type": "message_stop"}),
        ));
    }
}

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
