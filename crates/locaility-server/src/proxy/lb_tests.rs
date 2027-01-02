// crates/locaility-server/src/proxy/lb_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `crate::lb`: capacity normalization, EWMA convergence,
//! cold-start fallback, privacy-safe prefix hashing, soft-stickiness spills,
//! scale-out ETA gating, and error-streak backoff.

use axum::http::{HeaderMap, HeaderValue};
use serde_json::json;

use super::*;

fn cand(
    idx: usize,
    name: &str,
    in_flight: usize,
    max_concurrency: usize,
    weight: f64,
    priority: i32,
) -> ReadyCandidate {
    ReadyCandidate {
        slot_idx: idx,
        slot_name: name.to_string(),
        in_flight,
        max_concurrency,
        node_weight: weight,
        node_priority: priority,
        own_held: false,
    }
}

fn warm_slot(lb: &LoadBalancer, slot: &str, model: &str, tok_s: f64, ttft_ms: u64, n: usize) {
    let completion_tokens = 100u64;
    let latency_ms = ((completion_tokens as f64 / tok_s) * 1000.0).round() as u64;
    for _ in 0..n {
        lb.record_completion(
            slot,
            model,
            &CompletionSample {
                completion_tokens,
                latency_ms: latency_ms.max(1),
                ttft_ms: Some(ttft_ms),
                prompt_tokens: Some(400),
                cached_prompt_tokens: Some(300),
                ok: true,
            },
        );
    }
}

#[test]
fn config_defaults_and_validation() {
    let cfg = LoadBalancingConfig::default();
    assert_eq!(cfg.mode, "adaptive");
    assert!(cfg.is_adaptive());
    assert!(cfg.validate().is_ok());

    let mut bad_mode = cfg.clone();
    bad_mode.mode = "round_robin".into();
    assert!(bad_mode.validate().is_err());

    let mut bad_alpha = cfg.clone();
    bad_alpha.ewma_alpha = 0.0;
    assert!(bad_alpha.validate().is_err());
    bad_alpha.ewma_alpha = 1.5;
    assert!(bad_alpha.validate().is_err());

    let mut bad_factor = cfg;
    bad_factor.scale_out_load_factor = -0.1;
    assert!(bad_factor.validate().is_err());
}

#[test]
fn capacity_normalized_util_beats_raw_inflight() {
    // Slot A: 2/4 = 0.5; Slot B: 1/1 = 1.0 -> Slot A must rank strictly lower.
    let a = slot_util(2, 4, 1.0);
    let b = slot_util(1, 1, 1.0);
    assert!((a - 0.5).abs() < 1e-9);
    assert!((b - 1.0).abs() < 1e-9);
    assert!(a < b);

    // Weight scales capacity proportionally and zero/negative weights default to 1.0.
    assert!((slot_util(2, 4, 2.0) - 0.25).abs() < 1e-9);
    assert!((slot_util(2, 4, 0.0) - 0.5).abs() < 1e-9);
    assert!((node_util(3, 6, 1.0) - 0.5).abs() < 1e-9);
    assert_eq!(node_util(0, 0, 1.0), 0.0);
}

#[test]
fn ewma_converges_and_resets_errors_on_ok() {
    let cfg = LoadBalancingConfig::default();
    let lb = LoadBalancer::new(cfg);

    warm_slot(&lb, "s1", "m", 100.0, 40, 5);
    let perf = lb.perf_snapshot("s1", "m").unwrap();
    assert_eq!(perf.samples, 5);
    assert!((perf.ewma_tok_s.unwrap() - 100.0).abs() < 1.0);
    assert!((perf.ewma_ttft_ms.unwrap() - 40.0).abs() < 0.5);
    assert!((perf.ewma_cache_hit_ratio.unwrap() - 0.75).abs() < 1e-6);
    assert_eq!(perf.consecutive_errors, 0);

    lb.record_error("s1", "m");
    lb.record_error("s1", "m");
    assert_eq!(lb.perf_snapshot("s1", "m").unwrap().consecutive_errors, 2);

    warm_slot(&lb, "s1", "m", 100.0, 40, 1);
    assert_eq!(lb.perf_snapshot("s1", "m").unwrap().consecutive_errors, 0);
}

#[test]
fn adaptive_falls_back_to_weighted_until_all_candidates_warm() {
    let lb = LoadBalancer::new(LoadBalancingConfig::default());
    let ready = vec!["fast".to_string(), "slow".to_string()];

    // Warm only "fast" (3 samples), leave "slow" cold (0 samples).
    warm_slot(&lb, "fast", "m", 120.0, 20, 3);
    // "fast" has higher utilization (1/2 = 0.5) than "slow" (0/2 = 0.0), so
    // cold-start fallback picks "slow" deterministically in weighted mode.
    let free = vec![cand(0, "fast", 1, 2, 1.0, 0), cand(1, "slow", 0, 2, 1.0, 0)];
    let (idx, route) = lb.select_ready_slot("m", &free, &ready, 0, None).unwrap();
    assert_eq!(idx, 1);
    assert_eq!(route, ROUTE_WEIGHTED);

    // Once "slow" also reaches min_samples (3), adaptive ETA takes over:
    // fast (120 tok/s, 1/2 busy) still finishes much sooner than slow (10 tok/s, idle).
    warm_slot(&lb, "slow", "m", 10.0, 200, 3);
    let (idx, route) = lb.select_ready_slot("m", &free, &ready, 0, None).unwrap();
    assert_eq!(idx, 0);
    assert_eq!(route, ROUTE_ADAPTIVE);
}

#[test]
fn error_penalty_steers_away_from_failing_replica() {
    let lb = LoadBalancer::new(LoadBalancingConfig::default());
    let ready = vec!["s1".to_string(), "s2".to_string()];
    warm_slot(&lb, "s1", "m", 100.0, 20, 4);
    warm_slot(&lb, "s2", "m", 80.0, 20, 4);

    let free = vec![cand(0, "s1", 0, 2, 1.0, 0), cand(1, "s2", 0, 2, 1.0, 0)];
    let (idx, _) = lb.select_ready_slot("m", &free, &ready, 0, None).unwrap();
    assert_eq!(idx, 0);

    // Two consecutive errors apply a 2.0x penalty to s1, flipping choice to s2.
    lb.record_error("s1", "m");
    lb.record_error("s1", "m");
    let (idx, route) = lb.select_ready_slot("m", &free, &ready, 0, None).unwrap();
    assert_eq!(idx, 1);
    assert_eq!(route, ROUTE_ADAPTIVE);
}

#[test]
fn routing_hint_hashes_prefix_without_retaining_text() {
    let cfg = LoadBalancingConfig::default();
    let headers = HeaderMap::new();
    let turn1 = json!({
        "model": "m",
        "messages": [
            {"role": "system", "content": "You are a Rust expert."},
            {"role": "user", "content": "Inspect scheduler.rs"}
        ],
        "tools": [
            {"type": "function", "function": {"name": "write_file"}},
            {"type": "function", "function": {"name": "read_file"}}
        ]
    });
    let turn2 = json!({
        "model": "m",
        "messages": [
            {"role": "system", "content": "You   are   a Rust expert."},
            {"role": "user", "content": "Inspect scheduler.rs"},
            {"role": "assistant", "content": "Looking now"},
            {"role": "user", "content": "Follow-up question"}
        ],
        "tools": [
            {"type": "function", "function": {"name": "read_file"}},
            {"type": "function", "function": {"name": "write_file"}}
        ]
    });
    let h1 = extract_routing_hint(&headers, &turn1, &cfg);
    let h2 = extract_routing_hint(&headers, &turn2, &cfg);
    assert!(h1.prefix_hash.is_some());
    assert_eq!(h1.prefix_hash, h2.prefix_hash);
    assert!(h1.prefix_tokens_est > 0);

    // Explicit X-LOCAILITY-Session header overrides body prefix hash.
    let mut sess_headers = HeaderMap::new();
    sess_headers.insert("X-LOCAILITY-Session", HeaderValue::from_static("sess-42"));
    let hs = extract_routing_hint(&sess_headers, &turn1, &cfg);
    assert!(hs.prefix_hash.is_some());
    assert_ne!(hs.prefix_hash, h1.prefix_hash);
    assert!(hs.prefix_tokens_est >= SESSION_MIN_PREFIX_TOKENS);
}

#[test]
fn soft_stickiness_hits_spills_and_invalidates() {
    let cfg = LoadBalancingConfig {
        affinity_max_wait_ms: 1500,
        affinity_max_entries: 4,
        ..LoadBalancingConfig::default()
    };
    let lb = LoadBalancer::new(cfg);
    let ready = vec!["s1".to_string(), "s2".to_string()];
    warm_slot(&lb, "s1", "m", 100.0, 20, 4);
    warm_slot(&lb, "s2", "m", 100.0, 20, 4);

    let hint = RoutingHint {
        prefix_hash: Some(0xdead_beef),
        prefix_tokens_est: 450, // 1500 ms saving budget
        ..RoutingHint::default()
    };

    // Turn 1: miss, binds to s1.
    let free_idle = vec![cand(0, "s1", 0, 2, 1.0, 0), cand(1, "s2", 0, 2, 1.0, 0)];
    let (idx, route) = lb
        .select_ready_slot("m", &free_idle, &ready, 0, Some(&hint))
        .unwrap();
    assert_eq!(idx, 0);
    assert_eq!(route, ROUTE_ADAPTIVE);
    assert_eq!(lb.counters().affinity_misses, 1);

    // Turn 2: s1 has 1/2 in-flight (~510 ms wait <= 1500 ms saving) -> sticks to s1!
    let free_mild = vec![cand(0, "s1", 1, 2, 1.0, 0), cand(1, "s2", 0, 2, 1.0, 0)];
    let (idx, route) = lb
        .select_ready_slot("m", &free_mild, &ready, 0, Some(&hint))
        .unwrap();
    assert_eq!(idx, 0);
    assert_eq!(route, ROUTE_AFFINITY);
    assert_eq!(lb.counters().affinity_hits, 1);

    // Turn 3: s1 is saturated at max_concurrency (excluded from `free`) -> spills to s2!
    let free_sat = vec![cand(1, "s2", 0, 2, 1.0, 0)];
    let (idx, _) = lb
        .select_ready_slot("m", &free_sat, &ready, 0, Some(&hint))
        .unwrap();
    assert_eq!(idx, 1);
    assert_eq!(lb.counters().affinity_spills, 1);

    // Invalidation clears all entries bound to s2.
    assert_eq!(lb.affinity_len(), 1);
    lb.invalidate_slot("s2");
    assert_eq!(lb.affinity_len(), 0);
}

#[test]
fn task_hold_takes_precedence_over_prefix_affinity() {
    let lb = LoadBalancer::new(LoadBalancingConfig::default());
    let ready = vec!["s1".to_string(), "s2".to_string()];
    warm_slot(&lb, "s1", "m", 100.0, 20, 4);
    warm_slot(&lb, "s2", "m", 100.0, 20, 4);
    let hint = RoutingHint {
        prefix_hash: Some(12345),
        prefix_tokens_est: 500,
        ..RoutingHint::default()
    };
    let free_init = vec![cand(0, "s1", 0, 2, 1.0, 0), cand(1, "s2", 0, 2, 1.0, 0)];
    let (idx, _) = lb
        .select_ready_slot("m", &free_init, &ready, 0, Some(&hint))
        .unwrap();
    assert_eq!(idx, 0);

    // Now task holds s2 explicitly; must pick s2 despite affinity on s1.
    let mut c2 = cand(1, "s2", 0, 2, 1.0, 0);
    c2.own_held = true;
    let free_held = vec![cand(0, "s1", 0, 2, 1.0, 0), c2];
    let (idx, _) = lb
        .select_ready_slot("m", &free_held, &ready, 0, Some(&hint))
        .unwrap();
    assert_eq!(idx, 1);
}

#[test]
fn single_slot_hits_fast_path() {
    let lb = LoadBalancer::new(LoadBalancingConfig::default());
    let ready = vec!["only".to_string()];
    let free = vec![cand(0, "only", 0, 1, 1.0, 0)];
    let hint = RoutingHint {
        prefix_hash: Some(99),
        prefix_tokens_est: 200,
        ..RoutingHint::default()
    };
    let (idx, route) = lb
        .select_ready_slot("m", &free, &ready, 0, Some(&hint))
        .unwrap();
    assert_eq!(idx, 0);
    assert_eq!(route, ROUTE_SINGLE_SLOT);
    assert_eq!(lb.affinity_len(), 0);
    assert_eq!(lb.counters(), LbCounters::default());
}

#[test]
fn scale_out_gate_skips_short_burst_and_scales_heavy_burst() {
    let lb = LoadBalancer::new(LoadBalancingConfig::default());
    // Fast warm slot: 100 tokens @ 200 tok/s -> 500 ms est_request_ms.
    warm_slot(&lb, "s1", "m", 200.0, 20, 4);
    // Target cold load is 8000 ms (observed).
    lb.record_load_ms("s2", "m", 8000.0);

    // 1 waiter, ~1040 ms wait < 8000 ms cold load -> skip scale-out.
    assert!(!lb.allow_scale_out("m", &[("s1".into(), 1, 1)], "s2", 10.0, 1));
    assert_eq!(lb.counters().scale_out_skips, 1);

    // 3 waiters > scale_out_queue_depth (2) -> scale out!
    assert!(lb.allow_scale_out("m", &[("s1".into(), 1, 1)], "s2", 10.0, 3));

    // Or very slow slot where wait > cold load -> scale out even with 1 waiter!
    lb.record_load_ms("s2", "slow-m", 1000.0);
    warm_slot(&lb, "s1", "slow-m", 10.0, 100, 4);
    assert!(lb.allow_scale_out("slow-m", &[("s1".into(), 1, 1)], "s2", 2.0, 1));
}

#[test]
fn fallback_load_ms_uses_floor_when_memory_gib_is_unset() {
    assert!((fallback_load_ms(0.0) - 2400.0).abs() < 1e-6);
    assert!((fallback_load_ms(-1.0) - 2400.0).abs() < 1e-6);
    assert!((fallback_load_ms(10.0) - 6000.0).abs() < 1e-6);
}
