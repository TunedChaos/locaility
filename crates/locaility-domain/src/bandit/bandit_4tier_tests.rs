// crates/locaility-domain/src/bandit/bandit_4tier_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Regression tests for 4-tier (`gpu`, `hybrid`, `cpu`, `nvme`) slot ranking,
//! `allow_disk_offload` arm fingerprint resolution, exact `arm_idx` slot binding,
//! and local-incumbent protection against false `bandit_cloud_bypass`.

use serde_json::json;

use crate::config::{Config, RouterConfig};
use crate::kit::test_env::unique_temp_dir;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::{apply_task_outcome, open_readwrite};
use crate::scorecard::{RoutingSource, ScorecardKey, TaskOutcome};
use crate::selector::{select_model_with_bandit, BanditContext, PickRequest, SlotSnapshot, Tier};

fn seed_empirical_runs(
    conn: &rusqlite::Connection,
    router: &RouterConfig,
    key: ScorecardKey,
    passes: usize,
    fails: usize,
    tok_s: f64,
) {
    for _ in 0..passes {
        apply_task_outcome(
            conn,
            &TaskOutcome {
                key: key.clone(),
                local_passed: true,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms: Some(1200.0),
                tok_s: Some(tok_s),
                measured_wh: Some(0.05),
                is_bootstrap_seed: true,
                prior_source: None,
            },
            router,
        )
        .unwrap();
    }
    for _ in 0..fails {
        apply_task_outcome(
            conn,
            &TaskOutcome {
                key: key.clone(),
                local_passed: false,
                cloud_reviews: 1,
                escalated_to_cloud: true,
                latency_ms: Some(2500.0),
                tok_s: Some(tok_s),
                measured_wh: Some(0.05),
                is_bootstrap_seed: true,
                prior_source: None,
            },
            router,
        )
        .unwrap();
    }
}

#[test]
fn gpu_slot1_beats_alphabetically_earlier_local_nvme_and_binds_winning_slot() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("bandit-4tier-gpu-vs-nvme");
    let cfg_val = json!({
        "runtime": "llamacpp",
        "router": {
            "enabled": true,
            "cost_profile": "balanced",
            "min_bypass_samples": 5
        },
        "gateway": {
            "cloud_input_usd_per_1m": 5.0,
            "cloud_output_usd_per_1m": 26.0
        },
        "slots": [
            {"name": "local-cpu", "node": "local", "device": "cpu", "execution_mode": "cpu", "memory_gib": 25.7},
            {"name": "local-nvme", "node": "local", "device": "nvme", "execution_mode": "nvme", "memory_gib": 20.4},
            {"name": "slot1", "node": "local", "device": "gpu", "memory_gib": 20.4}
        ],
        "models": {
            "qwen4": {
                "source": "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS",
                "allow_disk_offload": true,
                "tier": "large",
                "size_gib": 29.84,
                "memory_gib": 32.5,
                "context": 131072,
                "capabilities": ["code", "writing", "reasoning"]
            }
        }
    });
    let mut cfg = Config::from_value(&cfg_val).unwrap();
    cfg.source_path = Some(dir.join("config.json"));

    // Note: `local-cpu` and `local-nvme` sort alphabetically ahead of `slot1`.
    let slots = vec![
        SlotSnapshot {
            name: "local-cpu".into(),
            node: "local".into(),
            device: "cpu".into(),
            memory_gib: 25.7,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "local-nvme".into(),
            node: "local".into(),
            device: "nvme".into(),
            memory_gib: 20.4,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 20.4,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
    ];

    let base_fp = local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();

    // GPU arm (`fp_base`) has ~96% pass at 138.6 tok/s; CPU and NVMe arms are weaker (~55-60%).
    seed_empirical_runs(
        &conn,
        &cfg.router,
        ScorecardKey::new("local", &base_fp, "qwen4", Tier::Large),
        48,
        1,
        138.6,
    );
    seed_empirical_runs(
        &conn,
        &cfg.router,
        ScorecardKey::new("local", format!("{base_fp}:cpu"), "qwen4", Tier::Large),
        4,
        4,
        14.0,
    );
    seed_empirical_runs(
        &conn,
        &cfg.router,
        ScorecardKey::new("local", format!("{base_fp}:nvme"), "qwen4", Tier::Large),
        4,
        4,
        110.0,
    );
    drop(conn);

    let req = PickRequest {
        task: Some("code".into()),
        ..PickRequest::default()
    };
    let bctx = BanditContext {
        state_dir: Some(dir.clone()),
        input_tokens: None,
        rng_seed: Some(42),
        remote_fingerprints: None,
    };
    let res = select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx).unwrap();
    assert_eq!(res.model, "qwen4");
    assert_eq!(
        res.slot.as_deref(),
        Some("slot1"),
        "expected GPU slot1 to win over local-cpu and local-nvme, got {:?}",
        res.slot
    );
    assert_eq!(
        res.execution_mode.as_deref(),
        Some("gpu"),
        "qwen4 on slot1 [gpu] must resolve execution_mode 'gpu', not 'nvme'"
    );

    let exp = crate::bandit_rightsize::explain_decision(
        &cfg,
        &slots,
        &dir,
        "",
        Some("code"),
        None,
        None,
        None,
        false,
    );
    assert_eq!(exp.selected_slot.as_deref(), Some("slot1"));
    assert!(
        exp.arms[0].posterior_mean > 0.90,
        "explain_decision must read the >90% GPU scorecard on slot1, got {}",
        exp.arms[0].posterior_mean
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn noisy_thompson_draw_does_not_false_cloud_bypass_when_local_incumbent_beats_cloud() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("bandit-no-false-bypass");
    let cfg_val = json!({
        "runtime": "llamacpp",
        "router": {
            "enabled": true,
            "cost_profile": "balanced",
            "cloud_bypass_enabled": true,
            "min_bypass_samples": 5
        },
        "gateway": {
            "cloud_input_usd_per_1m": 5.0,
            "cloud_output_usd_per_1m": 26.0
        },
        "slots": [
            {"name": "slot1", "node": "local", "device": "gpu", "memory_gib": 24.0},
            {"name": "slot2", "node": "local", "device": "gpu", "memory_gib": 24.0}
        ],
        "models": {
            "incumbent-14b": {
                "tier": "medium",
                "size_gib": 20.0,
                "memory_gib": 24.0,
                "capabilities": ["writing"]
            },
            "noisy-arm": {
                "tier": "medium",
                "size_gib": 4.0,
                "memory_gib": 5.0,
                "capabilities": ["writing"]
            }
        }
    });
    let mut cfg = Config::from_value(&cfg_val).unwrap();
    cfg.source_path = Some(dir.join("config.json"));

    let slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 24.0,
            model: Some("noisy-arm".into()),
            ready: true,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot2".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 24.0,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
    ];
    let base_fp = local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();

    // Strong cold incumbent on slot2: ~95% pass (35 passes, 0 fails), tok_s=25.0 -> mean_cost ~$0.024 < c_cloud_direct ($0.029).
    seed_empirical_runs(
        &conn,
        &cfg.router,
        ScorecardKey::new("local", &base_fp, "incumbent-14b", Tier::Medium),
        35,
        0,
        25.0,
    );
    // Warm noisy arm on slot1 (swap=0.0s): 2 passes, 4 fails with 3 cloud_reviews on fails ->
    // mean_cost ~$0.055 > c_cloud_direct ($0.048), yet Beta(4.5, 6.5) draws >0.76 (<$0.037) beating incumbent ($0.0385)!
    for (i, passed) in [true, true, false, false, false, false]
        .into_iter()
        .enumerate()
    {
        apply_task_outcome(
            &conn,
            &TaskOutcome {
                key: ScorecardKey::new("local", &base_fp, "noisy-arm", Tier::Medium),
                local_passed: passed,
                cloud_reviews: if passed { 0 } else { 3 },
                escalated_to_cloud: !passed,
                latency_ms: Some(1500.0 + i as f64),
                tok_s: Some(160.0),
                measured_wh: Some(0.05),
                is_bootstrap_seed: true,
                prior_source: None,
            },
            &cfg.router,
        )
        .unwrap();
    }
    drop(conn);

    let req = PickRequest {
        task: Some("writing".into()),
        ..PickRequest::default()
    };

    for seed in 1..=30_u64 {
        let bctx = BanditContext {
            state_dir: Some(dir.clone()),
            input_tokens: None,
            rng_seed: Some(seed),
            remote_fingerprints: None,
        };
        let res = select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx).unwrap();
        assert_eq!(
            res.cloud_bypass,
            Some(false),
            "seed {seed} falsely triggered bandit_cloud_bypass ({}) while incumbent-14b beats cloud!",
            res.reason
        );
        assert_eq!(res.routing_source, Some(RoutingSource::BanditPrimary));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cold_nvme_overflow_slot_does_not_hijack_empty_gpu_slot1_but_activates_when_resident_busy() {
    let _env = crate::kit::test_env::lock_env();
    let dir = unique_temp_dir("bandit-nvme-overflow-only");
    let cfg_val = json!({
        "runtime": "llamacpp",
        "router": {
            "enabled": true,
            "cost_profile": "balanced",
            "min_bypass_samples": 5
        },
        "gateway": {
            "cloud_input_usd_per_1m": 1.0,
            "cloud_output_usd_per_1m": 5.0
        },
        "slots": [
            {"name": "slot1", "node": "local", "device": "gpu", "memory_gib": 20.4},
            {"name": "local-nvme", "node": "local", "device": "nvme", "execution_mode": "nvme", "memory_gib": 20.4}
        ],
        "models": {
            "qwen4": {
                "source": "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS",
                "allow_disk_offload": true,
                "tier": "large",
                "size_gib": 29.84,
                "memory_gib": 32.5,
                "capabilities": ["code"]
            },
            "qwen3-coder": {
                "source": "unsloth/Qwen3-Coder-30B-A3B-GGUF:Q4_K_M",
                "tier": "large",
                "size_gib": 16.45,
                "memory_gib": 18.95,
                "capabilities": ["code"]
            }
        }
    });
    let mut cfg = Config::from_value(&cfg_val).unwrap();
    cfg.source_path = Some(dir.join("config.json"));

    let empty_slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            device: "gpu".into(),
            memory_gib: 20.4,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "local-nvme".into(),
            node: "local".into(),
            device: "nvme".into(),
            memory_gib: 20.4,
            node_healthy: true,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
    ];
    let base_fp = local_hardware_fingerprint(&cfg, &empty_slots);
    let conn = open_readwrite(&dir).unwrap();

    // Exact live reproduction: qwen4 GPU has 96% pass @ 138.6 tok/s (but 32.5G -> 19.5s cold swap),
    // while qwen3-coder has a fast 147.6 tok/s `:nvme` row (0.9s mmap cold swap estimate!).
    seed_empirical_runs(
        &conn,
        &cfg.router,
        ScorecardKey::new("local", &base_fp, "qwen4", Tier::Large),
        48,
        1,
        138.6,
    );
    seed_empirical_runs(
        &conn,
        &cfg.router,
        ScorecardKey::new(
            "local",
            format!("{base_fp}:nvme"),
            "qwen3-coder",
            Tier::Large,
        ),
        12,
        2,
        147.6,
    );
    seed_empirical_runs(
        &conn,
        &cfg.router,
        ScorecardKey::new("local", &base_fp, "qwen3-coder", Tier::Large),
        12,
        2,
        18.8,
    );
    drop(conn);

    let req = PickRequest {
        task: Some("code".into()),
        ..PickRequest::default()
    };
    let bctx = BanditContext {
        state_dir: Some(dir.clone()),
        input_tokens: None,
        rng_seed: Some(42),
        remote_fingerprints: None,
    };

    // 1. When GPU `slot1` is empty, cold NVMe overflow `local-nvme` must NOT hijack `code`!
    let res = select_model_with_bandit(&cfg, &empty_slots, &|_| true, &req, &bctx).unwrap();
    assert_eq!(
        res.slot.as_deref(),
        Some("slot1"),
        "empty GPU slot1 must win over cold NVMe overflow slot, got {:?} ({})",
        res.slot,
        res.reason
    );

    // 2. When GPU `slot1` is busy with another model (`in_flight == 1`), `local-nvme` activates as overflow!
    let mut busy_gpu_slots = empty_slots.clone();
    busy_gpu_slots[0].model = Some("other-busy".into());
    busy_gpu_slots[0].ready = true;
    busy_gpu_slots[0].in_flight = 1;
    let overflow_res =
        select_model_with_bandit(&cfg, &busy_gpu_slots, &|_| true, &req, &bctx).unwrap();
    assert_eq!(
        overflow_res.slot.as_deref(),
        Some("local-nvme"),
        "when GPU slot1 is busy, empty local-nvme overflow slot should serve concurrent load"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
