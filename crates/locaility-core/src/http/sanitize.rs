// crates/locaility-core/src/http/sanitize.rs
//! Request sanitizer (issue #40): strips foreign provider reasoning and
//! thought signature material from proxied request bodies before they reach
//! a backend. Providers such as Gemini, Anthropic, and OpenAI Responses
//! attach opaque signature blobs ("thought_signature", "encrypted_content")
//! that local backends cannot verify and often reject on replay. Plain text,
//! thinking/summary text, and tool call structures are preserved; only the
//! opaque signature material is removed. Zero new crates: a recursive walk
//! over serde_json values.

use serde_json::{Map, Value};

/// Opaque signature fields removed wherever they appear.
const OPAQUE_KEYS: [&str; 8] = [
    "thought_signature",
    "thoughtSignature",
    "thought_signatures",
    "thoughtSignatures",
    "reasoning_signature",
    "reasoningSignature",
    "encrypted_reasoning",
    "encryptedReasoning",
];

/// Fields stripped from reasoning/thinking objects.
const REASONING_KEYS: [&str; 3] = ["signature", "encrypted_content", "encryptedContent"];

/// Types that mark an object as reasoning/thinking material.
const REASONING_TYPES: [&str; 4] = ["thinking", "thought", "reasoning", "redacted_thinking"];

/// Top-level keys whose schemas must never be touched.
const SKIPPED_TOP_KEYS: [&str; 3] = ["tools", "tool_choice", "response_format"];

/// Provider wrapper object keys removed when signature stripping empties them.
const WRAPPER_KEYS: [&str; 9] = [
    "extra_content",
    "provider_metadata",
    "providerMetadata",
    "provider_options",
    "providerOptions",
    "google",
    "vertex",
    "anthropic",
    "openai",
];

/// Keys whose non-empty text makes a reasoning object readable.
const TEXT_KEYS: [&str; 4] = ["text", "thinking", "content", "summary"];

/// The outcome of cleaning one value: kept with `n` removals made at or
/// below it, or dropped because it became empty strictly because signature
/// fields were removed (`emptied` marks values that became empty containers
/// from stripping, which is what triggers wrapper cleanup).
struct Outcome {
    removed: usize,
    emptied: bool,
}

/// Strip foreign reasoning/signature material from a request body. Returns
/// the number of removals so callers can decide whether to re-serialize.
pub fn sanitize_request(body: &mut Value) -> usize {
    clean_value(body, false, true).removed
}

/// Clean one value. `in_array` marks array elements ("data" of a
/// redacted_thinking element is left in place because the element itself is
/// dropped whole). `top` marks the request root, where tool schema keys are
/// skipped.
fn clean_value(value: &mut Value, in_array: bool, top: bool) -> Outcome {
    match value {
        Value::Object(map) => clean_object(map, in_array, top),
        Value::Array(items) => clean_array(items),
        _ => Outcome {
            removed: 0,
            emptied: false,
        },
    }
}

fn clean_object(map: &mut Map<String, Value>, in_array: bool, top: bool) -> Outcome {
    let mut removed = 0usize;
    let was_nonempty = !map.is_empty();
    let reasoning = is_reasoning_object(map);
    let redacted = map.get("type").and_then(Value::as_str) == Some("redacted_thinking");
    let mut drop_keys: Vec<String> = Vec::new();
    for (key, val) in map.iter_mut() {
        if top && SKIPPED_TOP_KEYS.contains(&key.as_str()) {
            continue;
        }
        if OPAQUE_KEYS.contains(&key.as_str())
            || (reasoning && REASONING_KEYS.contains(&key.as_str()))
            || (redacted && !in_array && key == "data")
        {
            removed += 1;
            drop_keys.push(key.clone());
            continue;
        }
        let outcome = clean_value(val, in_array, false);
        removed += outcome.removed;
        // A provider wrapper object that became empty strictly because
        // stripping removed its signature fields is dropped with its key.
        // Non-wrapper keys (such as "content", "parts", or "messages") and
        // pre-existing empty containers are preserved.
        if outcome.emptied && WRAPPER_KEYS.contains(&key.as_str()) {
            drop_keys.push(key.clone());
            removed += 1;
        }
    }
    for key in &drop_keys {
        map.remove(key);
    }
    Outcome {
        removed,
        emptied: map.is_empty() && was_nonempty && removed > 0,
    }
}

fn clean_array(items: &mut Vec<Value>) -> Outcome {
    let mut removed = 0usize;
    let was_nonempty = !items.is_empty();
    let mut kept: Vec<Value> = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        let mut item = item;
        // redacted_thinking elements are dropped whole, signature or not.
        if item.get("type").and_then(Value::as_str) == Some("redacted_thinking") {
            removed += 1;
            continue;
        }
        let outcome = clean_value(&mut item, true, false);
        removed += outcome.removed;
        // Reasoning elements left without readable text are noise; so are
        // objects that became {} strictly from signature removal.
        let unreadable = item.get("type").and_then(Value::as_str) == Some("reasoning")
            && !has_readable_text(&item);
        if outcome.emptied || unreadable {
            removed += 1;
            continue;
        }
        kept.push(item);
    }
    *items = kept;
    Outcome {
        removed,
        emptied: items.is_empty() && was_nonempty && removed > 0,
    }
}

/// An object is reasoning material when its type says so or it carries a
/// "thinking"/"thought" marker (Gemini parts use `thought: true`).
fn is_reasoning_object(map: &Map<String, Value>) -> bool {
    REASONING_TYPES.contains(&map.get("type").and_then(Value::as_str).unwrap_or(""))
        || map.contains_key("thinking")
        || map.contains_key("thought")
}

/// True when the value still carries readable text under one of TEXT_KEYS.
fn has_readable_text(value: &Value) -> bool {
    TEXT_KEYS.iter().any(|key| match value.get(*key) {
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => items.iter().any(|item| match item {
            Value::String(text) => !text.is_empty(),
            other => other
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty()),
        }),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_gemini_bridge_signatures_from_chat_completions() {
        let mut body = json!({
            "model": "qwen4",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "calling",
                 "thought_signature": "msg-sig",
                 "tool_calls": [{"id": "c1", "type": "function",
                                 "function": {"name": "f", "arguments": "{}"}}],
                 "extra_content": {"google": {"thought_signature": "sig"}}},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"}
            ]
        });
        let stripped = sanitize_request(&mut body);
        assert!(stripped > 0);
        // Text and tool call structure are preserved.
        assert_eq!(body["messages"][1]["content"], json!("calling"));
        assert_eq!(
            body["messages"][1]["tool_calls"][0]["function"]["name"],
            json!("f")
        );
        // Opaque keys and the emptied wrapper are gone.
        assert!(body["messages"][1].get("thought_signature").is_none());
        assert!(body["messages"][1].get("extra_content").is_none());
    }

    #[test]
    fn strips_gemini_contents_parts_keeps_thought_text_and_function_call() {
        let mut body = json!({
            "model": "gemini-2.5-pro",
            "contents": [
                {"role": "model", "parts": [
                    {"text": "visible reasoning", "thought": true},
                    {"functionCall": {"name": "f", "args": {"x": 1}},
                     "thoughtSignature": "sig1"},
                    {"thoughtSignature": "sig2"}
                ]}
            ]
        });
        let stripped = sanitize_request(&mut body);
        assert!(stripped > 0);
        let parts = body["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["text"], json!("visible reasoning"));
        assert_eq!(parts[0]["thought"], json!(true));
        assert_eq!(parts[1]["functionCall"]["name"], json!("f"));
        assert!(parts[1].get("thoughtSignature").is_none());
    }

    #[test]
    fn strips_anthropic_thinking_and_redacted_blocks() {
        let mut body = json!({
            "model": "claude",
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "inner", "signature": "s"},
                    {"type": "redacted_thinking", "data": "opaque"},
                    {"type": "text", "text": "answer"},
                    {"type": "tool_use", "id": "t1", "name": "f", "input": {}}
                ]}
            ]
        });
        let stripped = sanitize_request(&mut body);
        assert!(stripped > 0);
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0], json!({"type": "thinking", "thinking": "inner"}));
        assert_eq!(blocks[1]["type"], json!("text"));
        assert_eq!(blocks[2]["type"], json!("tool_use"));
        assert_eq!(blocks[2]["name"], json!("f"));
    }

    #[test]
    fn drops_redacted_thinking_data_only_outside_arrays() {
        let mut body = json!({"x": {"type": "redacted_thinking", "data": "blob"}});
        sanitize_request(&mut body);
        assert_eq!(body["x"], json!({"type": "redacted_thinking"}));
    }

    #[test]
    fn strips_responses_reasoning_items() {
        let mut body = json!({
            "model": "gpt-5",
            "input": [
                {"type": "reasoning", "id": "r1", "encrypted_content": "blob"},
                {"type": "reasoning", "id": "r2",
                 "summary": [{"type": "summary_text", "text": "plan"}],
                 "encrypted_content": "blob2"},
                {"type": "message", "role": "user", "content": "hi"},
                {"type": "function_call", "call_id": "c1", "name": "f",
                 "arguments": "{}"}
            ]
        });
        let stripped = sanitize_request(&mut body);
        assert!(stripped > 0);
        let input = body["input"].as_array().unwrap();
        // r1 lost its only payload and has no readable text: dropped.
        // r2 kept its summary minus the encrypted content.
        assert_eq!(input.len(), 3);
        assert_eq!(input[0]["type"], json!("reasoning"));
        assert_eq!(input[0]["summary"][0]["text"], json!("plan"));
        assert!(input[0].get("encrypted_content").is_none());
        assert_eq!(input[1]["role"], json!("user"));
        assert_eq!(input[2]["type"], json!("function_call"));
    }

    #[test]
    fn leaves_tool_schemas_untouched() {
        let mut body = json!({
            "model": "qwen4",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {
                "name": "f",
                "parameters": {"type": "object",
                               "properties": {"thought_signature": {"type": "string"}}}
            }}],
            "tool_choice": "auto",
            "response_format": {"type": "json_object"}
        });
        let stripped = sanitize_request(&mut body);
        assert_eq!(stripped, 0);
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"]["thought_signature"],
            json!({"type": "string"})
        );
        assert_eq!(body["tool_choice"], json!("auto"));
        assert_eq!(body["response_format"], json!({"type": "json_object"}));
    }

    #[test]
    fn preserves_pre_existing_empty_metadata() {
        let mut body = json!({
            "model": "qwen4",
            "messages": [{"role": "assistant", "content": "ok",
                          "provider_metadata": {}, "extra_content": {}}]
        });
        let stripped = sanitize_request(&mut body);
        assert_eq!(stripped, 0);
        assert!(body["messages"][0]["provider_metadata"].is_object());
        assert!(body["messages"][0]["extra_content"].is_object());
    }

    #[test]
    fn preserves_reasoning_content_and_summary_text() {
        let mut body = json!({
            "model": "qwen4",
            "messages": [{"role": "assistant", "reasoning_content": "deliberating",
                          "content": "done"}]
        });
        let stripped = sanitize_request(&mut body);
        assert_eq!(stripped, 0);
        assert_eq!(
            body["messages"][0]["reasoning_content"],
            json!("deliberating")
        );
        assert_eq!(body["messages"][0]["content"], json!("done"));
    }

    #[test]
    fn preserves_non_wrapper_array_key_when_emptied() {
        let mut body = json!({
            "model": "claude",
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "redacted_thinking", "data": "opaque"}
                ]}
            ]
        });
        let stripped = sanitize_request(&mut body);
        assert!(stripped > 0);
        assert_eq!(body["messages"][0]["content"], json!([]));
    }
}
