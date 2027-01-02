// crates/locaility-server/src/protocols/anthropic_tests.rs
//! Unit tests for the Anthropic Messages adapter (anthropic.rs): request and
//! response translation plus the SSE stream state machine. Kept in its own
//! file so the implementation stays under the per-file line cap.

use super::*;
use crate::protocols::collect_stream_events;
use serde_json::{json, Value};

/// Drive the translator with fake OpenAI SSE chunks and collect events.
fn stream_events(chunks: &[&str]) -> Vec<Value> {
    collect_stream_events(AnthropicTranslator::new("qwen4"), chunks)
}

#[test]
fn translates_a_simple_request() {
    let req = json!({"model": "qwen4", "max_tokens": 128, "temperature": 0.7,
        "messages": [{"role": "user", "content": "hi"}], "stream": false});
    let chat = translate_request(&req).unwrap();
    assert_eq!(chat["model"], json!("qwen4"));
    assert_eq!(
        chat["messages"][0],
        json!({"role": "user", "content": "hi"})
    );
    assert_eq!(chat["max_tokens"], json!(128));
    assert_eq!(chat["temperature"], json!(0.7));
    assert!(chat.get("stream").is_none());
}

#[test]
fn translates_system_blocks_and_tool_result() {
    let req = json!({
        "model": "m",
        "system": [{"type": "text", "text": "sys one"}, {"type": "text", "text": "sys two"}],
        "stop_sequences": ["END"],
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "run it"},
            {"type": "tool_result", "tool_call_id": "t1", "content": [{"type": "text", "text": "42"}]},
        ]}],
    });
    let chat = translate_request(&req).unwrap();
    assert_eq!(
        chat["messages"][0],
        json!({"role": "system", "content": "sys one\nsys two"})
    );
    // tool_result messages precede follow-up user text so OpenAI/llama.cpp
    // chat templates see tool outputs immediately after assistant tool_calls.
    assert_eq!(chat["messages"][1]["role"], json!("tool"));
    assert_eq!(chat["messages"][1]["tool_call_id"], json!("t1"));
    assert_eq!(chat["messages"][1]["content"], json!("42"));
    assert_eq!(
        chat["messages"][2],
        json!({"role": "user", "content": "run it"})
    );
    assert_eq!(chat["stop"], json!(["END"]));
}

#[test]
fn translates_assistant_tool_use_and_tools() {
    let req = json!({
        "model": "m",
        "tools": [{"name": "get_weather", "description": "d", "input_schema": {"type": "object"}}],
        "tool_choice": {"type": "tool", "name": "get_weather", "disable_parallel_tool_use": true},
        "messages": [{"role": "assistant", "content": [
            {"type": "text", "text": "checking"},
            {"type": "tool_use", "id": "tu1", "name": "get_weather", "input": {"city": "NY"}},
        ]}],
    });
    let chat = translate_request(&req).unwrap();
    assert_eq!(chat["tools"][0]["type"], json!("function"));
    assert_eq!(chat["tools"][0]["function"]["name"], json!("get_weather"));
    assert_eq!(chat["parallel_tool_calls"], json!(false));
    assert_eq!(
        chat["tool_choice"],
        json!({"type": "function", "function": {"name": "get_weather"}})
    );
    assert_eq!(chat["messages"].as_array().unwrap().len(), 1);
    assert_eq!(chat["messages"][0]["role"], json!("assistant"));
    assert_eq!(chat["messages"][0]["content"], json!("checking"));
    assert_eq!(chat["messages"][0]["tool_calls"][0]["id"], json!("tu1"));
    let args = chat["messages"][0]["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(args).unwrap()["city"],
        json!("NY")
    );
}

#[test]
fn rejects_bad_requests() {
    assert!(translate_request(&json!({"model": "m"})).is_err());
    assert!(translate_request(&json!({"messages": []})).is_err());
    let bad = json!({"model": "m", "messages": [{"role": "tool", "content": "x"}]});
    assert!(translate_request(&bad).is_err());
    let bad_choice = json!({"model": "m", "messages": [], "tool_choice": {"type": "weird"}});
    assert!(translate_request(&bad_choice).is_err());
}

#[test]
fn translates_buffered_response() {
    let openai = json!({
        "choices": [{"message": {"content": "hello", "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{\"a\":1}"}}
        ]}, "finish_reason": "tool_calls"}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 7},
    });
    let translated = translate_response(&openai, "qwen4");
    assert_eq!(translated["type"], json!("message"));
    assert_eq!(translated["model"], json!("qwen4"));
    assert_eq!(
        translated["content"][0],
        json!({"type": "text", "text": "hello"})
    );
    assert_eq!(translated["content"][1]["type"], json!("tool_use"));
    assert_eq!(translated["content"][1]["input"]["a"], json!(1));
    assert_eq!(translated["stop_reason"], json!("tool_use"));
    assert_eq!(translated["usage"]["input_tokens"], json!(5));
    assert_eq!(translated["usage"]["output_tokens"], json!(7));
}

#[test]
fn maps_finish_reasons() {
    for (from, to) in [
        ("stop", "end_turn"),
        ("length", "max_tokens"),
        ("tool_calls", "tool_use"),
        ("content_filter", "refusal"),
        ("stop_sequence", "stop_sequence"),
        ("weird", "end_turn"),
    ] {
        assert_eq!(map_finish_reason(from), to);
    }
}

#[test]
fn translates_structured_output_thinking_cache_and_malformed_args() {
    let req = json!({
        "model": "qwen4",
        "output_config": {
            "format": {
                "type": "json_schema",
                "name": "verdict",
                "schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}
            }
        },
        "messages": [{"role": "user", "content": "check"}]
    });
    let chat = translate_request(&req).unwrap();
    assert_eq!(chat["response_format"]["type"], json!("json_schema"));
    assert_eq!(
        chat["response_format"]["json_schema"]["name"],
        json!("verdict")
    );

    let openai = json!({
        "choices": [{
            "message": {
                "reasoning_content": "step 1",
                "content": "calling",
                "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "empty_fn", "arguments": ""}},
                    {"id": "c2", "type": "function", "function": {"name": "broken_fn", "arguments": "{\"path\":\"foo"}}
                ]
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 120,
            "completion_tokens": 30,
            "prompt_tokens_details": {"cached_tokens": 80}
        }
    });
    let resp = translate_response(&openai, "qwen4");
    assert_eq!(
        resp["content"][0],
        json!({"type": "thinking", "thinking": "step 1"})
    );
    assert_eq!(
        resp["content"][1],
        json!({"type": "text", "text": "calling"})
    );
    assert_eq!(resp["content"][2]["input"], json!({}));
    assert_eq!(resp["content"][3]["input"]["_parse_error"], json!(true));
    assert_eq!(
        resp["content"][3]["input"]["_raw"],
        json!("{\"path\":\"foo")
    );
    // Forced to tool_use even when backend reported "stop".
    assert_eq!(resp["stop_reason"], json!("tool_use"));
    assert_eq!(resp["usage"]["cache_read_input_tokens"], json!(80));
}

#[test]
fn translates_interleaved_parallel_tools_and_thinking_stream() {
    let events = stream_events(&[
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hmm \"}}]}",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"ok\"}}]}",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"t0\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"p\\\":\"}}]}}]}",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"t1\",\"function\":{\"name\":\"grep\",\"arguments\":\"{\\\"q\\\":\"}}]}}]}",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a\\\"}\"}}]}}]}",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"arguments\":\"\\\"b\\\"}\"}}]},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":30}}}",
    ]);
    let starts: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "content_block_start")
        .collect();
    assert_eq!(starts.len(), 3);
    assert_eq!(starts[0]["content_block"]["type"], json!("thinking"));
    assert_eq!(starts[1]["content_block"]["id"], json!("t0"));
    assert_eq!(starts[2]["content_block"]["id"], json!("t1"));
    let idx1 = starts[1]["index"].as_u64().unwrap();
    let idx2 = starts[2]["index"].as_u64().unwrap();
    let p0: String = events
        .iter()
        .filter(|e| e["type"] == "content_block_delta" && e["index"].as_u64() == Some(idx1))
        .filter_map(|e| e["delta"]["partial_json"].as_str())
        .collect();
    let p1: String = events
        .iter()
        .filter(|e| e["type"] == "content_block_delta" && e["index"].as_u64() == Some(idx2))
        .filter_map(|e| e["delta"]["partial_json"].as_str())
        .collect();
    assert_eq!(p0, "{\"p\":\"a\"}");
    assert_eq!(p1, "{\"q\":\"b\"}");
    let delta = events
        .iter()
        .find(|e| e["type"] == "message_delta")
        .unwrap();
    assert_eq!(delta["delta"]["stop_reason"], json!("tool_use"));
    assert_eq!(delta["usage"]["cache_read_input_tokens"], json!(30));
}

#[test]
fn translates_text_stream() {
    let events = stream_events(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"He\"},\"index\":0}]}",
        "data: {\"choices\":[{\"delta\":{\"content\":\"llo\"},\"index\":0}],\"usage\":{\"completion_tokens\":3}}",
        "data: {\"choices\":[{\"delta\":{},\"index\":0,\"finish_reason\":\"stop\"}]}",
    ]);
    let kinds: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(&kinds[..2], ["message_start", "content_block_start"]);
    assert!(
        events
            .iter()
            .filter(|e| e["type"] == "content_block_delta")
            .count()
            >= 2
    );
    assert!(kinds.contains(&"content_block_stop"));
    assert!(kinds.contains(&"message_delta"));
    assert!(kinds.contains(&"message_stop"));
    let message_delta = events
        .iter()
        .find(|e| e["type"] == "message_delta")
        .unwrap();
    assert_eq!(message_delta["delta"]["stop_reason"], json!("end_turn"));
    assert_eq!(message_delta["usage"]["output_tokens"], json!(3));
    let text: String = events
        .iter()
        .filter(|e| e["type"] == "content_block_delta")
        .filter_map(|e| e["delta"]["text"].as_str())
        .collect();
    assert_eq!(text, "Hello");
}

#[test]
fn translates_tool_stream() {
    let events = stream_events(&[
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"f\",\"arguments\":\"{\\\"a\\\":\"}}]},\"finish_reason\":null}]}",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}",
    ]);
    let starts: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "content_block_start")
        .collect();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["content_block"]["type"], json!("tool_use"));
    assert_eq!(starts[0]["content_block"]["name"], json!("f"));
    let joined: String = events
        .iter()
        .filter(|e| e["type"] == "content_block_delta")
        .filter_map(|d| d["delta"]["partial_json"].as_str())
        .collect();
    assert_eq!(joined, "{\"a\":1}");
    let message_delta = events
        .iter()
        .find(|e| e["type"] == "message_delta")
        .unwrap();
    assert_eq!(message_delta["delta"]["stop_reason"], json!("tool_use"));
}
