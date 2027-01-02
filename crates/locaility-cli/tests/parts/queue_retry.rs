// crates/locaility-cli/tests/parts/queue_retry.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Interrupted prompt UUID deduplication, retrying dismissal locks, forced
//! retry, batch dismiss, and model-override salvage integration tests.

use std::fs;
use std::time::{Duration, Instant};

use serde_json::json;

use super::{
    single_slot_config, spawn_gateway_in_dir, wait_gateway_ready, wait_running_eq,
    wait_upcoming_count,
};
use crate::common::{get_req, post_json, FakeBackend, TempDir};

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

    let retry_resp = post_json(
        port2,
        &format!("/admin/queue/{untracked_id}/retry"),
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(retry_resp.status, 202, "retry body: {}", retry_resp.text());

    let blocked_dismiss = post_json(
        port2,
        &format!("/admin/queue/{untracked_id}/dismiss"),
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(blocked_dismiss.status, 409);
    assert_eq!(blocked_dismiss.json()["error"]["code"], "prompt_retrying");

    let batch_d1 = post_json(port2, "/admin/queue/dismiss", &json!({"all": true}), &[]).await;
    assert_eq!(batch_d1.status, 200);
    assert_eq!(batch_d1.json()["dismissed"], json!(1));
    assert_eq!(batch_d1.json()["skipped_retrying"], json!(1));
    assert_eq!(batch_d1.json()["request_ids"], json!([task_row_id]));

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
