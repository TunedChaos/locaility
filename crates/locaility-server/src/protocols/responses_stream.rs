// crates/locaility-server/src/protocols/responses_stream.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenAI Responses SSE translator. OpenAI chat-completions chunks are turned
//! into Responses streaming events (`response.created`,
//! `response.output_item.added`, `response.reasoning_summary_text.delta/.done`,
//! `response.output_text.delta/.done`,
//! `response.function_call_arguments.delta/.done`, `response.output_item.done`,
//! and terminal `response.completed` or `response.incomplete`).

use serde_json::{json, Map, Value};

use super::{
    normalize_arguments, reasoning_text, status_from_finish_reason, usage_counts_with_cache,
    usage_from_counts,
};
use crate::protocols::{self, ChunkTranslator};

enum ItemKind {
    Reasoning,
    Message,
    FunctionCall {
        call_index: usize,
        call_id: String,
        name: String,
    },
}

struct StreamItem {
    id: String,
    output_index: usize,
    kind: ItemKind,
    buf: String,
    closed: bool,
}

impl StreamItem {
    fn in_progress_json(&self) -> Value {
        match &self.kind {
            ItemKind::Reasoning => json!({
                "type": "reasoning",
                "id": self.id,
                "status": "in_progress",
                "summary": [],
            }),
            ItemKind::Message => json!({
                "type": "message",
                "id": self.id,
                "status": "in_progress",
                "role": "assistant",
                "content": [],
            }),
            ItemKind::FunctionCall { call_id, name, .. } => json!({
                "type": "function_call",
                "id": self.id,
                "call_id": call_id,
                "name": name,
                "arguments": "",
                "status": "in_progress",
            }),
        }
    }

    fn completed_json(&self) -> Value {
        match &self.kind {
            ItemKind::Reasoning => json!({
                "type": "reasoning",
                "id": self.id,
                "status": "completed",
                "summary": [{"type": "summary_text", "text": self.buf}],
            }),
            ItemKind::Message => json!({
                "type": "message",
                "id": self.id,
                "status": "completed",
                "role": "assistant",
                "content": [{"type": "output_text", "text": self.buf}],
            }),
            ItemKind::FunctionCall { call_id, name, .. } => json!({
                "type": "function_call",
                "id": self.id,
                "call_id": call_id,
                "name": name,
                "arguments": normalize_arguments(&self.buf),
                "status": "completed",
            }),
        }
    }
}

/// Turns OpenAI chat-completions SSE chunks into OpenAI Responses SSE frames.
pub struct ResponsesTranslator {
    model: String,
    response_id: String,
    started: bool,
    done: bool,
    items: Vec<StreamItem>,
    finish_reason: Option<String>,
    input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
}

impl ResponsesTranslator {
    pub(super) fn new(requested_model: &str) -> Self {
        Self {
            model: requested_model.to_string(),
            response_id: protocols::make_id("resp"),
            started: false,
            done: false,
            items: Vec::new(),
            finish_reason: None,
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
        }
    }

    fn push_event(out: &mut Vec<u8>, kind: &str, payload: &Value) {
        out.extend_from_slice(&protocols::sse_event(Some(kind), payload));
    }

    fn ensure_started(&mut self, out: &mut Vec<u8>) {
        if self.started {
            return;
        }
        self.started = true;
        Self::push_event(
            out,
            "response.created",
            &json!({
                "type": "response.created",
                "response": {
                    "id": self.response_id,
                    "object": "response",
                    "status": "in_progress",
                    "model": self.model,
                    "output": [],
                },
            }),
        );
    }

    fn fold_usage(&mut self, chunk: &Value) {
        let (input, output, cached) = usage_counts_with_cache(chunk);
        self.input_tokens = self.input_tokens.max(input);
        self.output_tokens = self.output_tokens.max(output);
        self.cached_tokens = self.cached_tokens.max(cached);
    }

    fn close_item_at(&mut self, idx: usize, out: &mut Vec<u8>) {
        if self.items[idx].closed {
            return;
        }
        self.items[idx].closed = true;
        let item_id = self.items[idx].id.clone();
        let output_index = self.items[idx].output_index;
        match &self.items[idx].kind {
            ItemKind::Reasoning => {
                Self::push_event(
                    out,
                    "response.reasoning_summary_text.done",
                    &json!({
                        "type": "response.reasoning_summary_text.done",
                        "item_id": item_id,
                        "output_index": output_index,
                        "summary_index": 0,
                        "text": self.items[idx].buf,
                    }),
                );
            }
            ItemKind::Message => {
                Self::push_event(
                    out,
                    "response.output_text.done",
                    &json!({
                        "type": "response.output_text.done",
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": 0,
                        "text": self.items[idx].buf,
                    }),
                );
            }
            ItemKind::FunctionCall { .. } => {
                let arguments = normalize_arguments(&self.items[idx].buf);
                Self::push_event(
                    out,
                    "response.function_call_arguments.done",
                    &json!({
                        "type": "response.function_call_arguments.done",
                        "item_id": item_id,
                        "output_index": output_index,
                        "arguments": arguments,
                    }),
                );
            }
        }
        let completed = self.items[idx].completed_json();
        Self::push_event(
            out,
            "response.output_item.done",
            &json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": completed,
            }),
        );
    }

    fn close_open_matching<F: Fn(&ItemKind) -> bool>(&mut self, predicate: F, out: &mut Vec<u8>) {
        for idx in 0..self.items.len() {
            if !self.items[idx].closed && predicate(&self.items[idx].kind) {
                self.close_item_at(idx, out);
            }
        }
    }

    fn emit_reasoning_delta(&mut self, text: &str, out: &mut Vec<u8>) {
        let pos = match self
            .items
            .iter()
            .position(|it| !it.closed && matches!(it.kind, ItemKind::Reasoning))
        {
            Some(pos) => pos,
            None => {
                let output_index = self.items.len();
                let item = StreamItem {
                    id: protocols::make_id("rs"),
                    output_index,
                    kind: ItemKind::Reasoning,
                    buf: String::new(),
                    closed: false,
                };
                let added = item.in_progress_json();
                self.items.push(item);
                Self::push_event(
                    out,
                    "response.output_item.added",
                    &json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": added,
                    }),
                );
                output_index
            }
        };
        self.items[pos].buf.push_str(text);
        Self::push_event(
            out,
            "response.reasoning_summary_text.delta",
            &json!({
                "type": "response.reasoning_summary_text.delta",
                "item_id": self.items[pos].id,
                "output_index": self.items[pos].output_index,
                "summary_index": 0,
                "delta": text,
            }),
        );
    }

    fn emit_text_delta(&mut self, text: &str, out: &mut Vec<u8>) {
        self.close_open_matching(|k| matches!(k, ItemKind::Reasoning), out);
        let pos = match self
            .items
            .iter()
            .position(|it| !it.closed && matches!(it.kind, ItemKind::Message))
        {
            Some(pos) => pos,
            None => {
                let output_index = self.items.len();
                let item = StreamItem {
                    id: protocols::make_id("msg"),
                    output_index,
                    kind: ItemKind::Message,
                    buf: String::new(),
                    closed: false,
                };
                let added = item.in_progress_json();
                self.items.push(item);
                Self::push_event(
                    out,
                    "response.output_item.added",
                    &json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": added,
                    }),
                );
                output_index
            }
        };
        self.items[pos].buf.push_str(text);
        Self::push_event(
            out,
            "response.output_text.delta",
            &json!({
                "type": "response.output_text.delta",
                "item_id": self.items[pos].id,
                "output_index": self.items[pos].output_index,
                "content_index": 0,
                "delta": text,
            }),
        );
    }

    fn emit_tool_delta(&mut self, call: &Value, out: &mut Vec<u8>) {
        let call_index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let incoming_id = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let incoming_name = call
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        let pos = match self.items.iter().position(|it| {
            !it.closed
                && matches!(
                    it.kind,
                    ItemKind::FunctionCall {
                        call_index: idx, ..
                    } if idx == call_index
                )
        }) {
            Some(pos) => {
                if let ItemKind::FunctionCall {
                    ref mut call_id,
                    ref mut name,
                    ..
                } = self.items[pos].kind
                {
                    if call_id.is_empty() {
                        if let Some(id) = incoming_id {
                            *call_id = id.to_string();
                        }
                    }
                    if name.is_empty() {
                        if let Some(n) = incoming_name {
                            *name = n.to_string();
                        }
                    }
                }
                pos
            }
            None => {
                let output_index = self.items.len();
                let item = StreamItem {
                    id: protocols::make_id("fc"),
                    output_index,
                    kind: ItemKind::FunctionCall {
                        call_index,
                        call_id: incoming_id
                            .map(str::to_string)
                            .unwrap_or_else(|| protocols::make_id("call")),
                        name: incoming_name.unwrap_or("").to_string(),
                    },
                    buf: String::new(),
                    closed: false,
                };
                let added = item.in_progress_json();
                self.items.push(item);
                Self::push_event(
                    out,
                    "response.output_item.added",
                    &json!({
                        "type": "response.output_item.added",
                        "output_index": output_index,
                        "item": added,
                    }),
                );
                output_index
            }
        };

        if let Some(arguments) = call
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.items[pos].buf.push_str(arguments);
            Self::push_event(
                out,
                "response.function_call_arguments.delta",
                &json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": self.items[pos].id,
                    "output_index": self.items[pos].output_index,
                    "delta": arguments,
                }),
            );
        }
    }
}

impl ChunkTranslator for ResponsesTranslator {
    fn translate_chunk(&mut self, chunk: &Value, out: &mut Vec<u8>) {
        if self.done {
            return;
        }
        self.fold_usage(chunk);
        self.ensure_started(out);
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return;
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_string());
        }
        let Some(delta) = choice.get("delta").filter(|d| d.is_object()) else {
            return;
        };
        if let Some(text) = reasoning_text(delta) {
            self.emit_reasoning_delta(text, out);
        }
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                self.emit_text_delta(text, out);
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            if !calls.is_empty() {
                self.close_open_matching(
                    |k| matches!(k, ItemKind::Reasoning | ItemKind::Message),
                    out,
                );
                for call in calls {
                    self.emit_tool_delta(call, out);
                }
            }
        }
    }

    fn translate_done(&mut self, out: &mut Vec<u8>) {
        if self.done {
            return;
        }
        self.done = true;
        self.ensure_started(out);
        for idx in 0..self.items.len() {
            self.close_item_at(idx, out);
        }
        let output: Vec<Value> = self.items.iter().map(StreamItem::completed_json).collect();
        let output_text: String = self
            .items
            .iter()
            .filter(|it| matches!(it.kind, ItemKind::Message))
            .map(|it| it.buf.as_str())
            .collect();
        let (status, incomplete_reason) = status_from_finish_reason(self.finish_reason.as_deref());
        let mut resp = Map::new();
        resp.insert("id".to_string(), json!(self.response_id));
        resp.insert("object".to_string(), json!("response"));
        resp.insert("status".to_string(), json!(status));
        resp.insert("model".to_string(), json!(self.model));
        resp.insert("output".to_string(), Value::Array(output));
        resp.insert("output_text".to_string(), json!(output_text));
        resp.insert(
            "usage".to_string(),
            usage_from_counts(self.input_tokens, self.output_tokens, self.cached_tokens),
        );
        if let Some(reason) = incomplete_reason {
            resp.insert("incomplete_details".to_string(), json!({"reason": reason}));
        }
        let event_type = if status == "incomplete" {
            "response.incomplete"
        } else {
            "response.completed"
        };
        Self::push_event(
            out,
            event_type,
            &json!({
                "type": event_type,
                "response": Value::Object(resp),
            }),
        );
    }
}
