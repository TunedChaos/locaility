// crates/locaility-cli/tests/gateway_http.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Black-box HTTP conformance tests against the compiled `locaility-gateway`
//! binary and an in-process fake OpenAI backend (ported from
//! `tests/test_gateway_http.py`).

mod common;

use std::time::{Duration, Instant};

use common::{get_req, http_req, post_json, FakeBackend, GatewayProc, HttpResponse};
use serde_json::{json, Value};

fn base_config(fake_url: &str) -> Value {
    json!({
        "runtime": "static",
        "gateway": {
            "queue_timeout_s": 2,
            "max_queue": 3,
        },
        "slots": [{
            "name": "slot1",
            "role": "general",
            "memory_gib": 10,
            "max_concurrency": 1,
            "tensor_parallel_size": 1,
        }],
        "models": {
            "alpha": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 150},
            "beta": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 150},
            "huge": {"memory_gib": 99, "url": fake_url},
            "broken": {"memory_gib": 4, "url": fake_url, "fail_load": true},
        }
    })
}

async fn start_harness(tag: &str) -> (FakeBackend, GatewayProc) {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start(tag, base_config(&fake.url), &[]).await;
    (fake, gw)
}

async fn chat(
    port: u16,
    model: &str,
    content: &str,
    extra: Value,
    headers: &[(&str, &str)],
) -> HttpResponse {
    let mut body = json!({
        "model": model,
        "messages": [{"role": "user", "content": content}],
    });
    if let (Some(obj), Value::Object(map)) = (body.as_object_mut(), extra) {
        for (k, v) in map {
            obj.insert(k, v);
        }
    }
    post_json(port, "/v1/chat/completions", &body, headers).await
}

async fn wait_for_health(port: u16, running: i64, queued: i64) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let data = get_req(port, "/health", &[]).await.json();
        if data["running"].as_i64() == Some(running) && data["queued"].as_i64() == Some(queued) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

async fn wait_for_queue(port: u16, model: &str, key: &str, want: i64) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let data = get_req(port, "/admin/queue", &[]).await.json();
        let got = data["models"][model][key].as_i64().unwrap_or(0);
        if got >= want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test]
async fn health_and_models_and_validation_errors() {
    let (_fake, gw) = start_harness("basic").await;

    // 1. /health
    let h = get_req(gw.port, "/health", &[]).await;
    assert_eq!(h.status, 200);
    let data = h.json();
    assert_eq!(data["status"], "ok");
    assert_eq!(data["slots"], 1);
    assert_eq!(data["queued"], 0);
    assert_eq!(data["running"], 0);
    assert_eq!(data["idle_timeout_s"], 900);
    assert_eq!(data["nodes"], 0);
    assert!(data["version"].is_string());

    // 2. /v1/models lists all configured models
    let m = get_req(gw.port, "/v1/models", &[]).await;
    assert_eq!(m.status, 200);
    let body = m.json();
    assert_eq!(body["object"], "list");
    let mut ids: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["id"].as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["alpha", "beta", "broken", "huge"]);

    // 3. Unknown model -> 404
    let r = chat(gw.port, "nonexistent", "hi", Value::Null, &[]).await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["code"], "model_not_found");

    // 4. Bad JSON -> 400
    let r = http_req(
        gw.port,
        "POST",
        "/v1/chat/completions",
        &[("Content-Type", "application/json")],
        b"{not valid json",
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], "invalid_request");

    // 5. Too large for any slot -> 413
    let r = chat(gw.port, "huge", "hi", Value::Null, &[]).await;
    assert_eq!(r.status, 413);
    assert_eq!(r.json()["error"]["code"], "model_too_large");

    // 6. Load failure -> 502
    let r = chat(gw.port, "broken", "hi", Value::Null, &[]).await;
    assert_eq!(r.status, 502);
    assert_eq!(r.json()["error"]["code"], "backend_error");
}

#[tokio::test]
async fn proxy_chat_stream_and_admin_load_unload() {
    let (_fake, gw) = start_harness("proxy").await;

    // Buffered chat + X-LOCAILITY-Slot header
    let r = chat(gw.port, "alpha", "hello world", Value::Null, &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("x-locaility-slot"), Some("slot1"));
    assert_eq!(
        r.json()["choices"][0]["message"]["content"],
        "echo: hello world"
    );

    // Stream passthrough
    let r = chat(gw.port, "alpha", "stream me", json!({"stream": true}), &[]).await;
    assert_eq!(r.status, 200);
    assert!(r
        .header("content-type")
        .unwrap_or("")
        .contains("text/event-stream"));
    let text = r.text();
    assert!(text.contains("hi "), "missing chunk 1: {text}");
    assert!(text.contains("there"), "missing chunk 2: {text}");
    assert!(text.contains("[DONE]"), "missing [DONE]: {text}");

    // Admin load + unload
    let load = post_json(gw.port, "/admin/load", &json!({"model": "beta"}), &[]).await;
    assert_eq!(load.status, 200);
    assert_eq!(load.json()["name"], "slot1");
    let slots = get_req(gw.port, "/admin/slots", &[]).await.json();
    assert_eq!(slots["slots"][0]["model"], "beta");
    assert_eq!(slots["slots"][0]["state"], "ready");

    let unload = post_json(gw.port, "/admin/unload", &json!({"slot": "slot1"}), &[]).await;
    assert_eq!(unload.status, 200);
    let slots = get_req(gw.port, "/admin/slots", &[]).await.json();
    assert!(slots["slots"][0]["model"].is_null());
    assert_eq!(slots["slots"][0]["state"], "empty");
}

#[tokio::test]
async fn health_running_and_queued_and_fifo_under_cap_one() {
    let (fake, gw) = start_harness("fifo").await;
    let port = gw.port;

    // Warm alpha first so load delay does not skew arrival order.
    assert_eq!(
        chat(port, "alpha", "warm", Value::Null, &[]).await.status,
        200
    );
    fake.clear_calls();

    // First request holds the slot for 800ms.
    let t1 =
        tokio::spawn(async move { chat(port, "alpha", "bodygap:800", Value::Null, &[]).await });
    assert!(
        wait_for_health(port, 1, 0).await,
        "first request never active"
    );

    // Enqueue 2nd and 3rd requests sequentially so FIFO order is deterministic.
    let t2 = tokio::spawn(async move { chat(port, "alpha", "order-2", Value::Null, &[]).await });
    assert!(
        wait_for_health(port, 1, 1).await,
        "second request never queued"
    );

    let t3 = tokio::spawn(async move { chat(port, "alpha", "order-3", Value::Null, &[]).await });
    assert!(
        wait_for_health(port, 1, 2).await,
        "third request never queued"
    );

    assert_eq!(t1.await.unwrap().status, 200);
    assert_eq!(t2.await.unwrap().status, 200);
    assert_eq!(t3.await.unwrap().status, 200);
    assert!(wait_for_health(port, 0, 0).await);

    let contents = fake.call_contents("alpha");
    assert_eq!(contents, vec!["bodygap:800", "order-2", "order-3"]);
}

#[tokio::test]
async fn swap_waits_for_idle() {
    let (fake, gw) = start_harness("swap").await;
    let port = gw.port;

    assert_eq!(
        chat(port, "alpha", "warm", Value::Null, &[]).await.status,
        200
    );
    fake.clear_calls();

    let t1 = tokio::spawn(async move { chat(port, "alpha", "sleep:500", Value::Null, &[]).await });
    assert!(wait_for_queue(port, "alpha", "in_flight", 1).await);

    let swap_start = Instant::now();
    let t2 = tokio::spawn(async move { chat(port, "beta", "after-alpha", Value::Null, &[]).await });

    let r1 = t1.await.unwrap();
    let r2 = t2.await.unwrap();
    assert_eq!(r1.status, 200);
    assert_eq!(r2.status, 200);
    assert!(
        swap_start.elapsed() >= Duration::from_millis(450),
        "beta should have waited for alpha to finish"
    );

    let calls = fake.snapshot_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].1, "alpha");
    assert_eq!(calls[1].1, "beta");
    assert!(calls[1].0 >= calls[0].0 + 400);
}

#[tokio::test]
async fn queue_full_429_and_queue_timeout_503() {
    let (_fake, gw) = start_harness("qcap").await;
    let port = gw.port;

    assert_eq!(
        chat(port, "alpha", "warm", Value::Null, &[]).await.status,
        200
    );

    // Block slot1 longer than queue_timeout_s (2s).
    let holder =
        tokio::spawn(async move { chat(port, "alpha", "sleep:2600", Value::Null, &[]).await });
    assert!(wait_for_queue(port, "alpha", "in_flight", 1).await);

    // Fill max_queue (3) waiters.
    let mut waiters = Vec::new();
    for i in 1..=3 {
        let msg = format!("waiter-{i}");
        waiters.push(tokio::spawn(async move {
            chat(port, "alpha", &msg, Value::Null, &[]).await
        }));
        assert!(wait_for_queue(port, "alpha", "waiting", i).await);
    }

    // 4th waiter exceeds max_queue -> immediate 429.
    let rejected = chat(port, "alpha", "overflow", Value::Null, &[]).await;
    assert_eq!(rejected.status, 429);
    assert_eq!(rejected.json()["error"]["code"], "queue_full");

    // Waiters should hit queue_timeout_s -> 503.
    let mut saw_503 = false;
    for w in waiters {
        let r = w.await.unwrap();
        if r.status == 503 {
            assert_eq!(r.json()["error"]["code"], "queue_timeout");
            saw_503 = true;
        }
    }
    assert!(saw_503, "expected at least one waiter to time out with 503");
    assert_eq!(holder.await.unwrap().status, 200);
}

#[tokio::test]
async fn reload_picks_up_new_model() {
    let (fake, gw) = start_harness("reload").await;
    assert_eq!(
        chat(gw.port, "gamma", "hi", Value::Null, &[]).await.status,
        404
    );

    let mut updated = base_config(&fake.url);
    updated["gateway"]["port"] = json!(gw.port);
    updated["models"]["gamma"] = json!({"memory_gib": 6, "url": fake.url});
    gw.write_config(&updated);

    let rel = post_json(gw.port, "/admin/reload", &json!({}), &[]).await;
    assert_eq!(rel.status, 200);

    let r = chat(gw.port, "gamma", "now works", Value::Null, &[]).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.json()["choices"][0]["message"]["content"],
        "echo: now works"
    );
}

#[tokio::test]
async fn usage_skip_and_cloud_record() {
    let (_fake, gw) = start_harness("usage").await;

    let r = chat(
        gw.port,
        "alpha",
        "count me",
        Value::Null,
        &[("X-LOCAILITY-Agent", "tester"), ("X-LOCAILITY-Tag", "unit")],
    )
    .await;
    assert_eq!(r.status, 200);

    let skip = post_json(
        gw.port,
        "/admin/usage/skip",
        &json!({
            "agent": "tester",
            "reason": "current-facts",
            "tag": "web",
            "note": "live lookup"
        }),
        &[],
    )
    .await;
    assert_eq!(skip.status, 201);

    let cloud = post_json(
        gw.port,
        "/admin/usage/cloud",
        &json!({
            "agent": "tester",
            "task_id": "cloud-task-1",
            "tokens_in": 120,
            "tokens_out": 45,
            "cached_tokens": 20
        }),
        &[],
    )
    .await;
    assert_eq!(cloud.status, 201);

    let report = get_req(gw.port, "/admin/usage?days=7", &[]).await;
    assert_eq!(report.status, 200);
    let data = report.json();
    assert!(
        data["local_requests"].as_u64().unwrap_or(0) >= 1,
        "usage report: {data}"
    );
    assert!(
        data["skipped"].as_u64().unwrap_or(0) >= 1,
        "usage report: {data}"
    );
    assert!(
        data["cloud_requests"].as_u64().unwrap_or(0) >= 1,
        "usage report: {data}"
    );

    // Confirm prompt/response text is never persisted to SQLite.
    let db =
        rusqlite::Connection::open(gw.state_dir.join("locaility.db")).expect("open locaility.db");
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM usage", [], |row| row.get(0))
        .expect("count usage");
    assert!(count >= 1);
    let cols: Vec<String> = {
        let mut stmt = db.prepare("PRAGMA table_info(usage)").unwrap();
        stmt.query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    };
    for forbidden in ["prompt", "response", "messages", "content"] {
        assert!(
            !cols.iter().any(|c| c == forbidden),
            "unexpected col {forbidden}"
        );
    }
}

#[tokio::test]
async fn anthropic_messages_and_openai_responses_buffered_and_stream() {
    let (_fake, gw) = start_harness("proto").await;

    // Anthropic /v1/messages buffered
    let r = post_json(
        gw.port,
        "/v1/messages",
        &json!({
            "model": "alpha",
            "max_tokens": 64,
            "system": "Be concise.",
            "messages": [{"role": "user", "content": "hello anthropic"}]
        }),
        &[("anthropic-version", "2023-06-01")],
    )
    .await;
    assert_eq!(r.status, 200);
    let body = r.json();
    assert_eq!(body["type"], "message");
    assert_eq!(body["role"], "assistant");
    assert_eq!(body["content"][0]["type"], "text");
    assert_eq!(body["content"][0]["text"], "echo: hello anthropic");
    assert_eq!(body["stop_reason"], "end_turn");

    // Anthropic /v1/messages stream
    let r = post_json(
        gw.port,
        "/v1/messages",
        &json!({
            "model": "alpha",
            "max_tokens": 64,
            "stream": true,
            "messages": [{"role": "user", "content": "stream anthropic"}]
        }),
        &[("anthropic-version", "2023-06-01")],
    )
    .await;
    assert_eq!(r.status, 200);
    let sse = r.text();
    assert!(sse.contains("event: message_start"), "{sse}");
    assert!(sse.contains("event: content_block_delta"), "{sse}");
    assert!(sse.contains("event: message_stop"), "{sse}");

    // OpenAI /v1/responses buffered
    let r = post_json(
        gw.port,
        "/v1/responses",
        &json!({
            "model": "alpha",
            "input": "hello responses"
        }),
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    let body = r.json();
    assert_eq!(body["object"], "response");
    assert_eq!(body["status"], "completed");
    assert_eq!(
        body["output"][0]["content"][0]["text"],
        "echo: hello responses"
    );

    // OpenAI /v1/responses stream
    let r = post_json(
        gw.port,
        "/v1/responses",
        &json!({
            "model": "alpha",
            "input": "stream responses",
            "stream": true
        }),
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    let sse = r.text();
    assert!(sse.contains("response.created"), "{sse}");
    assert!(sse.contains("response.output_text.delta"), "{sse}");
    assert!(sse.contains("response.completed"), "{sse}");
}

#[tokio::test]
async fn secret_guard_dashboard_and_thought_signature_sanitization() {
    let fake = FakeBackend::start().await;
    let mut cfg = base_config(&fake.url);
    cfg["gateway"]["secret_guard"] = json!("redact");
    let gw = GatewayProc::start("sec", cfg, &[]).await;

    // Fake secret pattern (redacted before forwarding upstream).
    let fake_key = ["sk", "-proj-", "AbCdEfGhIjKlMnOpQrStUvWxYz1234567890"].concat();
    let r = chat(
        gw.port,
        "alpha",
        &format!("use key {fake_key} now"),
        Value::Null,
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    let sent = fake.snapshot_bodies();
    let forwarded = serde_json::to_string(sent.last().unwrap()).unwrap();
    assert!(!forwarded.contains(&fake_key), "secret leaked upstream");
    assert!(forwarded.contains("REDACTED"), "expected redaction marker");

    // Dashboard HTML served cleanly.
    let dash = get_req(gw.port, "/dashboard", &[]).await;
    assert_eq!(dash.status, 200);
    assert!(dash
        .header("content-type")
        .unwrap_or("")
        .contains("text/html"));
    assert!(dash.text().to_lowercase().contains("locaility"));

    // Thought signature sanitization strips provider signature blobs by default.
    fake.clear_calls();
    let r = post_json(
        gw.port,
        "/v1/chat/completions",
        &json!({
            "model": "alpha",
            "messages": [
                {"role": "assistant", "content": "thinking", "thought_signature": "opaque-sig-123"},
                {"role": "user", "content": "next turn"}
            ]
        }),
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    let forwarded = serde_json::to_string(fake.snapshot_bodies().last().unwrap()).unwrap();
    assert!(
        !forwarded.contains("opaque-sig-123"),
        "thought_signature should be stripped by default"
    );

    // Block mode rejects secret with 400 without echoing secret bytes.
    let mut block_cfg = base_config(&fake.url);
    block_cfg["gateway"]["secret_guard"] = json!("block");
    block_cfg["gateway"]["sanitize_thought_signatures"] = json!(false);
    let gw2 = GatewayProc::start("sec-block", block_cfg, &[]).await;
    let blocked = chat(
        gw2.port,
        "alpha",
        &format!("leak {fake_key}"),
        Value::Null,
        &[],
    )
    .await;
    assert_eq!(blocked.status, 400);
    assert_eq!(blocked.json()["error"]["code"], "secret_detected");
    assert!(!blocked.text().contains(&fake_key));

    // Opt-out preserves thought_signature.
    fake.clear_calls();
    let r = post_json(
        gw2.port,
        "/v1/chat/completions",
        &json!({
            "model": "alpha",
            "messages": [
                {"role": "assistant", "content": "thinking", "thought_signature": "keep-sig-456"},
                {"role": "user", "content": "next turn"}
            ]
        }),
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    let forwarded = serde_json::to_string(fake.snapshot_bodies().last().unwrap()).unwrap();
    assert!(
        forwarded.contains("keep-sig-456"),
        "thought_signature should be kept when sanitize_thought_signatures=false"
    );
}

#[tokio::test]
async fn slot_uuids_priority_ordering_uuid_targeting_and_openapi_docs() {
    let fake = FakeBackend::start().await;
    let cfg = json!({
        "runtime": "static",
        "gateway": {
            "idle_timeout_s": 0
        },
        "slots": [
            {"name": "custom-slot", "role": "general", "device": "gpu", "memory_gib": 16},
            {"name": "worker-gpu", "role": "general", "device": "gpu", "memory_gib": 16},
            {"name": "local-cpu", "role": "small", "device": "cpu", "memory_gib": 16},
            {"name": "local-gpu", "role": "general", "device": "gpu", "memory_gib": 16}
        ],
        "models": {
            "alpha": {"memory_gib": 6, "url": fake.url}
        }
    });
    let gw = GatewayProc::start("uuid-openapi", cfg, &[]).await;

    // 1. GET /openapi.json serves OpenAPI 3.1.0, GET /llms.txt (/LLM.txt) serves unified Markdown,
    //    and GET /docs redirects to /dashboard/api.
    let spec_resp = get_req(gw.port, "/openapi.json", &[]).await;
    assert_eq!(spec_resp.status, 200);
    let spec = spec_resp.json();
    assert_eq!(spec["openapi"], json!("3.1.0"));
    assert!(spec["paths"]["/llms.txt"]["get"].is_object());
    assert!(spec["paths"]["/admin/slots"]["get"].is_object());
    assert!(spec["paths"]["/v1/chat/completions"]["post"].is_object());

    for llm_path in ["/llms.txt", "/LLM.txt", "/llms-full.txt"] {
        let llms_resp = get_req(gw.port, llm_path, &[]).await;
        assert_eq!(llms_resp.status, 200);
        assert!(llms_resp
            .header("content-type")
            .unwrap_or("")
            .contains("text/plain"));
        let body_txt = String::from_utf8_lossy(&llms_resp.body);
        assert!(body_txt.starts_with("# LocAIlity Gateway HTTP API"));
        assert!(body_txt.contains("#### `POST /v1/chat/completions`"));
        assert!(body_txt.contains("#### `GET /admin/slots`"));
        assert!(body_txt.contains("X-LOCAILITY-Slot-UUID"));
    }

    let docs_redir = get_req(gw.port, "/docs", &[]).await;
    assert_eq!(docs_redir.status, 307);
    assert_eq!(docs_redir.header("location"), Some("/dashboard/api"));

    let api_spa = get_req(gw.port, "/dashboard/api", &[]).await;
    assert_eq!(api_spa.status, 200);
    assert!(api_spa
        .header("content-type")
        .unwrap_or("")
        .contains("text/html"));

    // 2. GET /admin/slots returns priority-sorted slots (local-* -> worker-* -> custom) with UUIDs.
    let slots_resp = get_req(gw.port, "/admin/slots", &[]).await;
    assert_eq!(slots_resp.status, 200);
    let slots = slots_resp.json()["slots"].as_array().cloned().unwrap();
    let ordered_names: Vec<&str> = slots.iter().map(|s| s["name"].as_str().unwrap()).collect();
    assert_eq!(
        ordered_names,
        vec!["local-gpu", "local-cpu", "worker-gpu", "custom-slot"]
    );
    let worker_uuid = slots[2]["uuid"].as_str().unwrap().to_string();
    assert_eq!(worker_uuid.len(), 36);

    // 3. POST /admin/load and /v1/chat/completions accept slot UUID (and 8-char prefix) and stamp UUID headers.
    let short_prefix = &worker_uuid[..8];
    let loaded = post_json(
        gw.port,
        "/admin/load",
        &json!({"model": "alpha", "slot": short_prefix}),
        &[],
    )
    .await;
    assert_eq!(loaded.status, 200);
    assert_eq!(loaded.json()["name"], json!("worker-gpu"));

    let chat_resp = chat(
        gw.port,
        "alpha",
        "uuid route test",
        Value::Null,
        &[
            ("X-LOCAILITY-Slot", &worker_uuid),
            ("X-LOCAILITY-Pin-Mode", "strict"),
        ],
    )
    .await;
    assert_eq!(chat_resp.status, 200);
    assert_eq!(chat_resp.header("x-locaility-slot"), Some("worker-gpu"));
    assert_eq!(
        chat_resp.header("x-locaility-slot-uuid"),
        Some(worker_uuid.as_str())
    );
    assert!(chat_resp
        .header("x-locaility-node-uuid")
        .is_some_and(|u| u.len() == 36));

    let unloaded = post_json(gw.port, "/admin/unload", &json!({"slot": worker_uuid}), &[]).await;
    assert_eq!(unloaded.status, 200);
}
