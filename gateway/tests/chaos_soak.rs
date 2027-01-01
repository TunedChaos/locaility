// gateway/tests/chaos_soak.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic black-box chaos and soak integration tests (v0.9.2):
//! 1. Queue saturation enforces 429 `queue_full` + `Retry-After` and recovers cleanly.
//! 2. Mid-stream TCP disconnect storm leaks zero slots, concurrency permits, or task holds.
//! 3. Rapid model swap thrash preserves per-model FIFO ordering and zero deadlocks.
//! 4. Abrupt kill + restart preserves and reconciles `queue.db` without auto-replay.
//! 5. Worker failover storm routes traffic cleanly to a healthy sibling node.

mod common;

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::routing::{get, post};
use axum::{Json, Router};
use common::{free_port, get_req, post_json, FakeBackend, GatewayProc, HttpResponse, TempDir};
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn chat_body(model: &str, content: &str) -> Value {
    json!({"model": model, "messages": [{"role": "user", "content": content}]})
}

async fn chat_req(port: u16, model: &str, content: &str, headers: &[(&str, &str)]) -> HttpResponse {
    post_json(
        port,
        "/v1/chat/completions",
        &chat_body(model, content),
        headers,
    )
    .await
}

fn single_slot_cfg(models: Value, max_queue: u64, queue_timeout_s: u64) -> Value {
    json!({
        "runtime": "static",
        "gateway": { "queue_timeout_s": queue_timeout_s, "max_queue": max_queue },
        "slots": [{
            "name": "slot1",
            "role": "general",
            "memory_gib": 10,
            "max_concurrency": 1,
            "tensor_parallel_size": 1,
        }],
        "models": models,
    })
}

async fn wait_health_eq(
    port: u16,
    running: Option<i64>,
    queued: Option<i64>,
    limit: Duration,
) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        let h = get_req(port, "/health", &[]).await.json();
        let r_ok = running.is_none_or(|w| h["running"].as_i64() == Some(w));
        let q_ok = queued.is_none_or(|w| h["queued"].as_i64() == Some(w));
        if r_ok && q_ok {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

async fn wait_upcoming_len(port: u16, want: usize, limit: Duration) -> Value {
    let start = Instant::now();
    while start.elapsed() < limit {
        let live = get_req(port, "/admin/live", &[]).await.json();
        if live["upcoming"].as_array().map(Vec::len) == Some(want) {
            return live;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    get_req(port, "/admin/live", &[]).await.json()
}

async fn wait_node_state(port: u16, checks: &[(&str, &str)], limit: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        let nodes = get_req(port, "/admin/nodes", &[]).await.json();
        let arr = nodes["nodes"].as_array().cloned().unwrap_or_default();
        if checks
            .iter()
            .all(|(name, st)| arr.iter().any(|n| n["name"] == *name && n["state"] == *st))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

async fn send_raw_chat(port: u16, body: &Value, extra_headers: &str) -> TcpStream {
    let payload = serde_json::to_vec(body).unwrap();
    let req = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\n\r\n",
        payload.len()
    );
    let mut s = TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .expect("connect raw chat");
    s.write_all(req.as_bytes()).await.unwrap();
    s.write_all(&payload).await.unwrap();
    s.flush().await.unwrap();
    s
}

fn spawn_gateway_on_state(
    state_dir: &Path,
    config_path: &Path,
    log_path: &Path,
    mut cfg: Value,
) -> (u16, Child) {
    let port = free_port();
    cfg["gateway"]["host"] = json!("127.0.0.1");
    cfg["gateway"]["port"] = json!(port);
    fs::write(config_path, serde_json::to_vec_pretty(&cfg).unwrap()).expect("write config");
    let out = fs::File::create(log_path).expect("create log");
    let err = out.try_clone().expect("clone log");
    let child = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"))
        .args(["--config"])
        .arg(config_path)
        .args(["--state-dir"])
        .arg(state_dir)
        .env("LOCAILITY_STATE", state_dir)
        .env("LOCAILITY_SKIP_RESERVE_CHECK", "1")
        .env_remove("LOCAILITY_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .spawn()
        .expect("spawn gateway");
    (port, child)
}

async fn wait_gateway_healthy(port: u16, log_path: &Path) {
    let start = Instant::now();
    let limit = if cfg!(windows) {
        Duration::from_secs(45)
    } else {
        Duration::from_secs(20)
    };
    while start.elapsed() < limit {
        if let Ok(Ok(mut s)) = tokio::time::timeout(
            Duration::from_millis(250),
            TcpStream::connect(format!("127.0.0.1:{port}")),
        )
        .await
        {
            let _ = s.shutdown().await;
            if get_req(port, "/health", &[]).await.status == 200 {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let log = fs::read_to_string(log_path).unwrap_or_default();
    panic!(
        "gateway on port {port} did not become healthy within {}s\nlog:\n{log}",
        limit.as_secs()
    );
}

async fn open_queue_count_with_retry(db_path: &Path) -> i64 {
    // Windows may hold SQLite file handles briefly after process termination.
    let start = Instant::now();
    loop {
        if let Ok(conn) = Connection::open(db_path) {
            if let Ok(n) = conn.query_row("SELECT COUNT(*) FROM queue_entries", [], |r| r.get(0)) {
                return n;
            }
        }
        assert!(
            start.elapsed() <= Duration::from_secs(5),
            "timed out opening {}",
            db_path.display()
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test]
async fn queue_saturation_enforces_429_and_recovers_cleanly() {
    let fake = FakeBackend::start().await;
    fake.state.delay_ms.store(220, Ordering::SeqCst);

    let cfg = single_slot_cfg(
        json!({"alpha": {"memory_gib": 8, "url": fake.url, "load_delay_ms": 0}}),
        6,
        15,
    );
    let gw = GatewayProc::start("chaos-sat", cfg, &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")]).await;
    let port = gw.port;

    // 1. Hold slot1 with one running request.
    let h_run =
        tokio::spawn(async move { chat_req(port, "alpha", "sleep:1500 holder", &[]).await });
    assert!(
        wait_health_eq(port, Some(1), None, Duration::from_secs(5)).await,
        "holder did not enter running state"
    );

    // 2. Fill all 6 queue slots deterministically.
    let queued_handles: Vec<_> = (0..6)
        .map(|i| tokio::spawn(async move { chat_req(port, "alpha", &format!("q-{i}"), &[]).await }))
        .collect();
    assert!(
        wait_health_eq(port, Some(1), Some(6), Duration::from_secs(5)).await,
        "queue did not saturate to max_queue=6: {}",
        get_req(port, "/health", &[]).await.text()
    );

    // 3. Fire 8 excess requests (well below OS TCP listen backlogs on Linux/macOS/Windows).
    let excess_handles: Vec<_> = (0..8)
        .map(|i| {
            tokio::spawn(
                async move { chat_req(port, "alpha", &format!("overflow-{i}"), &[]).await },
            )
        })
        .collect();
    for h in excess_handles {
        let resp = h.await.expect("excess join");
        assert_eq!(
            resp.status,
            429,
            "expected 429 queue_full, got {}",
            resp.text()
        );
        assert_eq!(resp.json()["error"]["code"], "queue_full");
        assert!(
            resp.header("retry-after").is_some(),
            "429 must include Retry-After"
        );
    }

    // 4. All admitted requests drain cleanly with 200 OK.
    assert_eq!(h_run.await.expect("holder join").status, 200);
    for h in queued_handles {
        let resp = h.await.expect("queued join");
        assert_eq!(resp.status, 200, "queued request failed: {}", resp.text());
    }
    assert!(
        wait_health_eq(port, Some(0), Some(0), Duration::from_secs(6)).await,
        "gateway did not settle to idle after saturation"
    );

    // 5. Follow-up request succeeds cleanly after recovery.
    let after = chat_req(port, "alpha", "post-recovery", &[]).await;
    assert_eq!(after.status, 200, "post-recovery failed: {}", after.text());
}

#[tokio::test]
async fn mid_stream_disconnect_storm_leaks_zero_slots_or_holds() {
    let fake = FakeBackend::start().await;
    fake.state.first_token_delay_ms.store(30, Ordering::SeqCst);

    let cfg = single_slot_cfg(
        json!({"alpha": {"memory_gib": 8, "url": fake.url, "load_delay_ms": 0}}),
        16,
        10,
    );
    let gw = GatewayProc::start("chaos-disc", cfg, &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")]).await;
    let port = gw.port;

    for wave in 0..6 {
        let stream_body = json!({
            "model": "alpha",
            "stream": true,
            "messages": [{"role": "user", "content": format!("chunkgap:120 disconnect wave {wave} with enough bytes to span chunks")}]
        });
        let hdrs = format!(
            "X-LOCAILITY-Task: disc-task-{wave}\r\nX-LOCAILITY-Task-Step: 1\r\nX-LOCAILITY-Task-Steps: 1\r\n"
        );
        let mut s_active = send_raw_chat(port, &stream_body, &hdrs).await;

        // Read headers + first stream bytes so we disconnect mid-stream.
        let mut buf = [0u8; 512];
        let _ = tokio::time::timeout(Duration::from_secs(3), s_active.read(&mut buf)).await;

        // Queue a second request behind the active stream, then disconnect both.
        let mut s_queued = send_raw_chat(
            port,
            &chat_body("alpha", &format!("queued-drop-{wave}")),
            "",
        )
        .await;
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Explicit shutdown + drop so Linux, macOS, and Windows all signal disconnect promptly.
        let _ = s_queued.shutdown().await;
        drop(s_queued);
        let _ = s_active.shutdown().await;
        drop(s_active);

        assert!(
            wait_health_eq(port, Some(0), Some(0), Duration::from_secs(8)).await,
            "wave {wave} leaked running or queued slot: {}",
            get_req(port, "/health", &[]).await.text()
        );
    }

    // Confirm zero leaked in_flight permits, zero task holds, and empty upcoming queue.
    let slots = get_req(port, "/admin/slots", &[]).await.json();
    for slot in slots["slots"].as_array().expect("slots array") {
        assert_eq!(
            slot["in_flight"].as_i64(),
            Some(0),
            "leaked in_flight: {slot}"
        );
    }
    let q = get_req(port, "/admin/queue", &[]).await.json();
    assert_eq!(
        q["holds"].as_array().map(Vec::len),
        Some(0),
        "leaked task holds: {q}"
    );
    let live = wait_upcoming_len(port, 0, Duration::from_secs(5)).await;
    assert_eq!(live["upcoming"].as_array().map(Vec::len), Some(0));
    assert!(
        fake.state.aborted_streams.load(Ordering::SeqCst) > 0,
        "fake backend should observe aborted upstream streams"
    );

    let ok = chat_req(port, "alpha", "after-disconnect-storm", &[]).await;
    assert_eq!(
        ok.status,
        200,
        "slot wedged after disconnect storm: {}",
        ok.text()
    );
}

#[tokio::test]
async fn rapid_model_swap_thrash_preserves_fifo_and_zero_deadlocks() {
    let fake = FakeBackend::start().await;
    fake.state.delay_ms.store(15, Ordering::SeqCst);

    let cfg = single_slot_cfg(
        json!({
            "alpha": {"memory_gib": 8, "url": fake.url, "load_delay_ms": 20},
            "beta": {"memory_gib": 8, "url": fake.url, "load_delay_ms": 20},
        }),
        32,
        20,
    );
    let gw = GatewayProc::start("chaos-swap", cfg, &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")]).await;
    let port = gw.port;

    // Phase A: Deterministic FIFO drain on alpha before swapping to beta.
    let h_a0 =
        tokio::spawn(async move { chat_req(port, "alpha", "sleep:2500 alpha-0", &[]).await });
    assert!(wait_health_eq(port, Some(1), None, Duration::from_secs(5)).await);

    let mut phase_a = vec![h_a0];
    let ordered = [
        ("alpha", "alpha-1"),
        ("alpha", "alpha-2"),
        ("beta", "beta-1"),
        ("beta", "beta-2"),
    ];
    for (idx, (model, tag)) in ordered.iter().enumerate() {
        let (m, t) = ((*model).to_string(), (*tag).to_string());
        phase_a.push(tokio::spawn(
            async move { chat_req(port, &m, &t, &[]).await },
        ));
        let live = wait_upcoming_len(port, idx + 1, Duration::from_secs(6)).await;
        assert_eq!(live["upcoming"].as_array().map(Vec::len), Some(idx + 1));
    }
    for h in phase_a {
        let resp = h.await.expect("phase a join");
        assert_eq!(resp.status, 200, "phase a failed: {}", resp.text());
    }

    assert_eq!(
        fake.call_contents("alpha"),
        vec!["sleep:2500 alpha-0", "alpha-1", "alpha-2"],
        "alpha FIFO violated"
    );
    assert_eq!(
        fake.call_contents("beta"),
        vec!["beta-1", "beta-2"],
        "beta FIFO violated"
    );

    let all_calls = fake.snapshot_calls();
    let last_alpha = all_calls
        .iter()
        .rposition(|(_, m, _)| m == "alpha")
        .expect("alpha");
    let first_beta = all_calls
        .iter()
        .position(|(_, m, _)| m == "beta")
        .expect("beta");
    assert!(
        last_alpha < first_beta,
        "alpha must drain before swap: {all_calls:?}"
    );

    // Phase B: Rapid alternating alpha/beta thrash across 4 concurrent waves.
    fake.clear_calls();
    for wave in 0..4 {
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let model = if (wave + i) % 2 == 0 { "alpha" } else { "beta" };
                let tag = format!("thrash-{wave}-{i}");
                tokio::spawn(async move { chat_req(port, model, &tag, &[]).await })
            })
            .collect();
        for h in handles {
            let resp = tokio::time::timeout(Duration::from_secs(15), h)
                .await
                .expect("swap thrash deadlocked")
                .expect("thrash join");
            assert_eq!(resp.status, 200, "thrash failed: {}", resp.text());
        }
    }
    assert!(wait_health_eq(port, Some(0), Some(0), Duration::from_secs(5)).await);
    assert_eq!(fake.snapshot_calls().len(), 16);
}

#[tokio::test]
async fn queue_db_crash_restart_preserves_and_reconciles_state() {
    let fake = FakeBackend::start().await;
    fake.state.delay_ms.store(1500, Ordering::SeqCst);

    let tmp = TempDir::new("chaos-crash");
    let state_dir = tmp.path.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let cfg_path = tmp.path.join("config.json");
    let log1 = tmp.path.join("gw1.log");

    let mut cfg = single_slot_cfg(
        json!({"alpha": {"memory_gib": 8, "url": fake.url, "load_delay_ms": 0}}),
        16,
        15,
    );
    cfg["gateway"]["secret_guard"] = json!("redact");
    cfg["queue_store"] = json!({"persist_queued_prompts": true, "backend": "sqlite"});

    let (port1, mut child1) = spawn_gateway_on_state(&state_dir, &cfg_path, &log1, cfg.clone());
    wait_gateway_healthy(port1, &log1).await;

    let h_run = tokio::spawn(async move {
        chat_req(
            port1,
            "alpha",
            "crash-running",
            &[("X-LOCAILITY-Task", "crash-run")],
        )
        .await
    });
    assert!(wait_health_eq(port1, Some(1), None, Duration::from_secs(5)).await);

    let q_handles: Vec<_> = (1..=3)
        .map(|i| {
            tokio::spawn(async move {
                let task = format!("crash-q{i}");
                chat_req(
                    port1,
                    "alpha",
                    &format!("crash-queued-{i}"),
                    &[("X-LOCAILITY-Task", &task)],
                )
                .await
            })
        })
        .collect();
    let live_before = wait_upcoming_len(port1, 3, Duration::from_secs(6)).await;
    assert_eq!(live_before["upcoming"].as_array().map(Vec::len), Some(3));

    // Abruptly terminate gateway #1 (simulating SIGKILL / TerminateProcess).
    let _ = child1.kill();
    let _ = child1.wait();
    let _ = h_run.await;
    for h in q_handles {
        let _ = h.await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Reset backend call log and speed up responses before starting gateway #2.
    fake.clear_calls();
    fake.state.delay_ms.store(0, Ordering::SeqCst);

    let log2 = tmp.path.join("gw2.log");
    let (port2, mut child2) = spawn_gateway_on_state(&state_dir, &cfg_path, &log2, cfg);
    wait_gateway_healthy(port2, &log2).await;

    let live_after = get_req(port2, "/admin/live", &[]).await.json();
    assert_eq!(live_after["upcoming"].as_array().map(Vec::len), Some(0));
    let interrupted = live_after["interrupted"]
        .as_array()
        .expect("interrupted array");
    assert!(
        interrupted.len() >= 3,
        "expected >= 3 crash-recovered interrupted rows, got: {live_after}"
    );
    assert!(
        fake.snapshot_calls().is_empty(),
        "restarted gateway must never auto-replay"
    );

    // Dismiss every recovered interrupted entry and verify queue.db reconciliation.
    for row in interrupted {
        let req_id = row["request_id"].as_str().expect("request_id");
        let resp = post_json(
            port2,
            &format!("/admin/queue/{req_id}/dismiss"),
            &json!({}),
            &[],
        )
        .await;
        assert_eq!(
            resp.status,
            200,
            "dismiss failed for {req_id}: {}",
            resp.text()
        );
    }
    let live_clean = get_req(port2, "/admin/live", &[]).await.json();
    assert_eq!(live_clean["interrupted"].as_array().map(Vec::len), Some(0));
    assert_eq!(
        open_queue_count_with_retry(&state_dir.join("queue.db")).await,
        0
    );

    // Persistent task holds survive restart too; release the crashed hold before normal inference.
    let q_after = get_req(port2, "/admin/queue", &[]).await.json();
    assert!(
        q_after["holds"]
            .as_array()
            .is_some_and(|h| h.iter().any(|row| row["task"] == "crash-run")),
        "expected crash-run task hold to survive restart: {q_after}"
    );
    let rel = post_json(port2, "/admin/tasks/crash-run/release", &json!({}), &[]).await;
    assert_eq!(rel.status, 200, "release crash-run failed: {}", rel.text());

    let ok = chat_req(port2, "alpha", "post-restart-ok", &[]).await;
    assert_eq!(
        ok.status,
        200,
        "post-restart inference failed: {}",
        ok.text()
    );

    let _ = child2.kill();
    let _ = child2.wait();
}

/// Minimal in-process worker control plane backed by a [`FakeBackend`] so the
/// real gateway binary exercises its HTTP node client, health probes, and failover.
struct FakeNode {
    base_url: String,
    tx: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl FakeNode {
    async fn start(backend_url: String) -> Self {
        let app = Router::new()
            .route("/health", get(|| async { Json(json!({"ok": true})) }))
            .route("/unload", post(|| async { Json(json!({"ok": true})) }))
            .route(
                "/load",
                post(move |Json(b): Json<Value>| {
                    let u = backend_url.clone();
                    async move {
                        let m = b["model"].as_str().unwrap_or("alpha");
                        let s = b["slot"].as_str().unwrap_or("slot1");
                        Json(json!({"url": u, "api_model": m, "model": m, "slot": s}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            tx: Some(tx),
            handle: Some(handle),
        }
    }

    async fn stop(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            h.abort();
            let _ = h.await;
        }
    }
}

impl Drop for FakeNode {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

#[tokio::test]
async fn worker_failover_storm_routes_to_healthy_sibling() {
    let fake_a = FakeBackend::start().await;
    let fake_b = FakeBackend::start().await;
    let worker_a = FakeNode::start(fake_a.url.clone()).await;
    let worker_b = FakeNode::start(fake_b.url.clone()).await;

    let gw = GatewayProc::start(
        "chaos-failover",
        json!({
            "runtime": "llamacpp",
            "gateway": {
                "queue_timeout_s": 15,
                "max_queue": 32,
                "node_health_interval_s": 0.4,
                "node_health_timeout_s": 0.5,
                "node_failure_threshold": 2,
            },
            "nodes": {
                "worker-a": { "url": worker_a.base_url, "allow_plaintext": true, "priority": 10, "weight": 1.0 },
                "worker-b": { "url": worker_b.base_url, "allow_plaintext": true, "priority": 0, "weight": 1.0 },
            },
            "slots": [
                { "name": "slot-a", "node": "worker-a", "role": "general", "memory_gib": 10, "max_concurrency": 2, "tensor_parallel_size": 1 },
                { "name": "slot-b", "node": "worker-b", "role": "general", "memory_gib": 10, "max_concurrency": 2, "tensor_parallel_size": 1 },
            ],
            "models": { "alpha": {"memory_gib": 8, "max_replicas": 1} }
        }),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    let port = gw.port;

    // 1. Pre-load alpha onto slot-a and confirm normal traffic serves through worker-a.
    let load = post_json(
        port,
        "/admin/load",
        &json!({"model": "alpha", "slot": "slot-a"}),
        &[],
    )
    .await;
    assert_eq!(load.status, 200, "load slot-a failed: {}", load.text());
    let warmup = chat_req(port, "alpha", "warmup-on-a", &[]).await;
    assert_eq!(warmup.status, 200, "warmup failed: {}", warmup.text());
    assert_eq!(warmup.header("x-locaility-slot"), Some("slot-a"));

    // 2. Kill worker-a AND drop fake_a so both backend sends and /health probes hit instant RST.
    worker_a.stop().await;
    drop(fake_a);
    tokio::time::sleep(Duration::from_millis(25)).await;

    // 3. Fire 8 concurrent requests; failover must route all traffic to slot-b.
    let handles: Vec<_> = (0..8)
        .map(|i| {
            tokio::spawn(async move { chat_req(port, "alpha", &format!("storm-{i}"), &[]).await })
        })
        .collect();
    let mut failover_headers = 0usize;
    for h in handles {
        let resp = tokio::time::timeout(Duration::from_secs(15), h)
            .await
            .expect("failover storm timed out")
            .expect("storm join");
        assert_eq!(resp.status, 200, "failover request failed: {}", resp.text());
        assert_eq!(resp.header("x-locaility-slot"), Some("slot-b"));
        if resp.header("x-locaility-failover") == Some("slot-a->slot-b") {
            failover_headers += 1;
        }
    }
    assert!(
        failover_headers >= 1,
        "expected X-LOCAILITY-Failover: slot-a->slot-b"
    );
    assert_eq!(
        fake_b.snapshot_calls().len(),
        8,
        "all 8 storm requests must hit worker-b"
    );

    // 4. Verify /admin/nodes reports worker-a down and worker-b healthy, and gateway is idle.
    assert!(
        wait_node_state(
            port,
            &[("worker-a", "down"), ("worker-b", "healthy")],
            Duration::from_secs(6)
        )
        .await,
        "expected worker-a down and worker-b healthy: {}",
        get_req(port, "/admin/nodes", &[]).await.text()
    );
    assert!(wait_health_eq(port, Some(0), Some(0), Duration::from_secs(5)).await);

    // 5. Drop worker-b too and verify fail-fast 503 node_unavailable once all nodes are down.
    worker_b.stop().await;
    drop(fake_b);
    assert!(wait_node_state(port, &[("worker-b", "down")], Duration::from_secs(6)).await);
    let all_down = chat_req(port, "alpha", "all-workers-down", &[]).await;
    assert_eq!(
        all_down.status,
        503,
        "expected 503 node_unavailable, got {}",
        all_down.text()
    );
    assert_eq!(all_down.json()["error"]["code"], "node_unavailable");
}
