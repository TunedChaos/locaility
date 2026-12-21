// gateway/src/protocols/responses.rs
//! OpenAI Responses adapter: POST /v1/responses. Requests are translated to
//! OpenAI chat-completions and run through the shared pipeline in
//! super::run_translated_chat; replies (JSON and SSE) are translated back to
//! the Responses wire format. Errors use the gateway's GatewayError shape.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::{json, Value};

use crate::error::GatewayError;
use crate::protocols::{self, ChunkTranslator};
use crate::state::AppState;

/// POST /v1/responses handler.
pub async fn handle(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let mut req: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(req) if req.is_object() => req,
        _ => {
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
        },
    )
    .await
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
    if let Some(user) = protocols::body_user(req) {
        obj.insert("user".to_string(), Value::String(user));
    }
    if crate::proxy::json_truthy(req.get("stream")) {
        obj.insert("stream".to_string(), Value::Bool(true));
    }
    Ok(Value::Object(obj))
}

/// The "input" field: a string prompt or an array of items (message,
/// function_call, function_call_output).
fn translate_input(input: Option<&Value>) -> Result<Vec<Value>, String> {
    let input = input.ok_or("request body has no \"input\"")?;
    if let Value::String(text) = input {
        return Ok(vec![json!({"role": "user", "content": text.clone()})]);
    }
    let items = input
        .as_array()
        .ok_or("\"input\" must be a string or an array")?;
    let mut out = Vec::new();
    for item in items {
        match item.get("type").and_then(Value::as_str) {
            None | Some("message") => out.extend(translate_message_item(item)?),
            Some("function_call") => out.push(translate_function_call(item)?),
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

/// A function_call item -> an assistant message with one tool_call.
fn translate_function_call(item: &Value) -> Result<Value, String> {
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
        "role": "assistant",
        "content": Value::Null,
        "tool_calls": [{
            "id": call_id,
            "type": "function",
            "function": {"name": name, "arguments": arguments},
        }],
    }))
}

/// A function_call_output item -> a tool message.
fn translate_function_call_output(item: &Value) -> Result<Value, String> {
    let call_id = item
        .get("call_id")
        .and_then(Value::as_str)
        .ok_or("function_call_output has no \"call_id\"")?;
    let content = match item.get("output") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    };
    Ok(json!({"role": "tool", "tool_call_id": call_id, "content": content}))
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
                .and_then(Value::as_str)
                .ok_or("tool_choice has no \"name\"")?;
            Ok(json!({"type": "function", "function": {"name": name}}))
        }
        _ => Err("\"tool_choice\" must be an object or a string".to_string()),
    }
}

// -- response translation ----------------------------------------------------

/// Token counts for a Responses usage object (0 when absent).
fn usage_counts(usage: Option<&Value>) -> (i64, i64) {
    let input = usage
        .and_then(|usage| usage.get("input_tokens"))
        .and_then(Value::as_i64)
        .or_else(|| {
            usage
                .and_then(|u| u.get("prompt_tokens"))
                .and_then(Value::as_i64)
        })
        .unwrap_or(0);
    let output = usage
        .and_then(|usage| usage.get("output_tokens"))
        .and_then(Value::as_i64)
        .or_else(|| {
            usage
                .and_then(|u| u.get("completion_tokens"))
                .and_then(Value::as_i64)
        })
        .unwrap_or(0);
    (input, output)
}

/// A Responses usage object from token counts.
fn usage_from_counts(input: i64, output: i64) -> Value {
    json!({"input_tokens": input, "output_tokens": output, "total_tokens": input + output})
}

/// A Responses usage object from an OpenAI usage object.
fn usage_object(usage: Option<&Value>) -> Value {
    let (input, output) = usage_counts(usage);
    usage_from_counts(input, output)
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
        .unwrap_or("{}");
    json!({
        "type": "function_call",
        "id": protocols::make_id("fc"),
        "call_id": id,
        "name": name,
        "arguments": arguments,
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
    json!({
        "id": protocols::make_id("resp"),
        "object": "response",
        "status": "completed",
        "model": requested_model,
        "output": output,
        "output_text": output_text,
        "usage": usage_object(openai_json.get("usage")),
    })
}

// -- streaming translation ---------------------------------------------------

/// One tool_call item being streamed: keyed by the OpenAI tool_calls index.
struct OpenTool {
    call_index: u64,
    output_index: u32,
    item_id: String,
    call_id: String,
    name: String,
    args: String,
}

/// Translates OpenAI chat-completions SSE chunks into Responses API events:
/// response.created on the first chunk, output_item.added / output_text.delta
/// / function_call_arguments.delta while content streams, output_item.done and
/// response.completed when the backend says [DONE].
pub(crate) struct ResponsesTranslator {
    resp_id: String,
    model: String,
    started: bool,
    /// Index assigned to the next output item.
    next_index: u32,
    /// The message item currently open: (output_index, item_id, text so far).
    open_msg: Option<(u32, String, String)>,
    /// Tool items currently open.
    open_tools: Vec<OpenTool>,
    /// Finished items, replayed inside response.completed.
    done_items: Vec<Value>,
    /// All text deltas so far, for output_text in the completed response.
    full_text: String,
    input_tokens: i64,
    output_tokens: i64,
}

impl ResponsesTranslator {
    pub(crate) fn new(model: &str) -> Self {
        Self {
            resp_id: protocols::make_id("resp"),
            model: model.to_string(),
            started: false,
            next_index: 0,
            open_msg: None,
            open_tools: Vec::new(),
            done_items: Vec::new(),
            full_text: String::new(),
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    /// The response object as it stands now, for the created event.
    fn response_skeleton(&self) -> Value {
        json!({
            "id": self.resp_id,
            "object": "response",
            "status": "in_progress",
            "model": self.model,
            "output": [],
            "output_text": Value::Null,
            "usage": usage_from_counts(0, 0),
        })
    }

    /// The completed response object, for the terminal event.
    fn response_final(&self) -> Value {
        json!({
            "id": self.resp_id,
            "object": "response",
            "status": "completed",
            "model": self.model,
            "output": self.done_items.clone(),
            "output_text": self.full_text.clone(),
            "usage": usage_from_counts(self.input_tokens, self.output_tokens),
        })
    }

    fn emit_created(&mut self, out: &mut Vec<u8>) {
        if self.started {
            return;
        }
        self.started = true;
        out.extend_from_slice(&protocols::sse_event(
            Some("response.created"),
            &json!({"type": "response.created", "response": self.response_skeleton()}),
        ));
    }

    fn open_msg_item(&mut self, out: &mut Vec<u8>) {
        let index = self.next_index;
        self.next_index += 1;
        let item_id = protocols::make_id("msg");
        out.extend_from_slice(&protocols::sse_event(
            Some("response.output_item.added"),
            &json!({
                "type": "response.output_item.added",
                "output_index": index,
                "item": {
                    "type": "message",
                    "id": item_id,
                    "role": "assistant",
                    "status": "in_progress",
                    "content": [{"type": "output_text", "text": ""}],
                },
            }),
        ));
        self.open_msg = Some((index, item_id, String::new()));
    }

    fn open_tool_item(&mut self, out: &mut Vec<u8>, call: &Value, call_index: u64) {
        let index = self.next_index;
        self.next_index += 1;
        let item_id = protocols::make_id("fc");
        let call_id = call.get("id").and_then(Value::as_str).unwrap_or("");
        let name = call
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        out.extend_from_slice(&protocols::sse_event(
            Some("response.output_item.added"),
            &json!({
                "type": "response.output_item.added",
                "output_index": index,
                "item": {
                    "type": "function_call",
                    "id": item_id,
                    "call_id": call_id,
                    "name": name,
                    "arguments": "",
                },
            }),
        ));
        self.open_tools.push(OpenTool {
            call_index,
            output_index: index,
            item_id,
            call_id: call_id.to_string(),
            name: name.to_string(),
            args: String::new(),
        });
    }

    /// Close the open message item with its accumulated text.
    fn close_msg(&mut self, out: &mut Vec<u8>) {
        let Some((index, item_id, text)) = self.open_msg.take() else {
            return;
        };
        let item = json!({
            "type": "message",
            "id": item_id,
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": text}],
        });
        out.extend_from_slice(&protocols::sse_event(
            Some("response.output_item.done"),
            &json!({
                "type": "response.output_item.done",
                "output_index": index,
                "item": item.clone(),
            }),
        ));
        self.done_items.push(item);
    }

    /// Close one open tool item with its accumulated arguments.
    fn close_tool(&mut self, out: &mut Vec<u8>, tool: OpenTool) {
        let item = json!({
            "type": "function_call",
            "id": tool.item_id,
            "call_id": tool.call_id,
            "name": tool.name,
            "arguments": tool.args,
        });
        out.extend_from_slice(&protocols::sse_event(
            Some("response.output_item.done"),
            &json!({
                "type": "response.output_item.done",
                "output_index": tool.output_index,
                "item": item.clone(),
            }),
        ));
        self.done_items.push(item);
    }
}

impl ChunkTranslator for ResponsesTranslator {
    fn translate_chunk(&mut self, chunk: &Value, out: &mut Vec<u8>) {
        self.emit_created(out);
        if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            let (input, output) = usage_counts(Some(usage));
            if input > 0 {
                self.input_tokens = input;
            }
            if output > 0 {
                self.output_tokens = output;
            }
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return;
        };
        let Some(delta) = choice.get("delta") else {
            return;
        };
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                if self.open_msg.is_none() {
                    self.open_msg_item(out);
                }
                let (index, item_id) = {
                    let open = self.open_msg.as_mut().unwrap();
                    open.2.push_str(text);
                    (open.0, open.1.clone())
                };
                self.full_text.push_str(text);
                out.extend_from_slice(&protocols::sse_event(
                    Some("response.output_text.delta"),
                    &json!({
                        "type": "response.output_text.delta",
                        "item_id": item_id,
                        "output_index": index,
                        "content_index": 0,
                        "delta": text,
                    }),
                ));
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let call_index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                if !self
                    .open_tools
                    .iter()
                    .any(|tool| tool.call_index == call_index)
                {
                    self.open_tool_item(out, call, call_index);
                }
                let arguments = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if arguments.is_empty() {
                    continue;
                }
                if let Some(tool) = self
                    .open_tools
                    .iter_mut()
                    .find(|tool| tool.call_index == call_index)
                {
                    tool.args.push_str(arguments);
                    let (index, item_id) = (tool.output_index, tool.item_id.clone());
                    out.extend_from_slice(&protocols::sse_event(
                        Some("response.function_call_arguments.delta"),
                        &json!({
                            "type": "response.function_call_arguments.delta",
                            "item_id": item_id,
                            "output_index": index,
                            "delta": arguments,
                        }),
                    ));
                }
            }
        }
    }

    fn translate_done(&mut self, out: &mut Vec<u8>) {
        self.emit_created(out);
        self.close_msg(out);
        let tools = std::mem::take(&mut self.open_tools);
        for tool in tools {
            self.close_tool(out, tool);
        }
        out.extend_from_slice(&protocols::sse_event(
            Some("response.completed"),
            &json!({"type": "response.completed", "response": self.response_final()}),
        ));
    }
}

#[cfg(test)]
#[path = "responses_tests.rs"]
mod tests;
