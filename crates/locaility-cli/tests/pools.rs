// crates/locaility-cli/tests/pools.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Black-box integration tests for heterogeneous virtual model pools (issue #78):
//! 1. `quality_first` overflow, `fastest`, `weighted` strategies, `/v1/models`
//!    advertising, `/admin/queue` summary, and `/admin/reload` hot-reload.
//! 2. Cross-node pool failover retrying once on a healthy secondary member.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{
    chat_req, get_req, post_json, preload_slot as preload, wait_running, FakeBackend, FakeNode,
    GatewayProc,
};
use serde_json::{json, Value};

fn pool_base_cfg(worker_a: &str, worker_b: &str, cap_b: u64, pools: Value, health_s: f64) -> Value {
    json!({
        "runtime": "llamacpp",
        "gateway": {
            "queue_timeout_s": 15,
            "max_queue": 32,
            "node_health_interval_s": health_s,
            "node_health_timeout_s": 0.5,
            "node_failure_threshold": 2,
            "load_balancing": { "mode": "adaptive", "min_samples": 1, "prefix_affinity": false }
        },
        "nodes": {
            "worker-a": { "url": worker_a, "allow_plaintext": true },
            "worker-b": { "url": worker_b, "allow_plaintext": true }
        },
        "slots": [
            { "name": "slot-a", "node": "worker-a", "role": "large", "memory_gib": 20, "max_concurrency": 1, "tensor_parallel_size": 1 },
            { "name": "slot-b", "node": "worker-b", "role": "small", "memory_gib": 10, "max_concurrency": cap_b, "tensor_parallel_size": 1 }
        ],
        "models": {
            "big": { "memory_gib": 16, "pin": "node:worker-a" },
            "fast": { "memory_gib": 6, "pin": "node:worker-b" }
        },
        "pools": pools
    })
}

#[tokio::test]
async fn virtual_model_pools_strategies_overflow_advertising_and_hot_reload() {
    let fake_big = FakeBackend::start().await;
    let fake_fast = FakeBackend::start().await;
    fake_big.state.delay_ms.store(220, Ordering::SeqCst);
    fake_big.state.completion_tokens.store(20, Ordering::SeqCst);
    fake_fast.state.delay_ms.store(15, Ordering::SeqCst);
    fake_fast
        .state
        .completion_tokens
        .store(300, Ordering::SeqCst);

    let worker_a = FakeNode::start(fake_big.url.clone(), 0).await;
    let worker_b = FakeNode::start(fake_fast.url.clone(), 0).await;

    let mut cfg = pool_base_cfg(
        &worker_a.base_url,
        &worker_b.base_url,
        2,
        json!({
            "pool:code": {
                "strategy": "quality_first",
                "models": ["big", "fast"],
                "overflow_wait_ms": 80,
                "advertise_in_models": true
            },
            "pool:hidden": {
                "strategy": "fastest",
                "models": ["big", "fast"],
                "advertise_in_models": false
            },
            "pool:split": {
                "strategy": "weighted",
                "models": ["big", "fast"],
                "weights": { "big": 1.0, "fast": 3.0 },
                "advertise_in_models": true
            }
        }),
        0.0,
    );

    let gw = GatewayProc::start(
        "lb-pools",
        cfg.clone(),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    let port = gw.port;

    preload(port, "big", "slot-a").await;
    preload(port, "fast", "slot-b").await;

    // 1. /v1/models advertises pool:code and pool:split, hides pool:hidden.
    let models = get_req(port, "/v1/models", &[]).await.json();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(
        ids.contains(&"pool:code"),
        "missing pool:code in /v1/models: {ids:?}"
    );
    assert!(
        ids.contains(&"pool:split"),
        "missing pool:split in /v1/models: {ids:?}"
    );
    assert!(
        !ids.contains(&"pool:hidden"),
        "pool:hidden must not be advertised: {ids:?}"
    );

    // Warm EWMA stats on both models.
    assert_eq!(chat_req(port, "big", "warm-big", &[]).await.status, 200);
    assert_eq!(chat_req(port, "fast", "warm-fast", &[]).await.status, 200);

    // 2. quality_first prefers primary `big` when idle.
    let r_idle = chat_req(port, "pool:code", "idle-code", &[]).await;
    assert_eq!(r_idle.status, 200);
    assert_eq!(r_idle.header("x-locaility-pool"), Some("pool:code"));
    assert_eq!(r_idle.header("x-locaility-resolved-model"), Some("big"));
    assert_ne!(r_idle.header("x-locaility-route"), Some("pool-overflow"));

    // 3. Saturate `big` so est_wait_ms > 80ms -> pool:code overflows cleanly to `fast`.
    let h_big = tokio::spawn(async move { chat_req(port, "big", "sleep:600 busy-big", &[]).await });
    assert!(wait_running(port, 1, Duration::from_secs(3)).await);

    let r_over = chat_req(port, "pool:code", "overflow-code", &[]).await;
    assert_eq!(r_over.status, 200);
    assert_eq!(r_over.header("x-locaility-pool"), Some("pool:code"));
    assert_eq!(r_over.header("x-locaility-resolved-model"), Some("fast"));
    assert_eq!(r_over.header("x-locaility-route"), Some("pool-overflow"));
    assert_eq!(h_big.await.unwrap().status, 200);

    // 4. fastest strategy picks `fast`.
    let r_fast = chat_req(port, "pool:hidden", "fastest-check", &[]).await;
    assert_eq!(r_fast.status, 200);
    assert_eq!(r_fast.header("x-locaility-pool"), Some("pool:hidden"));
    assert_eq!(r_fast.header("x-locaility-resolved-model"), Some("fast"));

    // 5. weighted strategy (1:3) distributes proportionally across 8 calls.
    let mut split_big = 0usize;
    let mut split_fast = 0usize;
    for i in 0..8 {
        let r = chat_req(port, "pool:split", &format!("split-{i}"), &[]).await;
        assert_eq!(r.status, 200);
        match r.header("x-locaility-resolved-model") {
            Some("big") => split_big += 1,
            Some("fast") => split_fast += 1,
            other => panic!("unexpected resolved model: {other:?}"),
        }
    }
    assert!(
        split_fast > split_big && split_big >= 1,
        "expected weighted split favoring fast (3:1), got big={split_big} fast={split_fast}"
    );

    // 6. /admin/queue includes load_balancing and pools status.
    let q = get_req(port, "/admin/queue", &[]).await.json();
    assert!(
        q["load_balancing"]["pool_overflows"].as_u64().unwrap_or(0) >= 1,
        "expected pool_overflows >= 1: {q}"
    );
    assert_eq!(q["pools"]["pool:code"]["strategy"], "quality_first");

    // 7. Hot-reload via POST /admin/reload updates load_balancing mode and adds a pool.
    cfg["gateway"]["port"] = json!(port);
    cfg["gateway"]["host"] = json!("127.0.0.1");
    cfg["gateway"]["load_balancing"]["mode"] = json!("weighted");
    cfg["pools"]["pool:reloaded"] = json!({
        "strategy": "fastest",
        "models": ["fast", "big"],
        "advertise_in_models": true
    });
    gw.write_config(&cfg);
    let rel = post_json(port, "/admin/reload", &json!({}), &[]).await;
    assert_eq!(rel.status, 200, "reload failed: {}", rel.text());

    let q2 = get_req(port, "/admin/queue", &[]).await.json();
    assert_eq!(q2["load_balancing"]["mode"], "weighted");
    assert!(q2["pools"]["pool:reloaded"].is_object());
    let models2 = get_req(port, "/v1/models", &[]).await.json();
    let ids2: Vec<&str> = models2["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(
        ids2.contains(&"pool:reloaded"),
        "reloaded pool missing: {ids2:?}"
    );
}

#[tokio::test]
async fn pool_failover_retries_once_on_secondary_member_when_primary_node_dies() {
    let fake_a = FakeBackend::start().await;
    let fake_b = FakeBackend::start().await;
    let worker_a = FakeNode::start(fake_a.url.clone(), 0).await;
    let worker_b = FakeNode::start(fake_b.url.clone(), 0).await;

    let gw = GatewayProc::start(
        "lb-pool-failover",
        pool_base_cfg(
            &worker_a.base_url,
            &worker_b.base_url,
            1,
            json!({
                "pool:code": {
                    "strategy": "quality_first",
                    "models": ["big", "fast"],
                    "overflow_wait_ms": 5000
                }
            }),
            0.4,
        ),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    let port = gw.port;

    preload(port, "big", "slot-a").await;
    preload(port, "fast", "slot-b").await;

    // Baseline request hits primary member `big` on `slot-a`.
    let base = chat_req(port, "pool:code", "baseline", &[]).await;
    assert_eq!(base.status, 200);
    assert_eq!(base.header("x-locaility-slot"), Some("slot-a"));
    assert_eq!(base.header("x-locaility-resolved-model"), Some("big"));

    // Kill worker-a + fake_a immediately before a pool:code request.
    worker_a.stop().await;
    drop(fake_a);
    tokio::time::sleep(Duration::from_millis(25)).await;

    let resp = chat_req(port, "pool:code", "after-primary-crash", &[]).await;
    assert_eq!(
        resp.status,
        200,
        "pool failover to secondary member failed: {}",
        resp.text()
    );
    assert_eq!(resp.header("x-locaility-slot"), Some("slot-b"));
    assert_eq!(resp.header("x-locaility-failover"), Some("slot-a->slot-b"));
    assert_eq!(resp.header("x-locaility-pool"), Some("pool:code"));
    assert_eq!(resp.header("x-locaility-resolved-model"), Some("fast"));
    assert_eq!(resp.header("x-locaility-route"), Some("pool-overflow"));

    // Confirm rewritten request body delivered to worker-b carried "model": "fast".
    let bodies = fake_b.snapshot_bodies();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], "fast");
}
