// crates/locaility-cli/tests/load_balancing.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Black-box integration tests for LLM-aware adaptive load balancing,
//! KV-prefix affinity, and scale-out ETA gating (issue #78):
//! 1. Capacity-normalized weighted dispatch and `/admin/nodes` `load_ratio`.
//! 2. Adaptive throughput-aware convergence preferring faster replicas.
//! 3. Privacy-safe KV-prefix affinity hits, saturation spill, invalidation,
//!    `X-LOCAILITY-Session` override, and zero raw prompt leakage.
//! 4. Queue-ETA vs cold-load scale-out gate.

mod common;

use std::fs;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{
    chat_req, get_req, post_json, preload_slot as preload, wait_running, FakeBackend, FakeNode,
    GatewayProc,
};
use serde_json::json;

#[tokio::test]
async fn capacity_normalized_weighted_dispatch_and_nodes_load_ratio() {
    let fake_wide = FakeBackend::start().await;
    let fake_narrow = FakeBackend::start().await;
    let worker_wide = FakeNode::start(fake_wide.url.clone(), 0).await;
    let worker_narrow = FakeNode::start(fake_narrow.url.clone(), 0).await;

    let gw = GatewayProc::start(
        "lb-weighted-cap",
        json!({
            "runtime": "llamacpp",
            "gateway": {
                "queue_timeout_s": 15,
                "max_queue": 32,
                "node_health_interval_s": 5.0,
                "load_balancing": { "mode": "weighted", "prefix_affinity": false }
            },
            "nodes": {
                "worker-wide": { "url": worker_wide.base_url, "allow_plaintext": true, "weight": 1.0, "priority": 1 },
                "worker-narrow": { "url": worker_narrow.base_url, "allow_plaintext": true, "weight": 1.0, "priority": 0 }
            },
            "slots": [
                { "name": "slot-wide", "node": "worker-wide", "role": "general", "memory_gib": 10, "max_concurrency": 4, "tensor_parallel_size": 1 },
                { "name": "slot-narrow", "node": "worker-narrow", "role": "general", "memory_gib": 10, "max_concurrency": 2, "tensor_parallel_size": 1 }
            ],
            "models": { "alpha": { "memory_gib": 8, "max_replicas": 2 } }
        }),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    let port = gw.port;

    preload(port, "alpha", "slot-wide").await;
    preload(port, "alpha", "slot-narrow").await;

    // Launch 4 requests staggered slightly so each dispatch observes updated in_flight:
    // #1: wide 0/4 vs narrow 0/2 (priority tie -> wide; now wide=0.25)
    // #2: narrow 0/2 < wide 0.25 -> narrow (now narrow=0.50)
    // #3: wide 1/4=0.25 < narrow 0.50 -> wide (now wide=0.50)
    // #4: wide 2/4=0.50 vs narrow 1/2=0.50 (priority tie -> wide; now wide=0.75)
    let mut handles = Vec::new();
    for i in 0..4 {
        handles.push(tokio::spawn(async move {
            chat_req(port, "alpha", &format!("sleep:900 req-{i}"), &[]).await
        }));
        assert!(
            wait_running(port, (i + 1) as i64, Duration::from_secs(10)).await,
            "request {i} did not enter running state"
        );
    }

    // Verify /admin/nodes exposes capacity-normalized load_ratio while busy.
    let nodes = get_req(port, "/admin/nodes", &[]).await.json();
    assert!(
        nodes["host"]["load_ratio"].is_number(),
        "host missing load_ratio: {nodes}"
    );
    let arr = nodes["nodes"].as_array().unwrap();
    let wide_node = arr.iter().find(|n| n["name"] == "worker-wide").unwrap();
    let narrow_node = arr.iter().find(|n| n["name"] == "worker-narrow").unwrap();
    let wr = wide_node["load_ratio"].as_f64().unwrap();
    let nr = narrow_node["load_ratio"].as_f64().unwrap();
    assert!(
        (wr - 0.75).abs() < 1e-6,
        "expected wide load_ratio 0.75, got {wr}"
    );
    assert!(
        (nr - 0.50).abs() < 1e-6,
        "expected narrow load_ratio 0.50, got {nr}"
    );

    let mut wide_hits = 0usize;
    let mut narrow_hits = 0usize;
    for h in handles {
        let resp = h.await.unwrap();
        assert_eq!(resp.status, 200, "weighted req failed: {}", resp.text());
        assert_eq!(resp.header("x-locaility-route"), Some("weighted"));
        match resp.header("x-locaility-slot") {
            Some("slot-wide") => wide_hits += 1,
            Some("slot-narrow") => narrow_hits += 1,
            other => panic!("unexpected slot header: {other:?}"),
        }
    }
    assert_eq!(wide_hits, 3, "expected 3 dispatches on 4-cap slot-wide");
    assert_eq!(narrow_hits, 1, "expected 1 dispatch on 2-cap slot-narrow");
}

#[tokio::test]
async fn adaptive_throughput_convergence_prefers_fast_replica() {
    let fake_fast = FakeBackend::start().await;
    let fake_slow = FakeBackend::start().await;
    fake_fast.state.delay_ms.store(15, Ordering::SeqCst);
    fake_fast
        .state
        .completion_tokens
        .store(300, Ordering::SeqCst);
    fake_slow.state.delay_ms.store(220, Ordering::SeqCst);
    fake_slow
        .state
        .completion_tokens
        .store(20, Ordering::SeqCst);

    let worker_fast = FakeNode::start(fake_fast.url.clone(), 0).await;
    let worker_slow = FakeNode::start(fake_slow.url.clone(), 0).await;

    let gw = GatewayProc::start(
        "lb-adaptive-conv",
        json!({
            "runtime": "llamacpp",
            "gateway": {
                "queue_timeout_s": 15,
                "max_queue": 64,
                "node_health_interval_s": 0.0,
                "load_balancing": {
                    "mode": "adaptive",
                    "min_samples": 3,
                    "prefix_affinity": false
                }
            },
            "nodes": {
                "worker-fast": { "url": worker_fast.base_url, "allow_plaintext": true, "weight": 1.0, "priority": 0 },
                "worker-slow": { "url": worker_slow.base_url, "allow_plaintext": true, "weight": 1.0, "priority": 0 }
            },
            "slots": [
                { "name": "slot-fast", "node": "worker-fast", "role": "general", "memory_gib": 10, "max_concurrency": 2, "tensor_parallel_size": 1 },
                { "name": "slot-slow", "node": "worker-slow", "role": "general", "memory_gib": 10, "max_concurrency": 2, "tensor_parallel_size": 1 }
            ],
            "models": { "alpha": { "memory_gib": 8, "max_replicas": 2 } }
        }),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    let port = gw.port;

    preload(port, "alpha", "slot-fast").await;
    preload(port, "alpha", "slot-slow").await;

    // Warm both slots (>= 3 samples each) using waves of 4 concurrent requests
    // (2 slots * max_concurrency 2 = 4 in-flight -> 2 per slot per wave).
    for wave in 0..2 {
        let hs: Vec<_> = (0..4)
            .map(|i| {
                tokio::spawn(async move {
                    chat_req(port, "alpha", &format!("sleep:120 warm-{wave}-{i}"), &[]).await
                })
            })
            .collect();
        for h in hs {
            assert_eq!(h.await.unwrap().status, 200);
        }
    }

    // Verify /admin/slots exposes EWMA telemetry with slot-fast clearly faster.
    let slots = get_req(port, "/admin/slots", &[]).await.json();
    let arr = slots["slots"].as_array().unwrap();
    let sf = arr.iter().find(|s| s["name"] == "slot-fast").unwrap();
    let ss = arr.iter().find(|s| s["name"] == "slot-slow").unwrap();
    assert!(
        sf["samples"].as_u64().unwrap_or(0) >= 3 && ss["samples"].as_u64().unwrap_or(0) >= 3,
        "expected >=3 warmup samples per slot: {slots}"
    );
    let fast_tps = sf["ewma_tok_s"].as_f64().unwrap();
    let slow_tps = ss["ewma_tok_s"].as_f64().unwrap();
    assert!(
        fast_tps > slow_tps * 5.0,
        "expected fast_tps ({fast_tps}) > 5x slow_tps ({slow_tps})"
    );
    assert!(sf["est_wait_ms"].is_number(), "missing est_wait_ms: {sf}");

    fake_fast.clear_calls();
    fake_slow.clear_calls();

    // Fire 16 requests (8 waves of 2 concurrent); adaptive mode must route >75% to slot-fast.
    let mut adaptive_headers = 0usize;
    for wave in 0..8 {
        let hs: Vec<_> = (0..2)
            .map(|i| {
                tokio::spawn(async move {
                    chat_req(port, "alpha", &format!("burst-{wave}-{i}"), &[]).await
                })
            })
            .collect();
        for h in hs {
            let resp = h.await.unwrap();
            assert_eq!(resp.status, 200);
            if resp.header("x-locaility-route") == Some("adaptive") {
                adaptive_headers += 1;
            }
        }
    }
    let fast_n = fake_fast.snapshot_calls().len();
    let slow_n = fake_slow.snapshot_calls().len();
    assert_eq!(fast_n + slow_n, 16);
    assert!(
        fast_n >= 13,
        "expected >75% on fast replica, got fast={fast_n} slow={slow_n}"
    );
    assert_eq!(adaptive_headers, 16, "expected X-LOCAILITY-Route: adaptive");
}

#[tokio::test]
async fn prefix_affinity_hits_spills_invalidates_and_leaks_zero_prompt_text() {
    let fake_a = FakeBackend::start().await;
    let fake_b = FakeBackend::start().await;
    fake_a.state.delay_ms.store(15, Ordering::SeqCst);
    fake_a.state.completion_tokens.store(200, Ordering::SeqCst);
    fake_b.state.delay_ms.store(15, Ordering::SeqCst);
    fake_b.state.completion_tokens.store(200, Ordering::SeqCst);

    let worker_a = FakeNode::start(fake_a.url.clone(), 0).await;
    let worker_b = FakeNode::start(fake_b.url.clone(), 0).await;

    let gw = GatewayProc::start(
        "lb-affinity",
        json!({
            "runtime": "llamacpp",
            "gateway": {
                "queue_timeout_s": 15,
                "max_queue": 32,
                "node_health_interval_s": 0.0,
                "load_balancing": {
                    "mode": "adaptive",
                    "min_samples": 1,
                    "prefix_affinity": true,
                    "affinity_max_wait_ms": 2000,
                    "affinity_ttl_s": 300
                }
            },
            "nodes": {
                "worker-a": { "url": worker_a.base_url, "allow_plaintext": true },
                "worker-b": { "url": worker_b.base_url, "allow_plaintext": true }
            },
            "slots": [
                { "name": "slot-a", "node": "worker-a", "role": "general", "memory_gib": 10, "max_concurrency": 1, "tensor_parallel_size": 1 },
                { "name": "slot-b", "node": "worker-b", "role": "general", "memory_gib": 10, "max_concurrency": 1, "tensor_parallel_size": 1 }
            ],
            "models": { "alpha": { "memory_gib": 8, "max_replicas": 2 } }
        }),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    let port = gw.port;

    preload(port, "alpha", "slot-a").await;
    preload(port, "alpha", "slot-b").await;

    let canary = "CANARY_SYS_PROMPT_78_SECRET_TEXT";
    let sys_prompt = format!("You are a Rust code assistant. {canary} ").repeat(12);
    let make_prefixed = |user_msg: &str| {
        json!({
            "model": "alpha",
            "messages": [
                {"role": "system", "content": sys_prompt},
                {"role": "user", "content": user_msg}
            ],
            "tools": [{"type": "function", "function": {"name": "read_file"}}]
        })
    };

    // Turn 1: miss binds affinity to one slot.
    let r1 = post_json(port, "/v1/chat/completions", &make_prefixed("turn 1"), &[]).await;
    assert_eq!(r1.status, 200);
    let affine_slot = r1.header("x-locaility-slot").unwrap().to_string();
    assert_ne!(r1.header("x-locaility-route"), Some("affinity"));

    // Turns 2 & 3: same prefix hits affine slot with X-LOCAILITY-Route: affinity.
    for t in ["turn 2", "turn 3"] {
        let r = post_json(port, "/v1/chat/completions", &make_prefixed(t), &[]).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.header("x-locaility-slot"), Some(affine_slot.as_str()));
        assert_eq!(r.header("x-locaility-route"), Some("affinity"));
    }

    // Saturate the affine slot (max_concurrency = 1) and verify concurrent same-prefix spills cleanly.
    let blocker_body = make_prefixed("sleep:500 hold-affine");
    let h_block =
        tokio::spawn(
            async move { post_json(port, "/v1/chat/completions", &blocker_body, &[]).await },
        );
    assert!(wait_running(port, 1, Duration::from_secs(3)).await);

    let spill = post_json(
        port,
        "/v1/chat/completions",
        &make_prefixed("spill-turn"),
        &[],
    )
    .await;
    assert_eq!(spill.status, 200);
    let spill_slot = spill.header("x-locaility-slot").unwrap().to_string();
    assert_ne!(
        spill_slot, affine_slot,
        "saturated affine slot must spill to sibling"
    );
    assert_eq!(h_block.await.unwrap().status, 200);

    let q = get_req(port, "/admin/queue", &[]).await;
    let q_text = q.text();
    let qj = q.json();
    assert!(
        qj["load_balancing"]["affinity_hits"].as_u64().unwrap_or(0) >= 3,
        "expected >=3 affinity_hits: {qj}"
    );
    assert!(
        qj["load_balancing"]["affinity_spills"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected >=1 affinity_spills: {qj}"
    );

    // Explicit X-LOCAILITY-Session header binds independently of body prefix.
    let s1 = chat_req(
        port,
        "alpha",
        "session turn 1",
        &[("X-LOCAILITY-Session", "sess-78")],
    )
    .await;
    assert_eq!(s1.status, 200);
    let sess_slot = s1.header("x-locaility-slot").unwrap().to_string();
    let s2 = chat_req(
        port,
        "alpha",
        "completely different prompt",
        &[("X-LOCAILITY-Session", "sess-78")],
    )
    .await;
    assert_eq!(s2.status, 200);
    assert_eq!(s2.header("x-locaility-slot"), Some(sess_slot.as_str()));
    assert_eq!(s2.header("x-locaility-route"), Some("affinity"));

    // Unloading and reloading the currently affine slot invalidates its affinity entries.
    let unl = post_json(port, "/admin/unload", &json!({"slot": spill_slot}), &[]).await;
    assert_eq!(unl.status, 200);
    preload(port, "alpha", &spill_slot).await;
    let after_reload = post_json(
        port,
        "/v1/chat/completions",
        &make_prefixed("post-unload"),
        &[],
    )
    .await;
    assert_eq!(after_reload.status, 200);
    assert_ne!(
        after_reload.header("x-locaility-route"),
        Some("affinity"),
        "unload must invalidate affinity entries for that slot"
    );

    // Check /admin/queue + privacy: zero raw prompt canary in /admin/queue or gateway.log.
    assert!(
        !q_text.contains(canary),
        "raw prompt canary leaked into /admin/queue"
    );
    let log_text = fs::read_to_string(gw.config_path.parent().unwrap().join("gateway.log"))
        .unwrap_or_default();
    assert!(
        !log_text.contains(canary),
        "raw prompt canary leaked into gateway.log"
    );
}

#[tokio::test]
async fn scale_out_eta_gate_skips_short_burst_and_scales_on_sustained_queue() {
    let fake_a = FakeBackend::start().await;
    let fake_b = FakeBackend::start().await;
    fake_a.state.delay_ms.store(15, Ordering::SeqCst);
    fake_a.state.completion_tokens.store(300, Ordering::SeqCst);
    fake_b.state.delay_ms.store(15, Ordering::SeqCst);
    fake_b.state.completion_tokens.store(300, Ordering::SeqCst);

    let worker_a = FakeNode::start(fake_a.url.clone(), 0).await;
    let worker_b = FakeNode::start(fake_b.url.clone(), 120).await;

    let gw = GatewayProc::start(
        "lb-scale-gate",
        json!({
            "runtime": "llamacpp",
            "gateway": {
                "queue_timeout_s": 15,
                "max_queue": 32,
                "node_health_interval_s": 0.0,
                "load_balancing": {
                    "mode": "adaptive",
                    "min_samples": 1,
                    "prefix_affinity": false,
                    "scale_out_min_wait_ms": 2500,
                    "scale_out_queue_depth": 3
                }
            },
            "nodes": {
                "worker-a": { "url": worker_a.base_url, "allow_plaintext": true },
                "worker-b": { "url": worker_b.base_url, "allow_plaintext": true }
            },
            "slots": [
                { "name": "slot-a", "node": "worker-a", "role": "general", "memory_gib": 10, "max_concurrency": 1, "tensor_parallel_size": 1 },
                { "name": "slot-b", "node": "worker-b", "role": "general", "memory_gib": 10, "max_concurrency": 1, "tensor_parallel_size": 1 }
            ],
            "models": { "alpha": { "memory_gib": 8, "max_replicas": 2 } }
        }),
        &[("LOCAILITY_SKIP_RESERVE_CHECK", "1")],
    )
    .await;
    let port = gw.port;

    // Load only slot-a and warm it so est_request_ms is tiny (<< 2500ms).
    preload(port, "alpha", "slot-a").await;
    for i in 0..3 {
        assert_eq!(
            chat_req(port, "alpha", &format!("warm-{i}"), &[])
                .await
                .status,
            200
        );
    }

    // Short burst (1 running + 1 queued): wait ETA << cold-load ETA and queue_depth < 3 -> skip scale-out.
    let h1 = tokio::spawn(async move { chat_req(port, "alpha", "sleep:220 short-1", &[]).await });
    assert!(wait_running(port, 1, Duration::from_secs(3)).await);
    let h2 = tokio::spawn(async move { chat_req(port, "alpha", "short-2", &[]).await });
    assert_eq!(h1.await.unwrap().status, 200);
    assert_eq!(h2.await.unwrap().status, 200);

    assert_eq!(
        fake_b.snapshot_calls().len(),
        0,
        "short burst should not cold-load slot-b"
    );
    let q_after_short = get_req(port, "/admin/queue", &[]).await.json();
    assert!(
        q_after_short["load_balancing"]["scale_out_skips"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected >=1 scale_out_skips: {q_after_short}"
    );

    // Sustained burst (1 running + 4 queued >= scale_out_queue_depth 3) -> scale out to slot-b.
    let hs: Vec<_> = (0..5)
        .map(|i| {
            tokio::spawn(async move {
                chat_req(port, "alpha", &format!("sleep:350 sustained-{i}"), &[]).await
            })
        })
        .collect();
    for h in hs {
        assert_eq!(h.await.unwrap().status, 200);
    }
    assert!(
        !fake_b.snapshot_calls().is_empty(),
        "sustained burst must scale out into slot-b"
    );
}
