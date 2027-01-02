// crates/locaility-cli/tests/protocol_conformance.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Black-box protocol translation conformance suite (issue #55).
//!
//! Exercises realistic Claude Code (`/v1/messages`) and Codex-style
//! (`/v1/responses`) payloads end to end against the compiled
//! `locaility-gateway` binary and an in-process scripted OpenAI backend:
//! buffered + streaming single and interleaved parallel tool calls, multi-turn
//! tool replay, structured outputs, reasoning/thinking blocks, cache token
//! accounting, malformed/empty tool arguments, non-2xx upstream error
//! envelopes, and mid-stream / mid-prefill client disconnect cleanup.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::{get_req, post_json, FakeBackend, GatewayProc};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn conformance_config(fake_url: &str) -> Value {
    json!({
        "runtime": "static",
        "gateway": {
            "queue_timeout_s": 5,
            "max_queue": 4,
            "sanitize_thought_signatures": true,
        },
        "slots": [{
            "name": "slot1",
            "role": "general",
            "memory_gib": 10,
            "max_concurrency": 1,
            "tensor_parallel_size": 1,
        }],
        "models": {
            "coder": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 20},
        }
    })
}

async fn start_harness(tag: &str) -> (FakeBackend, GatewayProc) {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start(tag, conformance_config(&fake.url), &[]).await;
    (fake, gw)
}

/// Parse named/unnamed SSE events from a raw HTTP body into `(event_name, json)`.
fn parse_sse_events(body: &[u8]) -> Vec<(Option<String>, Value)> {
    let text = String::from_utf8_lossy(body);
    let mut out = Vec::new();
    let mut cur_event: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            cur_event = None;
            continue;
        }
        if let Some(ev) = line.strip_prefix("event:") {
            cur_event = Some(ev.trim().to_string());
        } else if let Some(data) = line.strip_prefix("data:") {
            let trimmed = data.trim();
            if trimmed.is_empty() || trimmed == "[DONE]" {
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                out.push((cur_event.clone(), val));
            }
        }
    }
    out
}

async fn wait_idle_and_unheld(port: u16) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let health = get_req(port, "/health", &[]).await.json();
        let queue = get_req(port, "/admin/queue", &[]).await.json();
        let running = health["running"].as_i64().unwrap_or(-1);
        let queued = health["queued"].as_i64().unwrap_or(-1);
        let holds = queue["holds"].as_array().map(|a| a.len()).unwrap_or(1);
        if running == 0 && queued == 0 && holds == 0 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    false
}

async fn wait_for_aborts(state: &common::FakeBackendState, min_count: u64) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if state.aborted_streams.load(Ordering::SeqCst) >= min_count {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

/// Send an HTTP/1.1 POST over raw TCP, optionally wait until `read_bytes` > 0
/// or a fixed `drop_after` delay, then abruptly drop the socket.
async fn send_and_disconnect(
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
    body: &Value,
    wait_for_first_chunk: bool,
    drop_after: Duration,
) {
    let payload = serde_json::to_vec(body).expect("serialize body");
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        payload.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .expect("connect to gateway");
    stream.write_all(req.as_bytes()).await.expect("write head");
    stream.write_all(&payload).await.expect("write body");
    stream.flush().await.expect("flush request");

    if wait_for_first_chunk {
        let mut buf = [0u8; 4096];
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await;
    } else {
        tokio::time::sleep(drop_after).await;
    }
    drop(stream);
}

#[tokio::test]
async fn anthropic_claude_code_conformance() {
    let (fake, gw) = start_harness("proto-anth").await;

    // 1. Buffered: thinking + text + empty/malformed tool args + cache tokens + stop override.
    fake.state.push_response(
        200,
        json!({
            "id": "chatcmpl-anth-1",
            "object": "chat.completion",
            "model": "coder",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "reasoning_content": "checking repository layout",
                    "content": "Let me inspect two files.",
                    "tool_calls": [
                        {"id": "toolu_01", "type": "function", "function": {"name": "read_file", "arguments": ""}},
                        {"id": "toolu_02", "type": "function", "function": {"name": "edit_file", "arguments": "{\"path\":\"src/lib.rs\""}}
                    ]
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 200,
                "completion_tokens": 45,
                "prompt_tokens_details": {"cached_tokens": 120}
            }
        }),
    );

    // Realistic Claude Code multi-turn request with system blocks, foreign
    // thinking signature, assistant text+tool_use, tool_result+follow-up text,
    // disable_parallel_tool_use, and output_config structured output.
    let multi_turn_req = json!({
        "model": "coder",
        "max_tokens": 512,
        "system": [
            {"type": "text", "text": "You are a coding assistant."},
            {"type": "text", "text": "Be concise."}
        ],
        "tools": [
            {
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
            },
            {
                "name": "edit_file",
                "description": "Edit a file",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
            }
        ],
        "tool_choice": {"type": "auto", "disable_parallel_tool_use": true},
        "output_config": {
            "format": {
                "type": "json_schema",
                "name": "review",
                "schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}
            }
        },
        "messages": [
            {"role": "user", "content": "Fix the test"},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "old thought", "signature": "sig_foreign_abc"},
                {"type": "text", "text": "Reading file now"},
                {"type": "tool_use", "id": "toolu_prev", "name": "read_file", "input": {"path": "a.rs"}}
            ]},
            {"role": "user", "content": [
                {"type": "text", "text": "Now inspect b.rs too"},
                {"type": "tool_result", "tool_use_id": "toolu_prev", "content": [{"type": "text", "text": "fn main() {}"}]}
            ]}
        ]
    });

    let r = post_json(gw.port, "/v1/messages", &multi_turn_req, &[]).await;
    assert_eq!(r.status, 200, "body: {}", r.text());
    let body = r.json();
    assert_eq!(body["type"], json!("message"));
    assert_eq!(body["model"], json!("coder"));
    assert_eq!(body["stop_reason"], json!("tool_use"));
    assert_eq!(
        body["content"][0],
        json!({"type": "thinking", "thinking": "checking repository layout"})
    );
    assert_eq!(
        body["content"][1],
        json!({"type": "text", "text": "Let me inspect two files."})
    );
    assert_eq!(body["content"][2]["type"], json!("tool_use"));
    assert_eq!(body["content"][2]["input"], json!({}));
    assert_eq!(body["content"][3]["input"]["_parse_error"], json!(true));
    assert_eq!(body["usage"]["input_tokens"], json!(200));
    assert_eq!(body["usage"]["output_tokens"], json!(45));
    assert_eq!(body["usage"]["cache_read_input_tokens"], json!(120));

    // Verify exact translated OpenAI request sent to backend.
    let upstream = fake.snapshot_bodies();
    assert_eq!(upstream.len(), 1);
    let sent = &upstream[0];
    assert_eq!(sent["parallel_tool_calls"], json!(false));
    assert_eq!(sent["response_format"]["type"], json!("json_schema"));
    assert_eq!(
        sent["response_format"]["json_schema"]["name"],
        json!("review")
    );
    let msgs = sent["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["role"], json!("system"));
    assert_eq!(msgs[1]["role"], json!("user"));
    // Assistant text + tool_use merged into one message; thinking block omitted.
    assert_eq!(msgs[2]["role"], json!("assistant"));
    assert_eq!(msgs[2]["content"], json!("Reading file now"));
    assert_eq!(msgs[2]["tool_calls"][0]["id"], json!("toolu_prev"));
    // tool_result emitted BEFORE follow-up user text.
    assert_eq!(msgs[3]["role"], json!("tool"));
    assert_eq!(msgs[3]["tool_call_id"], json!("toolu_prev"));
    assert_eq!(msgs[3]["content"], json!("fn main() {}"));
    assert_eq!(msgs[4]["role"], json!("user"));
    assert_eq!(msgs[4]["content"], json!("Now inspect b.rs too"));

    // 2. Streaming: thinking + interleaved parallel tool calls (index 0 and 1) + cache usage.
    fake.state.push_stream(vec![
        r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"step 1 "}}]}"#.into(),
        r#"data: {"choices":[{"index":0,"delta":{"reasoning_content":"step 2"}}]}"#.into(),
        r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"t0","type":"function","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#.into(),
        r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"t1","type":"function","function":{"name":"edit_file","arguments":"{\"path\":"}}]}}]}"#.into(),
        r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"one.rs\"}"}}]}}]}"#.into(),
        r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"two.rs\"}"}}]},"finish_reason":"stop"}],"usage":{"prompt_tokens":90,"completion_tokens":24,"prompt_tokens_details":{"cached_tokens":60}}}"#.into(),
        "data: [DONE]".into(),
    ]);

    let stream_req = json!({
        "model": "coder",
        "max_tokens": 256,
        "stream": true,
        "messages": [{"role": "user", "content": "run parallel"}]
    });
    let sr = post_json(gw.port, "/v1/messages", &stream_req, &[]).await;
    assert_eq!(sr.status, 200);
    let events = parse_sse_events(&sr.body);
    assert_eq!(events.first().unwrap().0.as_deref(), Some("message_start"));
    assert_eq!(events.last().unwrap().0.as_deref(), Some("message_stop"));

    let starts: Vec<&Value> = events
        .iter()
        .filter(|(_, v)| v["type"] == "content_block_start")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(starts.len(), 3);
    assert_eq!(starts[0]["content_block"]["type"], json!("thinking"));
    assert_eq!(starts[1]["content_block"]["id"], json!("t0"));
    assert_eq!(starts[2]["content_block"]["id"], json!("t1"));
    let idx0 = starts[1]["index"].as_u64().unwrap();
    let idx1 = starts[2]["index"].as_u64().unwrap();
    let args0: String = events
        .iter()
        .filter(|(_, v)| v["type"] == "content_block_delta" && v["index"].as_u64() == Some(idx0))
        .filter_map(|(_, v)| v["delta"]["partial_json"].as_str())
        .collect();
    let args1: String = events
        .iter()
        .filter(|(_, v)| v["type"] == "content_block_delta" && v["index"].as_u64() == Some(idx1))
        .filter_map(|(_, v)| v["delta"]["partial_json"].as_str())
        .collect();
    assert_eq!(args0, "{\"path\":\"one.rs\"}");
    assert_eq!(args1, "{\"path\":\"two.rs\"}");

    let msg_delta = events
        .iter()
        .find(|(_, v)| v["type"] == "message_delta")
        .map(|(_, v)| v)
        .expect("message_delta present");
    assert_eq!(msg_delta["delta"]["stop_reason"], json!("tool_use"));
    assert_eq!(msg_delta["usage"]["output_tokens"], json!(24));
    assert_eq!(msg_delta["usage"]["cache_read_input_tokens"], json!(60));

    // Verify usage accounting in SQLite recorded cached_prompt_tokens across both calls.
    let usage = get_req(gw.port, "/admin/usage", &[]).await.json();
    let total_cached = usage["cached_prompt_tokens"].as_i64().unwrap_or(0);
    assert_eq!(total_cached, 180, "usage: {usage}");
}

#[tokio::test]
async fn responses_codex_conformance() {
    let (fake, gw) = start_harness("proto-resp").await;

    // 1. Buffered: reasoning + text + empty-args tool call + incomplete(length) + cache tokens.
    fake.state.push_response(
        200,
        json!({
            "id": "chatcmpl-resp-1",
            "object": "chat.completion",
            "model": "coder",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "reasoning": "analyzing diff",
                    "content": "Calling helper",
                    "tool_calls": [
                        {"id": "call_empty", "type": "function", "function": {"name": "status", "arguments": ""}}
                    ]
                },
                "finish_reason": "length"
            }],
            "usage": {
                "prompt_tokens": 150,
                "completion_tokens": 64,
                "prompt_tokens_details": {"cached_tokens": 90}
            }
        }),
    );

    let codex_req = json!({
        "model": "coder",
        "instructions": "You are Codex.",
        "parallel_tool_calls": true,
        "reasoning": {"effort": "medium"},
        "text": {
            "format": {
                "type": "json_schema",
                "name": "patch",
                "strict": true,
                "schema": {"type": "object", "properties": {"diff": {"type": "string"}}}
            }
        },
        "tools": [
            {"type": "function", "name": "status", "description": "git status", "parameters": {"type": "object"}},
            {"type": "function", "name": "read", "description": "read file", "parameters": {"type": "object"}}
        ],
        "tool_choice": {"type": "function", "function": {"name": "status"}},
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "check repo"}]},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "checking"}]},
            {"type": "function_call", "call_id": "c1", "name": "status", "arguments": "{}"},
            {"type": "function_call", "call_id": "c2", "name": "read", "arguments": "{\"path\":\"Cargo.toml\"}"},
            {"type": "function_call_output", "call_id": "c1", "output": [{"type": "input_text", "text": "clean"}]},
            {"type": "function_call_output", "call_id": "c2", "output": {"text": "[package]"}}
        ]
    });

    let r = post_json(gw.port, "/v1/responses", &codex_req, &[]).await;
    assert_eq!(r.status, 200, "body: {}", r.text());
    let body = r.json();
    assert_eq!(body["object"], json!("response"));
    assert_eq!(body["status"], json!("incomplete"));
    assert_eq!(
        body["incomplete_details"]["reason"],
        json!("max_output_tokens")
    );
    assert_eq!(body["output"][0]["type"], json!("reasoning"));
    assert_eq!(
        body["output"][0]["summary"][0]["text"],
        json!("analyzing diff")
    );
    assert_eq!(body["output"][1]["type"], json!("message"));
    assert_eq!(body["output"][2]["type"], json!("function_call"));
    assert_eq!(body["output"][2]["arguments"], json!("{}"));
    assert_eq!(
        body["usage"]["input_tokens_details"]["cached_tokens"],
        json!(90)
    );

    // Verify backend saw merged assistant message with 2 parallel tool_calls + structured output.
    let upstream = fake.snapshot_bodies();
    let sent = &upstream[0];
    assert_eq!(sent["reasoning_effort"], json!("medium"));
    assert_eq!(sent["parallel_tool_calls"], json!(true));
    assert_eq!(sent["response_format"]["type"], json!("json_schema"));
    assert_eq!(
        sent["tool_choice"],
        json!({"type": "function", "function": {"name": "status"}})
    );
    let msgs = sent["messages"].as_array().unwrap();
    // system (instructions), user, merged assistant+2 tool_calls, tool c1, tool c2
    assert_eq!(msgs.len(), 5, "msgs: {msgs:?}");
    assert_eq!(msgs[2]["role"], json!("assistant"));
    assert_eq!(msgs[2]["content"], json!("checking"));
    assert_eq!(msgs[2]["tool_calls"].as_array().unwrap().len(), 2);
    assert_eq!(msgs[3]["content"], json!("clean"));
    assert_eq!(msgs[4]["content"], json!("[package]"));

    // 2. Streaming: reasoning + interleaved parallel tool calls + response.incomplete.
    fake.state.push_stream(vec![
        r#"data: {"choices":[{"index":0,"delta":{"reasoning_content":"plan "}}]}"#.into(),
        r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"c10","type":"function","function":{"name":"read","arguments":"{\"f\":"}}]}}]}"#.into(),
        r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"c11","type":"function","function":{"name":"status","arguments":""}}]}}]}"#.into(),
        r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"x\"}"}}]},"finish_reason":"length"}],"usage":{"prompt_tokens":40,"completion_tokens":15,"prompt_tokens_details":{"cached_tokens":20}}}"#.into(),
        "data: [DONE]".into(),
    ]);

    let sreq = json!({
        "model": "coder",
        "stream": true,
        "input": "stream tools"
    });
    let sr = post_json(gw.port, "/v1/responses", &sreq, &[]).await;
    assert_eq!(sr.status, 200);
    let events = parse_sse_events(&sr.body);
    assert_eq!(
        events.first().unwrap().0.as_deref(),
        Some("response.created")
    );
    let last = &events.last().unwrap().1;
    assert_eq!(last["type"], json!("response.incomplete"));
    assert_eq!(last["response"]["status"], json!("incomplete"));
    assert_eq!(
        last["response"]["incomplete_details"]["reason"],
        json!("max_output_tokens")
    );
    let output = last["response"]["output"].as_array().unwrap();
    assert_eq!(output.len(), 3);
    assert_eq!(output[0]["type"], json!("reasoning"));
    assert_eq!(output[1]["call_id"], json!("c10"));
    assert_eq!(output[1]["arguments"], json!("{\"f\":\"x\"}"));
    assert_eq!(output[2]["call_id"], json!("c11"));
    assert_eq!(output[2]["arguments"], json!("{}"));
    assert_eq!(
        last["response"]["usage"]["input_tokens_details"]["cached_tokens"],
        json!(20)
    );
}

#[tokio::test]
async fn upstream_errors_return_native_envelopes() {
    let (fake, gw) = start_harness("proto-errs").await;

    // 1. Buffered 429 on Anthropic -> Anthropic error JSON (not 200 message).
    fake.state.push_response(
        429,
        json!({"error": {"message": "upstream overloaded", "type": "rate_limit_error"}}),
    );
    let r1 = post_json(
        gw.port,
        "/v1/messages",
        &json!({"model": "coder", "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}]}),
        &[],
    )
    .await;
    assert_eq!(r1.status, 429);
    let b1 = r1.json();
    assert_eq!(b1["type"], json!("error"));
    assert_eq!(b1["error"]["type"], json!("rate_limit_error"));
    assert_eq!(b1["error"]["message"], json!("upstream overloaded"));

    // 2. Streaming 500 on Anthropic -> HTTP 500 Anthropic error JSON (not 200 SSE).
    fake.state.status_override.store(500, Ordering::SeqCst);
    let r2 = post_json(
        gw.port,
        "/v1/messages",
        &json!({"model": "coder", "max_tokens": 16, "stream": true, "messages": [{"role": "user", "content": "hi"}]}),
        &[],
    )
    .await;
    assert_eq!(r2.status, 500);
    let b2 = r2.json();
    assert_eq!(b2["type"], json!("error"));
    assert_eq!(b2["error"]["type"], json!("api_error"));
    assert!(b2["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("forced failure"));

    // 3. Streaming 500 on Responses -> HTTP 500 OpenAI error JSON (not 200 SSE).
    let r3 = post_json(
        gw.port,
        "/v1/responses",
        &json!({"model": "coder", "stream": true, "input": "hi"}),
        &[],
    )
    .await;
    assert_eq!(r3.status, 500);
    let b3 = r3.json();
    assert_eq!(b3["error"]["type"], json!("server_error"));
    assert!(b3["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("forced failure"));

    // Reset override and verify slot is completely free.
    fake.state.status_override.store(200, Ordering::SeqCst);
    assert!(wait_idle_and_unheld(gw.port).await);
}

#[tokio::test]
async fn client_disconnect_releases_slot_and_task_hold_on_protocols() {
    let (fake, gw) = start_harness("proto-disc").await;

    // Build a long slow stream (30 chunks spaced by chunkgap:60 -> ~1.8s) so the
    // client definitely disconnects mid-stream while the backend is still sending.
    let make_long_stream = || -> Vec<String> {
        let mut frames = Vec::with_capacity(32);
        for i in 0..30 {
            frames.push(format!(
                r#"data: {{"choices":[{{"index":0,"delta":{{"content":"tok{i} "}}}}]}}"#
            ));
        }
        frames.push(
            r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#.to_string(),
        );
        frames.push("data: [DONE]".to_string());
        frames
    };

    // 1. Mid-stream disconnect on /v1/messages with an active multi-step task hold.
    fake.state.push_stream(make_long_stream());
    send_and_disconnect(
        gw.port,
        "/v1/messages",
        &[
            ("X-LOCAILITY-Task", "task-anth-disc"),
            ("X-LOCAILITY-Steps", "3"),
        ],
        &json!({
            "model": "coder",
            "max_tokens": 128,
            "stream": true,
            "messages": [{"role": "user", "content": "chunkgap:60 stream long"}]
        }),
        true,
        Duration::from_millis(50),
    )
    .await;
    assert!(
        wait_idle_and_unheld(gw.port).await,
        "slot/hold leaked after Anthropic mid-stream disconnect"
    );
    assert!(
        wait_for_aborts(&fake.state, 1).await,
        "upstream stream should have been aborted on Anthropic disconnect"
    );

    // 2. Mid-stream disconnect on /v1/responses with an active multi-step task hold.
    let before_aborts = fake.state.aborted_streams.load(Ordering::SeqCst);
    fake.state.push_stream(make_long_stream());
    send_and_disconnect(
        gw.port,
        "/v1/responses",
        &[
            ("X-LOCAILITY-Task", "task-resp-disc"),
            ("X-LOCAILITY-Steps", "3"),
        ],
        &json!({
            "model": "coder",
            "stream": true,
            "input": "chunkgap:60 stream long"
        }),
        true,
        Duration::from_millis(50),
    )
    .await;
    assert!(
        wait_idle_and_unheld(gw.port).await,
        "slot/hold leaked after Responses mid-stream disconnect"
    );
    assert!(
        wait_for_aborts(&fake.state, before_aborts + 1).await,
        "upstream stream should have been aborted on Responses disconnect"
    );

    // 3. Mid-prefill disconnect on /v1/messages (backend sleeps 800ms before headers).
    send_and_disconnect(
        gw.port,
        "/v1/messages",
        &[
            ("X-LOCAILITY-Task", "task-prefill-disc"),
            ("X-LOCAILITY-Steps", "2"),
        ],
        &json!({
            "model": "coder",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "sleep:800 slow prefill"}]
        }),
        false,
        Duration::from_millis(120),
    )
    .await;
    assert!(
        wait_idle_and_unheld(gw.port).await,
        "slot/hold leaked after mid-prefill disconnect (InFlightGuard)"
    );

    // 4. Subsequent normal request succeeds immediately with zero stranded locks.
    let ok = post_json(
        gw.port,
        "/v1/messages",
        &json!({
            "model": "coder",
            "max_tokens": 32,
            "messages": [{"role": "user", "content": "after disconnects"}]
        }),
        &[],
    )
    .await;
    assert_eq!(ok.status, 200, "follow-up failed: {}", ok.text());
}

#[tokio::test]
async fn translated_messages_and_responses_echo_prompt_id_header() {
    let (_fake, gw) = start_harness("proto-prompt-id").await;
    let custom_uuid = "12345678-1234-4123-8123-123456789abc";

    let msg = post_json(
        gw.port,
        "/v1/messages",
        &json!({
            "model": "coder",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "hello anthropic"}]
        }),
        &[("X-LOCAILITY-Prompt-Id", custom_uuid)],
    )
    .await;
    assert_eq!(msg.status, 200, "messages failed: {}", msg.text());
    assert_eq!(
        msg.header("x-locaility-prompt-id"),
        Some(custom_uuid),
        "expected X-LOCAILITY-Prompt-Id on /v1/messages response: {:?}",
        msg.headers
    );

    let resp = post_json(
        gw.port,
        "/v1/responses",
        &json!({
            "model": "coder",
            "input": "hello responses"
        }),
        &[],
    )
    .await;
    assert_eq!(resp.status, 200, "responses failed: {}", resp.text());
    let derived = resp
        .header("x-locaility-prompt-id")
        .expect("expected derived X-LOCAILITY-Prompt-Id on /v1/responses");
    assert_eq!(
        derived.len(),
        36,
        "must be canonical 36-char UUID: {derived}"
    );
}
