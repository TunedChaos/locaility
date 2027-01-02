// gateway/src/protocols/responses.rs
//! OpenAI Responses adapter: POST /v1/responses. Requests are translated to
//! OpenAI chat-completions and run through the shared pipeline in
//! super::run_translated_chat; replies (JSON and SSE) are translated back to
//! the Responses wire format. Errors use the gateway's GatewayError shape.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::{json, Map, Value};

use crate::error::GatewayError;
use crate::protocols;
use crate::state::AppState;

#[path = "responses_stream.rs"]
mod stream;
pub(crate) use stream::ResponsesTranslator;

/// POST /v1/responses handler.
pub async fn handle(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let mut req: Value = match crate::safe_json::parse_bounded_json_object_with_limits(
        &body,
        128 * 1024 * 1024,
        64,
        65_536,
    ) {
        Ok(req) => req,
        Err(_) => {
            return GatewayError::invalid_request("request body is not a JSON object")
                .into_response()
        }
    };
    let Some(requested_model) = protocols::requested_model(&req).map(str::to_string) else {
        return GatewayError::invalid_request("request body has no \"model\"").into_response();
    };
    protocols::sanitize_request_if_enabled(&state, &mut req);
    let stream = crate::proxy::json_truthy(req.get("stream"));
    let chat_body = match translate_request(&req) {
        Ok(chat_body) => chat_body,
        Err(message) => return GatewayError::invalid_request(message).into_response(),
    };
    protocols::run_translated_chat(
        &state,
        &headers,
        chat_body,
        &requested_model,
        "/v1/responses",
        stream,
        protocols::ReplyTranslator {
            buffered: translate_response,
            streaming: Box::new(ResponsesTranslator::new(&requested_model)),
            error_response: responses_error_response,
            cancel_response: None,
        },
    )
    .await
}

/// OpenAI-style error JSON for upstream non-2xx replies on /v1/responses.
pub(crate) fn responses_error_response(status: StatusCode, message: &str) -> Response {
    let (err_type, code) = match status.as_u16() {
        400 => ("invalid_request_error", "invalid_request"),
        401 => ("authentication_error", "unauthorized"),
        403 => ("permission_error", "forbidden"),
        404 => ("not_found_error", "not_found"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        _ => ("server_error", "backend_error"),
    };
    let body = json!({
        "error": {
            "message": message,
            "type": err_type,
            "code": code,
        }
    });
    crate::error::json_response(status, &body)
}

// -- request translation -----------------------------------------------------

/// Translate a Responses request into an OpenAI chat-completions request.
/// Returns Err(message) for anything the backend cannot serve.
pub(crate) fn translate_request(req: &Value) -> Result<Value, String> {
    let model = protocols::requested_model(req).ok_or("request body has no \"model\"")?;
    let mut messages = translate_input(req.get("input"))?;
    if let Some(instructions) = req.get("instructions").and_then(Value::as_str) {
        if !instructions.is_empty() {
            messages.insert(0, json!({"role": "system", "content": instructions}));
        }
    }
    let mut obj = serde_json::Map::new();
    obj.insert("model".to_string(), Value::String(model.to_string()));
    obj.insert("messages".to_string(), Value::Array(messages));
    for (from, to) in [
        ("max_output_tokens", "max_tokens"),
        ("temperature", "temperature"),
        ("top_p", "top_p"),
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
    if let Some(parallel) = req.get("parallel_tool_calls").and_then(Value::as_bool) {
        obj.insert("parallel_tool_calls".to_string(), Value::Bool(parallel));
    }
    if let Some(fmt) = req.get("text").and_then(|t| t.get("format")) {
        if let Some(rf) = translate_text_format(fmt)? {
            obj.insert("response_format".to_string(), rf);
        }
    } else if let Some(rf) = req.get("response_format") {
        obj.insert("response_format".to_string(), rf.clone());
    }
    if let Some(effort) = req
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(Value::as_str)
    {
        if matches!(effort, "minimal" | "low" | "medium" | "high") {
            obj.insert(
                "reasoning_effort".to_string(),
                Value::String(effort.to_string()),
            );
        }
    }
    if let Some(user) = protocols::body_user(req) {
        obj.insert("user".to_string(), Value::String(user));
    }
    if crate::proxy::json_truthy(req.get("stream")) {
        obj.insert("stream".to_string(), Value::Bool(true));
    }
    Ok(Value::Object(obj))
}

/// The "input" field: a string prompt or an array of items (message,
/// function_call, function_call_output). Consecutive function_call items
/// (and any immediately preceding assistant text message) are merged into a
/// single OpenAI assistant message carrying `tool_calls`, matching OpenAI and
/// llama.cpp chat-template expectations for parallel tool call replay.
fn translate_input(input: Option<&Value>) -> Result<Vec<Value>, String> {
    let input = input.ok_or("request body has no \"input\"")?;
    if let Value::String(text) = input {
        return Ok(vec![json!({"role": "user", "content": text.clone()})]);
    }
    let items = input
        .as_array()
        .ok_or("\"input\" must be a string or an array")?;
    let mut out: Vec<Value> = Vec::new();
    for item in items {
        match item.get("type").and_then(Value::as_str) {
            None | Some("message") => out.extend(translate_message_item(item)?),
            Some("function_call") => {
                let call = translate_function_call_entry(item)?;
                let merge_into_last = out.last().is_some_and(|prev| {
                    prev.get("role").and_then(Value::as_str) == Some("assistant")
                });
                if merge_into_last {
                    let prev = out.last_mut().unwrap();
                    if let Some(arr) = prev.get_mut("tool_calls").and_then(Value::as_array_mut) {
                        arr.push(call);
                    } else if let Some(map) = prev.as_object_mut() {
                        map.insert("tool_calls".to_string(), Value::Array(vec![call]));
                    }
                } else {
                    out.push(json!({
                        "role": "assistant",
                        "content": Value::Null,
                        "tool_calls": [call],
                    }));
                }
            }
            Some("function_call_output") => out.push(translate_function_call_output(item)?),
            // Reasoning items carry encrypted content the backend cannot
            // verify; skip them rather than failing (issue #40).
            Some("reasoning") => {}
            Some(other) => return Err(format!("unsupported input item type \"{other}\"")),
        }
    }
    Ok(out)
}

/// A message item: role plus string or part-array content. "developer" is
/// served as "system" by the backend.
fn translate_message_item(item: &Value) -> Result<Vec<Value>, String> {
    let role = item
        .get("role")
        .and_then(Value::as_str)
        .ok_or("message item has no \"role\"")?;
    let role = if role == "developer" { "system" } else { role };
    let content = item
        .get("content")
        .ok_or("message item has no \"content\"")?;
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let mut texts = Vec::new();
            for part in parts {
                let text = part
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or("content part has no \"text\"")?;
                texts.push(text);
            }
            texts.join("\n")
        }
        _ => return Err("message \"content\" must be a string or an array of parts".to_string()),
    };
    Ok(vec![json!({"role": role, "content": text})])
}

/// A function_call item -> one OpenAI tool_calls entry.
fn translate_function_call_entry(item: &Value) -> Result<Value, String> {
    let call_id = item
        .get("call_id")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .ok_or("function_call has no \"call_id\"")?;
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .ok_or("function_call has no \"name\"")?;
    let arguments = item
        .get("arguments")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    Ok(json!({
        "id": call_id,
        "type": "function",
        "function": {"name": name, "arguments": arguments},
    }))
}

/// A function_call_output item -> a tool message. Accepts string, part array,
/// `{text: ...}`, or any JSON value without dropping data.
fn translate_function_call_output(item: &Value) -> Result<Value, String> {
    let call_id = item
        .get("call_id")
        .and_then(Value::as_str)
        .ok_or("function_call_output has no \"call_id\"")?;
    let content = match item.get("output") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            let mut texts = Vec::new();
            for part in parts {
                if let Value::String(s) = part {
                    texts.push(s.clone());
                } else if let Some(s) = part.get("text").and_then(Value::as_str) {
                    texts.push(s.to_string());
                } else {
                    texts.push(serde_json::to_string(part).unwrap_or_default());
                }
            }
            texts.join("\n")
        }
        Some(other) => other
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| serde_json::to_string(other).unwrap_or_default()),
    };
    Ok(json!({"role": "tool", "tool_call_id": call_id, "content": content}))
}

/// Translate Responses `text.format` into OpenAI chat-completions `response_format`.
fn translate_text_format(fmt: &Value) -> Result<Option<Value>, String> {
    let Some(map) = fmt.as_object() else {
        return Err("\"text.format\" must be an object".to_string());
    };
    match map.get("type").and_then(Value::as_str) {
        Some("text") => Ok(None),
        Some("json_object") => Ok(Some(json!({"type": "json_object"}))),
        Some("json_schema") => {
            let schema = map
                .get("schema")
                .cloned()
                .ok_or("text.format \"json_schema\" has no \"schema\"")?;
            let name = map
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("response");
            let mut spec = Map::new();
            spec.insert("name".to_string(), Value::String(name.to_string()));
            spec.insert("schema".to_string(), schema);
            if let Some(strict) = map.get("strict").and_then(Value::as_bool) {
                spec.insert("strict".to_string(), Value::Bool(strict));
            }
            if let Some(desc) = map.get("description").and_then(Value::as_str) {
                spec.insert("description".to_string(), Value::String(desc.to_string()));
            }
            Ok(Some(json!({
                "type": "json_schema",
                "json_schema": Value::Object(spec),
            })))
        }
        Some(other) => Err(format!("unsupported text.format type \"{other}\"")),
        None => Err("\"text.format\" has no \"type\"".to_string()),
    }
}

/// Responses tools (flat or nested function form) -> OpenAI function tools.
fn translate_tools(tools: &Value) -> Result<Value, String> {
    let tools = tools.as_array().ok_or("\"tools\" must be an array")?;
    let mut out = Vec::new();
    for tool in tools {
        if tool
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "function")
        {
            return Err("only \"function\" tools are supported".to_string());
        }
        let function = tool.get("function").filter(|f| !f.is_null());
        let pick = |key: &str| function.and_then(|f| f.get(key)).or_else(|| tool.get(key));
        let name = pick("name")
            .and_then(Value::as_str)
            .ok_or("tool has no \"name\"")?;
        let description = pick("description").and_then(Value::as_str).unwrap_or("");
        let parameters = pick("parameters")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object"}));
        out.push(json!({
            "type": "function",
            "function": {"name": name, "description": description, "parameters": parameters},
        }));
    }
    Ok(Value::Array(out))
}

/// Responses tool_choice -> OpenAI tool_choice.
fn translate_tool_choice(choice: &Value) -> Result<Value, String> {
    match choice {
        Value::String(text) => match text.as_str() {
            "auto" | "required" | "none" => Ok(json!(text)),
            other => Err(format!("unsupported tool_choice \"{other}\"")),
        },
        Value::Object(map) => {
            let name = map
                .get("name")
                .or_else(|| map.get("function").and_then(|f| f.get("name")))
                .and_then(Value::as_str)
                .ok_or("tool_choice has no \"name\"")?;
            Ok(json!({"type": "function", "function": {"name": name}}))
        }
        _ => Err("\"tool_choice\" must be an object or a string".to_string()),
    }
}

// -- response translation ----------------------------------------------------

/// Token counts (input, output, cached) from an OpenAI reply or SSE chunk.
pub(super) fn usage_counts_with_cache(obj: &Value) -> (i64, i64, i64) {
    let usage = obj.get("usage");
    let input = usage
        .and_then(|u| u.get("input_tokens").or_else(|| u.get("prompt_tokens")))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output = usage
        .and_then(|u| {
            u.get("output_tokens")
                .or_else(|| u.get("completion_tokens"))
        })
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cached_raw = usage
        .and_then(|u| {
            u.get("input_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .or_else(|| {
                    u.get("prompt_tokens_details")
                        .and_then(|d| d.get("cached_tokens"))
                })
                .or_else(|| u.get("cached_tokens"))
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

/// A Responses usage object from token counts (including input_tokens_details
/// only when cached > 0).
pub(super) fn usage_from_counts(input: i64, output: i64, cached: i64) -> Value {
    let mut obj = Map::new();
    obj.insert("input_tokens".to_string(), json!(input));
    obj.insert("output_tokens".to_string(), json!(output));
    obj.insert("total_tokens".to_string(), json!(input + output));
    if cached > 0 {
        obj.insert(
            "input_tokens_details".to_string(),
            json!({"cached_tokens": cached}),
        );
    }
    Value::Object(obj)
}

/// Extract reasoning text from an OpenAI-compatible message or delta object.
pub(super) fn reasoning_text(obj: &Value) -> Option<&str> {
    obj.get("reasoning_content")
        .or_else(|| obj.get("reasoning"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Map an OpenAI finish_reason to a Responses `(status, incomplete_reason)`.
pub(super) fn status_from_finish_reason(
    reason: Option<&str>,
) -> (&'static str, Option<&'static str>) {
    match reason {
        Some("length") => ("incomplete", Some("max_output_tokens")),
        Some("content_filter") => ("incomplete", Some("content_filter")),
        _ => ("completed", None),
    }
}

/// Normalize a tool_call arguments string: empty/whitespace becomes `"{}"`,
/// while non-empty strings (including malformed JSON) are preserved verbatim.
pub(super) fn normalize_arguments(raw: &str) -> String {
    if raw.trim().is_empty() {
        "{}".to_string()
    } else {
        raw.to_string()
    }
}

/// One OpenAI tool_call -> a Responses function_call output item.
fn function_call_item(call: &Value) -> Value {
    let id = call.get("id").and_then(Value::as_str).unwrap_or("");
    let function = call.get("function");
    let name = function
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let arguments = function
        .and_then(|f| f.get("arguments"))
        .and_then(Value::as_str)
        .map(normalize_arguments)
        .unwrap_or_else(|| "{}".to_string());
    json!({
        "type": "function_call",
        "id": protocols::make_id("fc"),
        "call_id": id,
        "name": name,
        "arguments": arguments,
        "status": "completed",
    })
}

/// Translate a buffered OpenAI chat-completions reply into a Responses object.
/// `requested_model` is the model the client asked for.
pub(crate) fn translate_response(openai_json: &Value, requested_model: &str) -> Value {
    let choice = openai_json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first());
    let message = choice.and_then(|choice| choice.get("message"));
    let mut output = Vec::new();
    let mut output_text = String::new();
    if let Some(message) = message {
        if let Some(reasoning) = reasoning_text(message) {
            output.push(json!({
                "type": "reasoning",
                "id": protocols::make_id("rs"),
                "status": "completed",
                "summary": [{"type": "summary_text", "text": reasoning}],
            }));
        }
        if let Some(text) = message.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                output_text = text.to_string();
                output.push(json!({
                    "type": "message",
                    "id": protocols::make_id("msg"),
                    "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": text}],
                }));
            }
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                output.push(function_call_item(call));
            }
        }
    }
    let finish_reason = choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(Value::as_str);
    let (status, incomplete_reason) = status_from_finish_reason(finish_reason);
    let (input, out_tok, cached) = usage_counts_with_cache(openai_json);
    let mut resp = Map::new();
    resp.insert("id".to_string(), json!(protocols::make_id("resp")));
    resp.insert("object".to_string(), json!("response"));
    resp.insert("status".to_string(), json!(status));
    if let Some(reason) = incomplete_reason {
        resp.insert("incomplete_details".to_string(), json!({"reason": reason}));
    }
    resp.insert("model".to_string(), json!(requested_model));
    resp.insert("output".to_string(), Value::Array(output));
    resp.insert("output_text".to_string(), json!(output_text));
    resp.insert(
        "usage".to_string(),
        usage_from_counts(input, out_tok, cached),
    );
    Value::Object(resp)
}

#[cfg(test)]
#[path = "responses_tests.rs"]
mod tests;
