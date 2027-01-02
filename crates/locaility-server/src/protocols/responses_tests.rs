// crates/locaility-server/src/protocols/responses_tests.rs
//! Unit tests for the OpenAI Responses adapter (responses.rs): request and
//! response translation plus the SSE stream state machine. Kept in its own
//! file so the implementation stays under the per-file line cap.

use super::*;
use crate::protocols::collect_stream_events;
use serde_json::{json, Value};

/// Drive the translator with fake OpenAI SSE chunks and collect events.
fn stream_events(chunks: &[&str]) -> Vec<Value> {
    collect_stream_events(ResponsesTranslator::new("qwen4"), chunks)
}

#[test]
fn translates_a_simple_request() {
    let req = json!({"model": "qwen4", "instructions": "be brief",
        "max_output_tokens": 64, "input": "hi", "stream": true});
    let chat = translate_request(&req).unwrap();
    assert_eq!(chat["model"], json!("qwen4"));
    assert_eq!(
        chat["messages"][0],
        json!({"role": "system", "content": "be brief"})
    );
    assert_eq!(
        chat["messages"][1],
        json!({"role": "user", "content": "hi"})
    );
    assert_eq!(chat["max_tokens"], json!(64));
    assert_eq!(chat["stream"], json!(true));
}

#[test]
fn translates_input_items() {
    let req = json!({"model": "m", "input": [
        {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "sys"}]},
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "a"}, {"type": "input_text", "text": "b"}]},
        {"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{\"x\":1}"},
        {"type": "function_call_output", "call_id": "c1", "output": "done"},
    ]});
    let chat = translate_request(&req).unwrap();
    let msgs = chat["messages"].as_array().unwrap();
    assert_eq!(msgs[0], json!({"role": "system", "content": "sys"}));
    assert_eq!(msgs[1]["content"], json!("a\nb"));
    assert_eq!(msgs[2]["tool_calls"][0]["function"]["name"], json!("f"));
    assert_eq!(
        msgs[3],
        json!({"role": "tool", "tool_call_id": "c1", "content": "done"})
    );
}

#[test]
fn translates_tools_flat_and_nested() {
    let req = json!({"model": "m", "input": "x", "tool_choice": {"type": "function", "name": "g"},
    "tools": [
        {"type": "function", "name": "f", "description": "d", "parameters": {"type": "object"}},
        {"type": "function", "function": {"name": "g", "parameters": {"type": "object"}}},
    ]});
    let chat = translate_request(&req).unwrap();
    assert_eq!(chat["tools"][0]["function"]["name"], json!("f"));
    assert_eq!(chat["tools"][1]["function"]["name"], json!("g"));
    assert_eq!(
        chat["tool_choice"],
        json!({"type": "function", "function": {"name": "g"}})
    );
}

#[test]
fn rejects_bad_requests() {
    assert!(translate_request(&json!({"model": "m"})).is_err());
    assert!(translate_request(&json!({"input": "x"})).is_err());
    let bad = json!({"model": "m", "input": [{"type": "weird"}]});
    assert!(translate_request(&bad).is_err());
    let bad_tool = json!({"model": "m", "input": "x", "tools": [{"type": "custom"}]});
    assert!(translate_request(&bad_tool).is_err());
}

#[test]
fn translates_buffered_response() {
    let openai = json!({
        "choices": [{"message": {"content": "hello", "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{\"a\":1}"}}
        ]}, "finish_reason": "tool_calls"}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 7},
    });
    let resp = translate_response(&openai, "qwen4");
    assert_eq!(resp["object"], json!("response"));
    assert_eq!(resp["status"], json!("completed"));
    assert_eq!(resp["model"], json!("qwen4"));
    assert_eq!(resp["output_text"], json!("hello"));
    assert_eq!(resp["output"][0]["type"], json!("message"));
    assert_eq!(resp["output"][0]["content"][0]["text"], json!("hello"));
    assert_eq!(resp["output"][1]["type"], json!("function_call"));
    assert_eq!(resp["output"][1]["call_id"], json!("c1"));
    assert_eq!(
        resp["usage"],
        json!({"input_tokens": 5, "output_tokens": 7, "total_tokens": 12})
    );
}

#[test]
fn translates_text_stream() {
    let events = stream_events(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"He\"},\"index\":0}]}",
        "data: {\"choices\":[{\"delta\":{\"content\":\"llo\"},\"index\":0}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}",
    ]);
    let kinds: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(
        &kinds[..2],
        ["response.created", "response.output_item.added"]
    );
    assert_eq!(events[2]["delta"], json!("He"));
    let joined: String = events
        .iter()
        .filter(|e| e["type"] == "response.output_text.delta")
        .filter_map(|e| e["delta"].as_str())
        .collect();
    assert_eq!(joined, "Hello");
    let last = events.last().unwrap();
    assert_eq!(last["type"], json!("response.completed"));
    assert_eq!(last["response"]["output_text"], json!("Hello"));
    assert_eq!(last["response"]["usage"]["output_tokens"], json!(3));
    assert_eq!(
        last["response"]["output"][0]["content"][0]["text"],
        json!("Hello")
    );
}

#[test]
fn translates_tool_stream() {
    let events = stream_events(&[
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"f\",\"arguments\":\"{\\\"a\\\":\"}}]},\"finish_reason\":null}]}",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}",
    ]);
    let added: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "response.output_item.added")
        .collect();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["item"]["type"], json!("function_call"));
    assert_eq!(added[0]["item"]["call_id"], json!("c1"));
    let joined: String = events
        .iter()
        .filter(|e| e["type"] == "response.function_call_arguments.delta")
        .filter_map(|e| e["delta"].as_str())
        .collect();
    assert_eq!(joined, "{\"a\":1}");
    let last = events.last().unwrap();
    assert_eq!(last["type"], json!("response.completed"));
    assert_eq!(
        last["response"]["output"][0]["arguments"],
        json!("{\"a\":1}")
    );
    assert!(events
        .iter()
        .any(|e| e["type"] == "response.function_call_arguments.done"));
}

#[test]
fn translates_structured_output_reasoning_parallel_replay_and_incomplete() {
    let req = json!({
        "model": "qwen4",
        "reasoning": {"effort": "high"},
        "text": {"format": {"type": "json_schema", "name": "plan", "schema": {"type": "object"}, "strict": true}},
        "input": [
            {"type": "message", "role": "user", "content": "run both"},
            {"type": "message", "role": "assistant", "content": "working"},
            {"type": "function_call", "call_id": "c1", "name": "f1", "arguments": "{}"},
            {"type": "function_call", "call_id": "c2", "name": "f2", "arguments": "{\"k\":1}"},
            {"type": "function_call_output", "call_id": "c1", "output": [{"type": "input_text", "text": "r1"}]},
            {"type": "function_call_output", "call_id": "c2", "output": {"text": "r2"}}
        ]
    });
    let chat = translate_request(&req).unwrap();
    assert_eq!(chat["reasoning_effort"], json!("high"));
    assert_eq!(chat["response_format"]["type"], json!("json_schema"));
    assert_eq!(
        chat["response_format"]["json_schema"]["name"],
        json!("plan")
    );
    let msgs = chat["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 4);
    assert_eq!(msgs[1]["role"], json!("assistant"));
    assert_eq!(msgs[1]["content"], json!("working"));
    assert_eq!(msgs[1]["tool_calls"].as_array().unwrap().len(), 2);
    assert_eq!(msgs[2]["content"], json!("r1"));
    assert_eq!(msgs[3]["content"], json!("r2"));

    let openai = json!({
        "choices": [{
            "message": {
                "reasoning_content": "thinking hard",
                "content": "partial",
                "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "empty", "arguments": ""}}
                ]
            },
            "finish_reason": "length"
        }],
        "usage": {
            "prompt_tokens": 100,
            "completion_tokens": 50,
            "prompt_tokens_details": {"cached_tokens": 40}
        }
    });
    let resp = translate_response(&openai, "qwen4");
    assert_eq!(resp["status"], json!("incomplete"));
    assert_eq!(
        resp["incomplete_details"]["reason"],
        json!("max_output_tokens")
    );
    assert_eq!(resp["output"][0]["type"], json!("reasoning"));
    assert_eq!(
        resp["output"][0]["summary"][0]["text"],
        json!("thinking hard")
    );
    assert_eq!(resp["output"][2]["arguments"], json!("{}"));
    assert_eq!(
        resp["usage"]["input_tokens_details"]["cached_tokens"],
        json!(40)
    );

    let events = stream_events(&[
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"plan \"}}]}",
        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":5,\"prompt_tokens_details\":{\"cached_tokens\":10}}}",
    ]);
    assert!(events
        .iter()
        .any(|e| e["type"] == "response.reasoning_summary_text.delta"));
    assert!(events
        .iter()
        .any(|e| e["type"] == "response.reasoning_summary_text.done"));
    assert!(events
        .iter()
        .any(|e| e["type"] == "response.output_text.done"));
    let last = events.last().unwrap();
    assert_eq!(last["type"], json!("response.incomplete"));
    assert_eq!(last["response"]["status"], json!("incomplete"));
    assert_eq!(
        last["response"]["usage"]["input_tokens_details"]["cached_tokens"],
        json!(10)
    );
}
