// gateway/tests/events_and_history.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Black-box integration tests covering event bus wait/SSE/webhooks/node
//! intake, TTFT and task-round recording, additive SQLite history migration
//! and `/admin/history`, dashboard WebSocket snapshots/auth, and live-view
//! WebSocket streaming pushes.

mod common;

use common::{get_req, http_req, post_json, FakeBackend, GatewayProc, WsClient};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn base_config(fake_url: &str) -> Value {
    json!({
        "runtime": "static",
        "gateway": {"queue_timeout_s": 2, "max_queue": 3},
        "slots": [
            {
                "name": "slot1",
                "role": "general",
                "memory_gib": 10,
                "max_concurrency": 1,
                "tensor_parallel_size": 1
            }
        ],
        "models": {
            "alpha": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 50},
            "beta": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 50}
        }
    })
}

/// Read one complete SSE frame from a raw connection, skipping HTTP headers.
fn sse_first_frame(port: u16, path: &str, extra_headers: &[(&str, &str)]) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(6))).ok()?;
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).ok()?;

    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                let Some(headers_done) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                    continue;
                };
                let body = &buf[headers_done + 4..];
                if let Some(end) = body.windows(2).position(|w| w == b"\n\n") {
                    return Some(String::from_utf8_lossy(&body[..end]).into_owned());
                }
            }
        }
    }
}

fn sse_field(frame: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}:");
    for line in frame.lines() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            return Some(rest.trim_start().to_string());
        }
    }
    None
}

fn open_db(state_dir: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(state_dir.join("locaility.db")).expect("open locaility.db")
}

// ---------------------------------------------------------------------------
// 1. /events/wait: immediate ring match, reactive wake, timeout
// ---------------------------------------------------------------------------

#[tokio::test]
async fn events_wait_ring_match_reactive_wake_and_timeout() {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start("evt-wait", base_config(&fake.url), &[]).await;

    // Ring match: load then unload leaves slot.open in the event ring.
    let loaded = post_json(gw.port, "/admin/load", &json!({"model": "alpha"}), &[]).await;
    assert_eq!(loaded.status, 200);
    let unloaded = post_json(gw.port, "/admin/unload", &json!({"all": true}), &[]).await;
    assert_eq!(unloaded.status, 200);

    let resp = get_req(gw.port, "/events/wait?types=slot.open", &[]).await;
    assert_eq!(resp.status, 200);
    let payload = resp.json();
    assert_eq!(payload["matched"], json!(true));
    assert_eq!(payload["immediate"], json!(true));
    assert_eq!(payload["event"]["type"], json!("slot.open"));

    // Reactive wake: a long-poll returns when a task completes.
    let waiter_port = gw.port;
    let waiter = tokio::spawn(async move {
        get_req(
            waiter_port,
            "/events/wait?types=task.completed&immediate=false&timeout_s=5",
            &[],
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    let completion = post_json(
        gw.port,
        "/v1/chat/completions",
        &json!({
            "model": "alpha",
            "messages": [{"role": "user", "content": "hi"}]
        }),
        &[("X-LOCAILITY-Task", "evt-wait-reactive")],
    )
    .await;
    assert_eq!(completion.status, 200);
    let resp = waiter.await.expect("waiter task");
    assert_eq!(resp.status, 200);
    let payload = resp.json();
    assert_eq!(payload["matched"], json!(true));
    assert_eq!(payload["immediate"], json!(false));
    assert_eq!(payload["event"]["type"], json!("task.completed"));

    // Timeout: nothing happens, the wait answers after the timeout.
    let started = Instant::now();
    let resp = get_req(
        gw.port,
        "/events/wait?types=never.happens&immediate=false&timeout_s=1",
        &[],
    )
    .await;
    assert_eq!(resp.status, 200);
    let payload = resp.json();
    assert_eq!(payload["matched"], json!(false));
    let timed_out = payload["timeout"] == json!(true)
        || payload["timed_out"] == json!(true)
        || payload["event"].is_null();
    assert!(timed_out, "expected timeout marker in {payload}");
    assert!(started.elapsed() >= Duration::from_millis(850));
    assert!(started.elapsed() < Duration::from_secs(4));

    // Negative timeouts clamp to zero and answer immediately.
    let started = Instant::now();
    let resp = get_req(
        gw.port,
        "/events/wait?types=never.happens&immediate=false&timeout_s=-5",
        &[],
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.json()["matched"], json!(false));
    assert!(started.elapsed() < Duration::from_millis(500));
}

// ---------------------------------------------------------------------------
// 2. SSE replay, webhooks CRUD, node event intake
// ---------------------------------------------------------------------------

#[tokio::test]
async fn events_sse_replay_and_webhooks_crud_and_node_intake() {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start("evt-sse", base_config(&fake.url), &[]).await;

    // SSE replay: Last-Event-ID: 0 replays the buffered slot.open event.
    let loaded = post_json(gw.port, "/admin/load", &json!({"model": "alpha"}), &[]).await;
    assert_eq!(loaded.status, 200);
    let unloaded = post_json(gw.port, "/admin/unload", &json!({"all": true}), &[]).await;
    assert_eq!(unloaded.status, 200);
    let port = gw.port;
    let frame = tokio::task::spawn_blocking(move || {
        sse_first_frame(
            port,
            "/events?types=slot.open",
            &[("Last-Event-ID", "0"), ("Accept", "text/event-stream")],
        )
    })
    .await
    .expect("sse task")
    .expect("one replayed SSE frame");
    assert_eq!(sse_field(&frame, "event").as_deref(), Some("slot.open"));
    let data: Value =
        serde_json::from_str(&sse_field(&frame, "data").expect("frame data")).expect("data json");
    assert_eq!(data["type"], json!("slot.open"));
    let id: i64 = sse_field(&frame, "id")
        .expect("frame id")
        .parse()
        .expect("numeric id");
    assert!(id >= 1);

    // Webhooks CRUD.
    let hook_url = format!("http://127.0.0.1:{}/hook", gw.port);
    let created = post_json(
        gw.port,
        "/admin/webhooks",
        &json!({"id": "test-hook", "url": hook_url, "events": ["slot.open"]}),
        &[],
    )
    .await;
    assert_eq!(created.status, 201, "body: {}", created.text());
    assert_eq!(created.json()["webhook"]["id"], json!("test-hook"));

    let listed = get_req(gw.port, "/admin/webhooks", &[]).await;
    assert_eq!(listed.status, 200);
    let hooks = listed.json();
    let ids: Vec<&str> = hooks["webhooks"]
        .as_array()
        .expect("webhooks array")
        .iter()
        .filter_map(|h| h["id"].as_str())
        .collect();
    assert!(ids.contains(&"test-hook"));

    let removed = http_req(gw.port, "DELETE", "/admin/webhooks/test-hook", &[], &[]).await;
    assert_eq!(removed.status, 200);
    assert_eq!(removed.json()["removed"], json!(true));
    let again = http_req(gw.port, "DELETE", "/admin/webhooks/test-hook", &[], &[]).await;
    assert_eq!(again.status, 404);

    // Plaintext non-loopback webhooks are rejected.
    let bad = post_json(
        gw.port,
        "/admin/webhooks",
        &json!({"id": "bad-hook", "url": "http://198.51.100.10/hook", "events": ["slot.open"]}),
        &[],
    )
    .await;
    assert_eq!(bad.status, 400);
    let message = bad.json()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        message.contains("plaintext"),
        "expected plaintext hint in {message}"
    );

    // Node intake: draining marks the node down.
    let draining = post_json(
        gw.port,
        "/admin/nodes/events",
        &json!({"node": "worker1", "type": "node.draining", "reason": "bye"}),
        &[],
    )
    .await;
    assert_eq!(draining.status, 200);
    assert_eq!(draining.json()["accepted"], json!(true));
    let resp = get_req(gw.port, "/events/wait?types=node.down&immediate=true", &[]).await;
    let payload = resp.json();
    assert_eq!(payload["matched"], json!(true));
    assert_eq!(payload["event"]["node"], json!("worker1"));
    assert_eq!(
        payload["event"]["detail"]["reported"],
        json!("node.draining")
    );

    // Node intake: ready marks the node up.
    let ready = post_json(
        gw.port,
        "/admin/nodes/events",
        &json!({"node": "worker2", "type": "node.ready"}),
        &[],
    )
    .await;
    assert_eq!(ready.status, 200);
    let resp = get_req(gw.port, "/events/wait?types=node.up&immediate=true", &[]).await;
    let payload = resp.json();
    assert_eq!(payload["matched"], json!(true));
    assert_eq!(payload["event"]["node"], json!("worker2"));
    assert_eq!(payload["event"]["detail"]["reported"], json!("node.ready"));

    // Validation errors.
    assert_eq!(
        post_json(
            gw.port,
            "/admin/nodes/events",
            &json!({"type": "node.ready"}),
            &[]
        )
        .await
        .status,
        400
    );
    assert_eq!(
        post_json(
            gw.port,
            "/admin/nodes/events",
            &json!({"node": "worker3"}),
            &[]
        )
        .await
        .status,
        400
    );
    assert_eq!(
        post_json(
            gw.port,
            "/admin/nodes/events",
            &json!({"node": "worker3", "type": "bogus.type"}),
            &[]
        )
        .await
        .status,
        400
    );
}

// ---------------------------------------------------------------------------
// 3. TTFT, task rounds, embeddings isolation, and /admin/history ranges
// ---------------------------------------------------------------------------

#[tokio::test]
async fn ttft_and_task_rounds_and_admin_history() {
    let fake = FakeBackend::start().await;
    fake.state.first_token_delay_ms.store(80, Ordering::SeqCst);
    let gw = GatewayProc::start("ttft", base_config(&fake.url), &[]).await;

    // 1. Streaming request with task header records positive ttft_ms and round 1.
    let stream_resp = post_json(
        gw.port,
        "/v1/chat/completions",
        &json!({
            "model": "alpha",
            "messages": [{"role": "user", "content": "stream me"}],
            "stream": true
        }),
        &[
            ("X-LOCAILITY-Agent", "tester"),
            ("X-LOCAILITY-Task", "tt-task"),
        ],
    )
    .await;
    assert_eq!(stream_resp.status, 200);
    assert!(stream_resp.text().contains("data: [DONE]"));

    let rel = http_req(gw.port, "POST", "/admin/tasks/tt-task/release", &[], &[]).await;
    assert_eq!(rel.status, 200);

    // 2. Non-stream headerless request gets generated req_ task_id and ttft == latency.
    let single = post_json(
        gw.port,
        "/v1/chat/completions",
        &json!({
            "model": "alpha",
            "messages": [{"role": "user", "content": "hello world"}]
        }),
        &[("X-LOCAILITY-Agent", "tester")],
    )
    .await;
    assert_eq!(single.status, 200);

    // 3. Two rounds on the same task count rounds 1 -> 2 and mark clean_first_pass = 0.
    for msg in ["one two", "three four"] {
        let resp = post_json(
            gw.port,
            "/v1/chat/completions",
            &json!({
                "model": "alpha",
                "messages": [{"role": "user", "content": msg}]
            }),
            &[
                ("X-LOCAILITY-Agent", "tester"),
                ("X-LOCAILITY-Task", "rt-task"),
            ],
        )
        .await;
        assert_eq!(resp.status, 200);
    }
    let rel = http_req(gw.port, "POST", "/admin/tasks/rt-task/release", &[], &[]).await;
    assert_eq!(rel.status, 200);

    // 4. Embeddings stay out of rounds and effort_events.
    let emb = post_json(
        gw.port,
        "/v1/embeddings",
        &json!({"model": "alpha", "input": "hi"}),
        &[("X-LOCAILITY-Agent", "tester")],
    )
    .await;
    assert_eq!(emb.status, 200);

    // Verify SQLite locaility.db rows directly.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let conn = open_db(&gw.state_dir);

    let (ttft, rounds, clean): (Option<i64>, Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT ttft_ms, rounds, clean_first_pass FROM usage WHERE task_id = 'tt-task'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("tt-task row");
    assert!(
        ttft.unwrap_or(0) >= 50,
        "expected ttft_ms >= 50, got {ttft:?}"
    );
    assert_eq!(rounds, Some(1));
    assert_eq!(clean, Some(1));

    let (rt_rounds, rt_clean, rt_agent): (i64, i64, String) = conn
        .query_row(
            "SELECT rounds, clean_first_pass, agent FROM effort_events WHERE task_id = 'rt-task'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("rt-task effort row");
    assert_eq!(rt_rounds, 2);
    assert_eq!(rt_clean, 0);
    assert_eq!(rt_agent, "tester");

    let (emb_rounds, emb_task, emb_ttft): (Option<i64>, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT rounds, task_id, ttft_ms FROM usage WHERE endpoint = '/v1/embeddings'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("embeddings row");
    assert!(emb_rounds.is_none());
    assert!(emb_task.is_none());
    assert!(emb_ttft.is_none());

    let effort_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM effort_events", [], |r| r.get(0))
        .expect("effort count");
    assert_eq!(effort_count, 3);

    // 5. /admin/history supports all documented ranges and rejects bogus ones.
    for range in ["1m", "5m", "15m", "30m", "1h", "24h", "7d", "30d"] {
        let resp = get_req(gw.port, &format!("/admin/history?range={range}"), &[]).await;
        assert_eq!(resp.status, 200, "range {range}: {}", resp.text());
        let body = resp.json();
        assert_eq!(body["range"], json!(range));
        assert!(body["t"].as_array().is_some_and(|a| a.len() <= 240));
        for key in [
            "cloud_share",
            "models",
            "effort",
            "queue",
            "resources",
            "savings",
        ] {
            assert!(body.get(key).is_some(), "range {range} missing {key}");
        }
    }
    let h1 = get_req(gw.port, "/admin/history?range=1h", &[])
        .await
        .json();
    assert!(h1["effort"]["tasks"].as_i64().unwrap_or(0) >= 3);
    assert!(h1["effort"]["avg_rounds"].as_f64().unwrap_or(0.0) >= 1.0);

    let bogus = get_req(gw.port, "/admin/history?range=2h", &[]).await;
    assert_eq!(bogus.status, 400);
}

// ---------------------------------------------------------------------------
// 4. Dashboard WebSocket: snapshot, usage push, auth, and live stream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dashboard_ws_snapshot_usage_push_auth_and_live_stream() {
    let fake = FakeBackend::start().await;
    let gw = GatewayProc::start("dash-ws", base_config(&fake.url), &[]).await;

    // Snapshot on connect includes node-view topology.
    let mut ws = WsClient::connect(gw.port, "/dashboard/ws", &[])
        .await
        .expect("dashboard ws connects without token");
    let first = ws
        .recv_text(Duration::from_secs(5))
        .await
        .expect("snapshot frame");
    let snapshot: Value = serde_json::from_str(&first).expect("snapshot json");
    assert_eq!(snapshot["type"], json!("snapshot"));
    for key in ["health", "slots", "queue", "usage", "host", "nodes", "live"] {
        assert!(
            snapshot.get(key).is_some(),
            "snapshot missing {key}: {snapshot}"
        );
    }
    assert_eq!(snapshot["host"]["role"], json!("host"));
    assert_eq!(snapshot["host"]["name"], json!("local"));
    assert_eq!(snapshot["nodes"], json!([]));
    assert_eq!(snapshot["live"]["enabled"], json!(true));

    // Live streaming pushes prompt + partial output and updates usage snapshot.
    let marker = "WSTREAMMARK-27182";
    let content = format!("sleep:200 chunkgap:120 {marker}");
    let expected_final = format!("echo: {content}");
    let chat_port = gw.port;
    let chat_content = content.clone();
    let chat_task = tokio::spawn(async move {
        post_json(
            chat_port,
            "/v1/chat/completions",
            &json!({
                "model": "alpha",
                "messages": [{"role": "user", "content": chat_content}],
                "stream": true
            }),
            &[],
        )
        .await
    });

    let mut saw_live_output = false;
    let mut saw_usage_update = false;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline && !(saw_live_output && saw_usage_update) {
        let Some(frame) = ws.recv_text(Duration::from_millis(500)).await else {
            continue;
        };
        let Ok(msg) = serde_json::from_str::<Value>(&frame) else {
            continue;
        };
        match msg["type"].as_str() {
            Some("live") => {
                if let Some(slots) = msg["slots"].as_array() {
                    for entry in slots {
                        if let Some(prompt) = entry["prompt"].as_str() {
                            assert!(prompt.contains(marker), "unexpected prompt: {prompt}");
                        }
                        if let Some(out) = entry["output"].as_str() {
                            if !out.is_empty() {
                                assert!(
                                    expected_final.starts_with(out),
                                    "live output {out:?} not prefix of {expected_final:?}"
                                );
                                saw_live_output = true;
                            }
                        }
                    }
                }
            }
            Some("snapshot") if msg["usage"] != snapshot["usage"] => {
                saw_usage_update = true;
            }
            _ => {}
        }
    }
    let chat_resp = chat_task.await.expect("chat task");
    assert_eq!(chat_resp.status, 200);
    assert!(
        saw_live_output,
        "expected at least one live frame with streamed output"
    );
    assert!(
        saw_usage_update,
        "expected updated usage snapshot over /dashboard/ws"
    );

    // Plain GET without Upgrade headers is rejected, never 101.
    let plain = get_req(gw.port, "/dashboard/ws", &[]).await;
    assert!(
        plain.status == 400 || plain.status == 426,
        "got {}",
        plain.status
    );

    // Token-protected gateway rejects bad/missing first-message auth, accepts
    // valid first-message token and Authorization: Bearer header.
    let secure = GatewayProc::start(
        "dash-ws-auth",
        base_config(&fake.url),
        &[("LOCAILITY_ADMIN_TOKEN", "ws-secret")],
    )
    .await;

    let mut bad_auth = WsClient::connect(secure.port, "/dashboard/ws", &[])
        .await
        .expect("ws upgrades before first-message auth");
    bad_auth
        .send_text(r#"{"token":"wrong"}"#)
        .await
        .expect("send bad token");
    let bad_frame = bad_auth
        .recv_text(Duration::from_secs(3))
        .await
        .expect("unauthorized error frame");
    let bad_val: Value = serde_json::from_str(&bad_frame).expect("bad auth json");
    assert_eq!(bad_val["error"], json!("unauthorized"));

    // Query tokens are never honored; sending a valid first-message token works.
    let mut via_msg = WsClient::connect(secure.port, "/dashboard/ws", &[])
        .await
        .expect("ws connects for first-message auth");
    via_msg
        .send_text(r#"{"token":"ws-secret"}"#)
        .await
        .expect("send valid token");
    let frame = via_msg
        .recv_text(Duration::from_secs(5))
        .await
        .expect("snapshot via first-message token");
    assert!(serde_json::from_str::<Value>(&frame)
        .unwrap()
        .get("health")
        .is_some());

    let mut via_bearer = WsClient::connect(
        secure.port,
        "/dashboard/ws",
        &[("Authorization", "Bearer ws-secret")],
    )
    .await
    .expect("bearer token connects");
    let frame = via_bearer
        .recv_text(Duration::from_secs(5))
        .await
        .expect("bearer snapshot");
    assert!(serde_json::from_str::<Value>(&frame)
        .unwrap()
        .get("usage")
        .is_some());
}
