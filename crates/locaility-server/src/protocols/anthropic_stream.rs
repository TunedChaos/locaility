// crates/locaility-server/src/protocols/anthropic_stream.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Anthropic Messages SSE translator. OpenAI chat-completions chunks are turned
//! into Anthropic streaming events: `message_start`, `content_block_start`,
//! `content_block_delta`, `content_block_stop`, `message_delta`, and
//! `message_stop`. Thinking, text, and parallel or interleaved tool calls each
//! hold a dedicated content block index, and usage (including cache read tokens)
//! is reported on `message_delta`.

use serde_json::{json, Map, Value};

use super::{map_finish_reason, reasoning_text, usage_counts_with_cache};
use crate::protocols::{self, ChunkTranslator};

/// One in-flight OpenAI `tool_calls` entry mapped to its Anthropic content block.
struct OpenAnthropicTool {
    call_index: usize,
    block_index: usize,
    id: String,
    name: String,
}

/// Turns OpenAI chat-completions SSE chunks into Anthropic Messages SSE frames.
pub struct AnthropicTranslator {
    model: String,
    message_id: String,
    started: bool,
    done: bool,
    next_block_index: usize,
    open_thinking: Option<usize>,
    open_text: Option<usize>,
    open_tools: Vec<OpenAnthropicTool>,
    saw_tool_calls: bool,
    stop_reason: Option<String>,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_input_tokens: i64,
}

impl AnthropicTranslator {
    pub(super) fn new(requested_model: &str) -> Self {
        Self {
            model: requested_model.to_string(),
            message_id: protocols::make_id("msg"),
            started: false,
            done: false,
            next_block_index: 0,
            open_thinking: None,
            open_text: None,
            open_tools: Vec::new(),
            saw_tool_calls: false,
            stop_reason: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
        }
    }

    fn alloc_block(&mut self) -> usize {
        let index = self.next_block_index;
        self.next_block_index += 1;
        index
    }

    fn push_event(out: &mut Vec<u8>, kind: &str, payload: &Value) {
        out.extend_from_slice(&protocols::sse_event(Some(kind), payload));
    }

    fn ensure_started(&mut self, out: &mut Vec<u8>) {
        if self.started {
            return;
        }
        self.started = true;
        let payload = json!({
            "type": "message_start",
            "message": {
                "id": self.message_id,
                "type": "message",
                "role": "assistant",
                "model": self.model,
                "content": [],
                "stop_reason": Value::Null,
                "stop_sequence": Value::Null,
                "usage": self.usage_json(0),
            },
        });
        Self::push_event(out, "message_start", &payload);
    }

    fn usage_json(&self, output_tokens: i64) -> Value {
        let mut usage = Map::new();
        usage.insert("output_tokens".to_string(), json!(output_tokens));
        if self.input_tokens > 0 {
            usage.insert("input_tokens".to_string(), json!(self.input_tokens));
        }
        if self.cache_read_input_tokens > 0 {
            usage.insert(
                "cache_read_input_tokens".to_string(),
                json!(self.cache_read_input_tokens),
            );
        }
        Value::Object(usage)
    }

    fn fold_usage(&mut self, chunk: &Value) {
        let (input, output, cached) = usage_counts_with_cache(chunk);
        self.input_tokens = self.input_tokens.max(input);
        self.output_tokens = self.output_tokens.max(output);
        self.cache_read_input_tokens = self.cache_read_input_tokens.max(cached);
    }

    fn close_block(slot: &mut Option<usize>, out: &mut Vec<u8>) {
        if let Some(index) = slot.take() {
            Self::push_event(
                out,
                "content_block_stop",
                &json!({"type": "content_block_stop", "index": index}),
            );
        }
    }

    fn emit_thinking_delta(&mut self, text: &str, out: &mut Vec<u8>) {
        Self::close_block(&mut self.open_text, out);
        let index = match self.open_thinking {
            Some(index) => index,
            None => {
                let index = self.alloc_block();
                self.open_thinking = Some(index);
                Self::push_event(
                    out,
                    "content_block_start",
                    &json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": {"type": "thinking", "thinking": ""},
                    }),
                );
                index
            }
        };
        Self::push_event(
            out,
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": index,
                "delta": {"type": "thinking_delta", "thinking": text},
            }),
        );
    }

    fn emit_text_delta(&mut self, text: &str, out: &mut Vec<u8>) {
        Self::close_block(&mut self.open_thinking, out);
        let index = match self.open_text {
            Some(index) => index,
            None => {
                let index = self.alloc_block();
                self.open_text = Some(index);
                Self::push_event(
                    out,
                    "content_block_start",
                    &json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": {"type": "text", "text": ""},
                    }),
                );
                index
            }
        };
        Self::push_event(
            out,
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": index,
                "delta": {"type": "text_delta", "text": text},
            }),
        );
    }

    fn emit_tool_delta(&mut self, call: &Value, out: &mut Vec<u8>) {
        let call_index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let block_index = if let Some(pos) = self
            .open_tools
            .iter()
            .position(|tool| tool.call_index == call_index)
        {
            if self.open_tools[pos].name.is_empty() {
                if let Some(name) = call
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.open_tools[pos].name = name.to_string();
                }
            }
            if self.open_tools[pos].id.is_empty() {
                if let Some(id) = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.open_tools[pos].id = id.to_string();
                }
            }
            self.open_tools[pos].block_index
        } else {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| protocols::make_id("toolu"));
            let name = call
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let block_index = self.alloc_block();
            self.open_tools.push(OpenAnthropicTool {
                call_index,
                block_index,
                id: id.clone(),
                name: name.clone(),
            });
            Self::push_event(
                out,
                "content_block_start",
                &json!({
                    "type": "content_block_start",
                    "index": block_index,
                    "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}},
                }),
            );
            block_index
        };
        if let Some(arguments) = call
            .get("function")
            .and_then(|f| f.get("arguments"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Self::push_event(
                out,
                "content_block_delta",
                &json!({
                    "type": "content_block_delta",
                    "index": block_index,
                    "delta": {"type": "input_json_delta", "partial_json": arguments},
                }),
            );
        }
    }
}

impl ChunkTranslator for AnthropicTranslator {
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
            self.stop_reason = Some(map_finish_reason(reason).to_string());
        }
        let Some(delta) = choice.get("delta").filter(|d| d.is_object()) else {
            return;
        };
        if let Some(text) = reasoning_text(delta) {
            self.emit_thinking_delta(text, out);
        }
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                self.emit_text_delta(text, out);
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            if !calls.is_empty() {
                Self::close_block(&mut self.open_thinking, out);
                Self::close_block(&mut self.open_text, out);
                self.saw_tool_calls = true;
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
        let mut open = Vec::new();
        if let Some(index) = self.open_thinking.take() {
            open.push(index);
        }
        if let Some(index) = self.open_text.take() {
            open.push(index);
        }
        for tool in std::mem::take(&mut self.open_tools) {
            open.push(tool.block_index);
        }
        open.sort_unstable();
        for index in open {
            Self::push_event(
                out,
                "content_block_stop",
                &json!({"type": "content_block_stop", "index": index}),
            );
        }
        let mut stop_reason = self
            .stop_reason
            .clone()
            .unwrap_or_else(|| "end_turn".to_string());
        if self.saw_tool_calls && stop_reason == "end_turn" {
            stop_reason = "tool_use".to_string();
        }
        Self::push_event(
            out,
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {"stop_reason": stop_reason, "stop_sequence": Value::Null},
                "usage": self.usage_json(self.output_tokens),
            }),
        );
        Self::push_event(out, "message_stop", &json!({"type": "message_stop"}));
    }
}
