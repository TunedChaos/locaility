// gateway/tests/queue_cancel.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Black-box integration tests for issues #45 (crash-durable QueueStore +
//! Upcoming/Interrupted live view) and #46 (non-retryable queued prompt
//! cancellation across OpenAI, Anthropic, and Responses protocols).

mod common;

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::routing::post;
use axum::Json;
use common::{free_port, get_req, post_json, FakeBackend, GatewayProc, TempDir};
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

fn single_slot_config(fake_url: &str) -> Value {
    json!({
        "runtime": "static",
        "gateway": {
            "queue_timeout_s": 10,
            "max_queue": 16,
            "secret_guard": "redact",
        },
        "queue_store": {
            "persist_queued_prompts": true,
            "backend": "sqlite",
        },
        "slots": [{
            "name": "slot1",
            "role": "general",
            "memory_gib": 10,
            "max_concurrency": 1,
            "tensor_parallel_size": 1,
        }],
        "models": {
            "alpha": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 0},
        }
    })
}

async fn wait_upcoming_count(port: u16, want: usize) -> Value {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        let data = get_req(port, "/admin/live", &[]).await.json();
        if data["upcoming"].as_array().map(Vec::len) == Some(want) {
            return data;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    get_req(port, "/admin/live", &[]).await.json()
}

async fn wait_running_eq(port: u16, want: i64) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let data = get_req(port, "/health", &[]).await.json();
        if data["running"].as_i64() == Some(want) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

fn spawn_gateway_in_dir(
    state_dir: &Path,
    config_path: &Path,
    log_path: &Path,
    mut cfg: Value,
) -> (u16, Child) {
    let port = free_port();
    cfg["gateway"]["host"] = json!("127.0.0.1");
    cfg["gateway"]["port"] = json!(port);
    fs::write(config_path, serde_json::to_vec_pretty(&cfg).unwrap()).expect("write config");
    let out_file = fs::File::create(log_path).expect("create log");
    let err_file = out_file.try_clone().expect("clone log");
    let child = Command::new(env!("CARGO_BIN_EXE_locaility-gateway"))
        .args(["--config"])
        .arg(config_path)
        .args(["--state-dir"])
        .arg(state_dir)
        .env("LOCAILITY_STATE", state_dir)
        .env_remove("LOCAILITY_ADMIN_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file))
        .spawn()
        .expect("spawn gateway");
    (port, child)
}

async fn wait_gateway_ready(port: u16) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        if let Ok(mut s) = TcpStream::connect(format!("127.0.0.1:{port}")).await {
            let _ = s.shutdown().await;
            let resp = get_req(port, "/health", &[]).await;
            if resp.status == 200 {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    panic!("gateway on port {port} did not become healthy");
}

#[tokio::test]
async fn queue_store_redacts_secrets_cleans_disconnects_and_recovers_after_crash() {
    let fake = FakeBackend::start().await;
    fake.state
        .delay_ms
        .store(1500, std::sync::atomic::Ordering::SeqCst);

    let tmp = TempDir::new("queue-crash");
    let state_dir = tmp.path.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let cfg_path = tmp.path.join("config.json");
    let log1 = tmp.path.join("gw1.log");

    let (port1, mut child1) =
        spawn_gateway_in_dir(&state_dir, &cfg_path, &log1, single_slot_config(&fake.url));
    wait_gateway_ready(port1).await;

    // 1. Occupy slot1 with a slow running request.
    let h1 = tokio::spawn(async move {
        post_json(
            port1,
            "/v1/chat/completions",
            &json!({"model": "alpha", "messages": [{"role": "user", "content": "hold slot"}]}),
            &[],
        )
        .await
    });
    assert!(wait_running_eq(port1, 1).await, "slot1 should become busy");

    // 2. Enqueue a prompt containing a synthetic OpenAI-shaped secret and task metadata.
    let secret = ["sk", "-", "1234567890", "abcdefghijklmnop9999"].concat();
    let secret_for_req = secret.clone();
    let h2 = tokio::spawn(async move {
        post_json(
            port1,
            "/v1/chat/completions",
            &json!({
                "model": "alpha",
                "messages": [{"role": "user", "content": format!("deploy with key {secret_for_req}")}]
            }),
            &[
                ("X-LOCAILITY-Agent", "it-agent"),
                ("X-LOCAILITY-Task", "task-secret-q"),
                ("X-LOCAILITY-Task-Step", "2"),
                ("X-LOCAILITY-Task-Steps", "5"),
            ],
        )
        .await
    });

    let live = wait_upcoming_count(port1, 1).await;
    let up = live["upcoming"].as_array().expect("upcoming array");
    assert_eq!(up.len(), 1);
    assert_eq!(up[0]["model"], "alpha");
    assert_eq!(up[0]["position"], 1);
    assert_eq!(up[0]["agent"], "it-agent");
    assert_eq!(up[0]["task"], "task-secret-q");
    assert_eq!(up[0]["step"], 2);
    assert_eq!(up[0]["steps_declared"], 5);
    assert!(
        !up[0]["prompt"].as_str().unwrap_or("").contains(&secret),
        "raw secret must never be persisted to queue_store"
    );

    // Check queue.db exists with 0600 permissions on Unix.
    let db_path = state_dir.join("queue.db");
    assert!(db_path.exists(), "queue.db should exist");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "queue.db must be 0600, got {:o}", mode);
    }

    // 3. Send a third request and abruptly drop TCP while queued; RAII guard must clean it up.
    {
        let payload = serde_json::to_vec(&json!({
            "model": "alpha",
            "messages": [{"role": "user", "content": "disconnect while queued"}]
        }))
        .unwrap();
        let req = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{port1}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        let mut raw = TcpStream::connect(format!("127.0.0.1:{port1}"))
            .await
            .unwrap();
        raw.write_all(req.as_bytes()).await.unwrap();
        raw.write_all(&payload).await.unwrap();
        raw.flush().await.unwrap();
        let live2 = wait_upcoming_count(port1, 2).await;
        assert_eq!(live2["upcoming"].as_array().unwrap().len(), 2);
        drop(raw);
    }
    let live_after_drop = wait_upcoming_count(port1, 1).await;
    assert_eq!(
        live_after_drop["upcoming"].as_array().unwrap().len(),
        1,
        "disconnected queued request should be removed automatically"
    );

    // 4. Simulate abrupt gateway crash while h1 is running and h2 is queued.
    let _ = child1.kill();
    let _ = child1.wait();
    let _ = h1.await;
    let _ = h2.await;

    // 5. Restart a second gateway on the same state_dir; crashed rows become `interrupted`.
    let log2 = tmp.path.join("gw2.log");
    let (port2, mut child2) =
        spawn_gateway_in_dir(&state_dir, &cfg_path, &log2, single_slot_config(&fake.url));
    wait_gateway_ready(port2).await;

    let live_recovered = get_req(port2, "/admin/live", &[]).await.json();
    assert_eq!(
        live_recovered["upcoming"].as_array().map(Vec::len),
        Some(0),
        "restarted gateway has no live upcoming prompts"
    );
    let interrupted = live_recovered["interrupted"]
        .as_array()
        .expect("interrupted array");
    assert!(
        !interrupted.is_empty(),
        "crash-recovered prompts must appear under interrupted: {live_recovered}"
    );
    let rec_id = interrupted[0]["request_id"]
        .as_str()
        .expect("interrupted request_id")
        .to_string();

    // Dismiss one interrupted row and confirm 200 then 404 on repeat.
    let d1 = post_json(
        port2,
        &format!("/admin/queue/{rec_id}/dismiss"),
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(d1.status, 200, "dismiss body: {}", d1.text());
    assert_eq!(d1.json()["dismissed"], json!(true));
    let d2 = post_json(
        port2,
        &format!("/admin/queue/{rec_id}/dismiss"),
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(d2.status, 404);

    let _ = child2.kill();
    let _ = child2.wait();
}

async fn start_callback_sink() -> (u16, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = axum::Router::new()
        .route(
            "/cb",
            post(
                |State(s): State<Arc<Mutex<Vec<Value>>>>, Json(v): Json<Value>| async move {
                    s.lock().unwrap().push(v);
                    axum::http::StatusCode::OK
                },
            ),
        )
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, seen, handle)
}

#[tokio::test]
async fn cancel_queued_prompts_across_protocols_enforces_409_and_emits_events() {
    let fake = FakeBackend::start().await;
    fake.state
        .delay_ms
        .store(1200, std::sync::atomic::Ordering::SeqCst);
    let (cb_port, cb_seen, cb_handle) = start_callback_sink().await;

    let gw = GatewayProc::start("queue-cancel", single_slot_config(&fake.url), &[]).await;
    let port = gw.port;

    // 1. Occupy slot1 with request #1 (single-step task so slot releases on completion).
    let running_handle = tokio::spawn(async move {
        post_json(
            port,
            "/v1/chat/completions",
            &json!({"model": "alpha", "messages": [{"role": "user", "content": "running job"}]}),
            &[
                ("X-LOCAILITY-Task", "task-running"),
                ("X-LOCAILITY-Task-Step", "1"),
                ("X-LOCAILITY-Task-Steps", "1"),
            ],
        )
        .await
    });
    assert!(wait_running_eq(port, 1).await, "slot1 must be running");

    // 2. Queue 4 prompts: OpenAI, Anthropic, Responses, and an intact sibling.
    let cb_url = format!("http://127.0.0.1:{cb_port}/cb");
    let h_oai = tokio::spawn(async move {
        post_json(
            port,
            "/v1/chat/completions",
            &json!({"model": "alpha", "messages": [{"role": "user", "content": "cancel openai"}]}),
            &[
                ("X-LOCAILITY-Task", "task-cancel-oai"),
                ("X-LOCAILITY-Callback-Url", &cb_url),
            ],
        )
        .await
    });
    let h_anth = tokio::spawn(async move {
        post_json(
            port,
            "/v1/messages",
            &json!({
                "model": "alpha",
                "max_tokens": 32,
                "messages": [{"role": "user", "content": "cancel anthropic"}]
            }),
            &[("X-LOCAILITY-Task", "task-cancel-anth")],
        )
        .await
    });
    let h_resp = tokio::spawn(async move {
        post_json(
            port,
            "/v1/responses",
            &json!({"model": "alpha", "input": "cancel responses"}),
            &[("X-LOCAILITY-Task", "task-cancel-resp")],
        )
        .await
    });
    let h_sibling = tokio::spawn(async move {
        post_json(
            port,
            "/v1/chat/completions",
            &json!({"model": "alpha", "messages": [{"role": "user", "content": "keep sibling"}]}),
            &[("X-LOCAILITY-Task", "task-keep-sibling")],
        )
        .await
    });

    let live = wait_upcoming_count(port, 4).await;
    let up = live["upcoming"].as_array().expect("4 upcoming prompts");
    assert_eq!(up.len(), 4, "expected 4 upcoming entries: {live}");

    let find_id = |task: &str| -> String {
        up.iter()
            .find(|e| e["task"].as_str() == Some(task))
            .and_then(|e| e["request_id"].as_str())
            .unwrap_or_else(|| panic!("missing upcoming task {task}: {live}"))
            .to_string()
    };
    let oai_id = find_id("task-cancel-oai");
    let anth_id = find_id("task-cancel-anth");
    let resp_id = find_id("task-cancel-resp");

    // 3. Hard guard: cancelling the already-running request returns 409 prompt_already_running.
    let running_id: String = {
        let conn = Connection::open(gw.state_dir.join("queue.db")).expect("open queue.db");
        conn.query_row(
            "SELECT request_id FROM queue_entries WHERE status = 'running' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("running row in queue.db")
    };
    let conflict = post_json(
        port,
        &format!("/admin/queue/{running_id}/cancel"),
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(conflict.status, 409, "conflict body: {}", conflict.text());
    assert_eq!(conflict.json()["error"]["code"], "prompt_already_running");

    // Unknown request_id returns 404.
    let missing = post_json(port, "/admin/queue/nonexistent-id/cancel", &json!({}), &[]).await;
    assert_eq!(missing.status, 404);

    // 4. Cancel OpenAI, Anthropic, and Responses queued prompts; leave sibling intact.
    let c1 = post_json(
        port,
        &format!("/admin/queue/{oai_id}/cancel"),
        &json!({"reason": "wrong branch"}),
        &[],
    )
    .await;
    assert_eq!(c1.status, 200, "c1 body: {}", c1.text());
    assert_eq!(c1.json()["cancelled"], json!(true));

    let c2 = post_json(
        port,
        &format!("/admin/queue/{anth_id}/cancel"),
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(c2.status, 200, "c2 body: {}", c2.text());

    let c3 = post_json(
        port,
        &format!("/admin/queue/{resp_id}/cancel"),
        &json!({"reason": "superseded"}),
        &[],
    )
    .await;
    assert_eq!(c3.status, 200, "c3 body: {}", c3.text());

    // Verify 410 Gone responses and non-retryable headers across all 3 protocols.
    let r_oai = h_oai.await.unwrap();
    assert_eq!(r_oai.status, 410, "oai body: {}", r_oai.text());
    assert_eq!(r_oai.header("x-locaility-cancelled"), Some("true"));
    assert_eq!(r_oai.header("x-locaility-do-not-retry"), Some("true"));
    assert_eq!(
        r_oai.header("x-locaility-cancel-reason"),
        Some("wrong branch")
    );
    assert!(
        r_oai.header("retry-after").is_none(),
        "must not set Retry-After"
    );
    let j_oai = r_oai.json();
    assert_eq!(j_oai["error"]["code"], "prompt_cancelled_by_user");
    assert_eq!(j_oai["error"]["retryable"], json!(false));
    assert_eq!(j_oai["error"]["do_not_resubmit"], json!(true));
    assert_eq!(j_oai["error"]["cancel_reason"], "wrong branch");

    let r_anth = h_anth.await.unwrap();
    assert_eq!(r_anth.status, 410, "anth body: {}", r_anth.text());
    assert_eq!(r_anth.header("x-locaility-cancelled"), Some("true"));
    assert_eq!(r_anth.header("x-locaility-do-not-retry"), Some("true"));
    assert!(r_anth.header("retry-after").is_none());
    let j_anth = r_anth.json();
    assert_eq!(j_anth["type"], "error");
    assert_eq!(j_anth["error"]["type"], "cancelled_error");
    assert_eq!(j_anth["error"]["code"], "prompt_cancelled_by_user");
    assert_eq!(j_anth["error"]["retryable"], json!(false));
    assert_eq!(j_anth["error"]["do_not_resubmit"], json!(true));

    let r_resp = h_resp.await.unwrap();
    assert_eq!(r_resp.status, 410, "resp body: {}", r_resp.text());
    assert_eq!(r_resp.header("x-locaility-cancelled"), Some("true"));
    assert_eq!(r_resp.header("x-locaility-do-not-retry"), Some("true"));
    assert_eq!(
        r_resp.header("x-locaility-cancel-reason"),
        Some("superseded")
    );
    assert!(r_resp.header("retry-after").is_none());
    let j_resp = r_resp.json();
    assert_eq!(j_resp["error"]["code"], "prompt_cancelled_by_user");
    assert_eq!(j_resp["error"]["retryable"], json!(false));
    assert_eq!(j_resp["error"]["do_not_resubmit"], json!(true));

    // Running request and untouched sibling both complete 200 OK.
    let r_run = running_handle.await.unwrap();
    assert_eq!(
        r_run.status,
        200,
        "running job must finish cleanly: {}",
        r_run.text()
    );
    let r_sib = h_sibling.await.unwrap();
    assert_eq!(
        r_sib.status,
        200,
        "sibling queued job must finish cleanly: {}",
        r_sib.text()
    );

    // Verify task.cancelled event and `done` alias match.
    let ev1 = get_req(
        port,
        "/events/wait?types=task.cancelled&task_id=task-cancel-oai&immediate=true&timeout_s=2",
        &[],
    )
    .await
    .json();
    assert_eq!(
        ev1["matched"],
        json!(true),
        "missing task.cancelled event: {ev1}"
    );
    assert_eq!(ev1["event"]["type"], "task.cancelled");

    let ev2 = get_req(
        port,
        "/events/wait?types=done&task_id=task-cancel-anth&immediate=true&timeout_s=2",
        &[],
    )
    .await
    .json();
    assert_eq!(
        ev2["matched"],
        json!(true),
        "`done` alias should match task.cancelled: {ev2}"
    );
    assert_eq!(ev2["event"]["type"], "task.cancelled");

    // Verify X-LOCAILITY-Callback-Url received cancelled status with do_not_resubmit=true.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if !cb_seen.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let callbacks = cb_seen.lock().unwrap().clone();
    assert!(!callbacks.is_empty(), "expected callback POST on cancel");
    assert_eq!(callbacks[0]["status"], "cancelled");
    assert_eq!(callbacks[0]["do_not_resubmit"], json!(true));

    // After all requests finish, queue.db should have 0 rows left.
    let remaining: i64 = {
        let conn = Connection::open(gw.state_dir.join("queue.db")).expect("open queue.db");
        conn.query_row("SELECT COUNT(*) FROM queue_entries", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(
        remaining, 0,
        "queue.db should be empty after completion/cancellation"
    );

    cb_handle.abort();
}

#[tokio::test]
async fn interrupted_uuid_dedup_retrying_lock_forced_retry_and_batch_dismiss() {
    let fake = FakeBackend::start().await;
    fake.state
        .delay_ms
        .store(1200, std::sync::atomic::Ordering::SeqCst);

    let tmp = TempDir::new("queue-retry-e2e");
    let state_dir = tmp.path.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let cfg_path = tmp.path.join("config.json");
    let log1 = tmp.path.join("gw1.log");

    let (port1, mut child1) =
        spawn_gateway_in_dir(&state_dir, &cfg_path, &log1, single_slot_config(&fake.url));
    wait_gateway_ready(port1).await;

    // 1. Start two distinct prompts and kill gateway #1 mid-flight.
    let h1 = tokio::spawn(async move {
        post_json(
            port1,
            "/v1/chat/completions",
            &json!({"model": "alpha", "messages": [{"role": "user", "content": "classify printer ticket"}]}),
            &[],
        )
        .await
    });
    assert!(wait_running_eq(port1, 1).await);
    let h2 = tokio::spawn(async move {
        post_json(
            port1,
            "/v1/chat/completions",
            &json!({"model": "alpha", "messages": [{"role": "user", "content": "fix json escape"}]}),
            &[("X-LOCAILITY-Task", "bench-escape")],
        )
        .await
    });
    let _ = wait_upcoming_count(port1, 1).await;
    let _ = child1.kill();
    let _ = child1.wait();
    let _ = h1.await;
    let _ = h2.await;

    // 2. Restart gateway #2 (keep backend delayed at 600ms so we can observe `retrying`).
    fake.state
        .delay_ms
        .store(600, std::sync::atomic::Ordering::SeqCst);
    let log2 = tmp.path.join("gw2.log");
    let (port2, mut child2) =
        spawn_gateway_in_dir(&state_dir, &cfg_path, &log2, single_slot_config(&fake.url));
    wait_gateway_ready(port2).await;

    let live1 = get_req(port2, "/admin/live", &[]).await.json();
    let rows1 = live1["interrupted"].as_array().unwrap();
    assert_eq!(rows1.len(), 2, "expected 2 interrupted rows: {live1}");
    assert!(rows1
        .iter()
        .all(|r| r["retry_state"] == json!("incomplete")));

    let untracked_id = rows1
        .iter()
        .find(|r| r["task"].is_null())
        .and_then(|r| r["request_id"].as_str())
        .unwrap()
        .to_string();
    let task_row_id = rows1
        .iter()
        .find(|r| r["task"].as_str() == Some("bench-escape"))
        .and_then(|r| r["request_id"].as_str())
        .unwrap()
        .to_string();

    // 3. Trigger dashboard-forced Retry on untracked_id -> returns 202 and locks dismissal (409).
    let retry_resp = post_json(
        port2,
        &format!("/admin/queue/{untracked_id}/retry"),
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(retry_resp.status, 202, "retry body: {}", retry_resp.text());

    // Dismissal of the actively retrying entry must return 409 prompt_retrying.
    let blocked_dismiss = post_json(
        port2,
        &format!("/admin/queue/{untracked_id}/dismiss"),
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(blocked_dismiss.status, 409);
    assert_eq!(blocked_dismiss.json()["error"]["code"], "prompt_retrying");

    // Batch Dismiss All skips the retrying entry and dismisses only task_row_id!
    let batch_d1 = post_json(port2, "/admin/queue/dismiss", &json!({"all": true}), &[]).await;
    assert_eq!(batch_d1.status, 200);
    assert_eq!(batch_d1.json()["dismissed"], json!(1));
    assert_eq!(batch_d1.json()["skipped_retrying"], json!(1));
    assert_eq!(batch_d1.json()["request_ids"], json!([task_row_id]));

    // Wait for forced retry to complete and populate retry_output on the same single row.
    let start = Instant::now();
    let mut completed_row = None;
    while start.elapsed() < Duration::from_secs(6) {
        let snap = get_req(port2, "/admin/live", &[]).await.json();
        let arr = snap["interrupted"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "must stay deduplicated to 1 row: {snap}");
        if arr[0]["retry_state"] == json!("complete") {
            completed_row = Some(arr[0].clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let done = completed_row.expect("forced retry must reach complete state");
    assert_eq!(done["completed"], json!(true));
    assert_eq!(done["retry_count"], json!(1));
    assert!(
        !done["retry_output"].as_str().unwrap_or("").is_empty(),
        "forced retry must store non-empty retry_output: {done}"
    );

    // Final batch dismiss cleans up the completed row.
    let batch_d2 = post_json(
        port2,
        "/admin/queue/dismiss",
        &json!({"request_ids": [untracked_id]}),
        &[],
    )
    .await;
    assert_eq!(batch_d2.status, 200);
    assert_eq!(batch_d2.json()["dismissed"], json!(1));

    let _ = child2.kill();
    let _ = child2.wait();
}

#[tokio::test]
async fn forced_retry_model_override_salvages_prompt_onto_healthy_model() {
    let fake = FakeBackend::start().await;
    fake.state
        .delay_ms
        .store(900, std::sync::atomic::Ordering::SeqCst);
    let tmp = TempDir::new("queue-retry-model-override");
    let state_dir = tmp.path.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let cfg_path = tmp.path.join("config.json");

    let (p1, mut c1) = spawn_gateway_in_dir(
        &state_dir,
        &cfg_path,
        &tmp.path.join("gw1.log"),
        single_slot_config(&fake.url),
    );
    wait_gateway_ready(p1).await;
    let body = json!({"model": "alpha", "messages": [{"role": "user", "content": "salvage me"}]});
    let h = tokio::spawn(async move { post_json(p1, "/v1/chat/completions", &body, &[]).await });
    assert!(wait_running_eq(p1, 1).await);
    let (_k, _w, _j) = (c1.kill(), c1.wait(), h.await);

    fake.state
        .delay_ms
        .store(0, std::sync::atomic::Ordering::SeqCst);
    let mut cfg2 = single_slot_config(&fake.url);
    cfg2["models"]["alpha"]["url"] = json!("http://127.0.0.1:1");
    cfg2["models"]["beta"] = json!({"memory_gib": 8, "url": fake.url, "load_delay_ms": 0});
    let (p2, mut c2) = spawn_gateway_in_dir(&state_dir, &cfg_path, &tmp.path.join("gw2.log"), cfg2);
    wait_gateway_ready(p2).await;

    let live = get_req(p2, "/admin/live", &[]).await.json();
    let req_id = live["interrupted"][0]["request_id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("/admin/queue/{req_id}/retry");
    let r = post_json(p2, &path, &json!({"model": "beta"}), &[]).await;
    assert_eq!(r.status, 202, "override retry failed: {}", r.text());

    let start = Instant::now();
    let mut done = None;
    while start.elapsed() < Duration::from_secs(5) {
        let row = get_req(p2, "/admin/live", &[]).await.json()["interrupted"][0].clone();
        if row["retry_state"] == json!("complete") {
            done = Some(row);
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(done.expect("retry must complete")["model"], json!("beta"));
    let (_k2, _w2) = (c2.kill(), c2.wait());
}
