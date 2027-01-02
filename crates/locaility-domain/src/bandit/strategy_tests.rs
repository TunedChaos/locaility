// crates/locaility-domain/src/bandit/strategy_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for automatic model and multi-model strategy selection (issue #30).

use super::*;

fn test_cfg() -> Config {
    let mut cfg = Config::default();
    cfg.models.insert(
        "small-fast".into(),
        ModelSpec {
            tier: Some("small".into()),
            memory_gib: 4.0,
            context: Some(8192),
            capabilities: vec!["chat".into(), "triage".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "big-coder".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 16.0,
            context: Some(32768),
            capabilities: vec!["chat".into(), "coding".into(), "reasoning".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "big-critic".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 16.0,
            context: Some(32768),
            capabilities: vec!["chat".into(), "review".into(), "reasoning".into()],
            ..ModelSpec::default()
        },
    );
    cfg
}

fn slot(name: &str, device: &str, node: &str, mem: f64, model: Option<&str>) -> SlotSnapshot {
    SlotSnapshot {
        name: name.into(),
        device: device.into(),
        node: node.into(),
        memory_gib: mem,
        model: model.map(str::to_string),
        ready: model.is_some(),
        node_healthy: true,
        ..SlotSnapshot::default()
    }
}

#[test]
fn small_cheap_task_selects_single_small() {
    let cfg = test_cfg();
    let slots = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("big-coder")),
        slot("cpu0", "cpu", "local", 16.0, Some("small-fast")),
    ];
    let req = PlanRequest {
        prompt: "Classify and triage this short log line.".into(),
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(plan.strategy, ExecutionStrategy::SingleSmall);
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].model, "small-fast");
}

#[test]
fn complex_code_task_selects_chain_when_two_warm_slots_exist() {
    let cfg = test_cfg();
    let slots = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("big-coder")),
        slot("gpu1", "gpu", "worker-a", 24.0, Some("big-critic")),
    ];
    let req = PlanRequest {
        prompt: "Review and critique this Rust architecture:\n```rust\nfn main() {}\n```".into(),
        allow_chain: true,
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(plan.strategy, ExecutionStrategy::Chain);
    assert_eq!(plan.steps.len(), 3);
    assert_eq!(plan.steps[0].role, "draft");
    assert_eq!(plan.steps[1].role, "critique");
    assert_eq!(plan.steps[2].role, "revise");
}

#[test]
fn single_slot_avoids_thrashing_when_swap_disallowed() {
    let cfg = test_cfg();
    let slots = vec![slot("gpu0", "gpu", "local", 24.0, Some("big-coder"))];
    let req = PlanRequest {
        prompt: "Critique this architecture:\n```rust\nfn x() {}\n```".into(),
        allow_chain: true,
        allow_swap: false,
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(plan.strategy, ExecutionStrategy::SingleLarge);
    assert_eq!(plan.steps.len(), 1);
}

#[test]
fn parallel_fanout_uses_idle_slots_for_subtasks() {
    let cfg = test_cfg();
    let slots = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("big-coder")),
        slot("cpu0", "cpu", "local", 16.0, Some("small-fast")),
    ];
    let req = PlanRequest {
        prompt: "Process files in parallel".into(),
        subtasks: vec![
            "Implement parser\n```rust\nfn parse() {}\n```".into(),
            "Triage and summarize error log".into(),
        ],
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(plan.strategy, ExecutionStrategy::Parallel);
    assert_eq!(plan.steps.len(), 2);
    assert!(plan.rationale.contains("gpu+cpu split"));
}

#[test]
fn long_context_routes_away_from_short_context_model() {
    let cfg = test_cfg();
    let slots = vec![
        slot("cpu0", "cpu", "local", 16.0, Some("small-fast")),
        slot("gpu0", "gpu", "local", 24.0, Some("big-coder")),
    ];
    let long_prompt = "triage ".repeat(7000);
    let req = PlanRequest {
        prompt: long_prompt,
        tier: Some(Tier::Small),
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_ne!(plan.steps[0].model, "small-fast");
}

#[test]
fn creative_3d_dcc_task_with_vlm_slot_plans_author_and_render_critic_chain() {
    let mut cfg = test_cfg();
    cfg.models.insert(
        "qwen-vl-critic".into(),
        ModelSpec {
            tier: Some("medium".into()),
            memory_gib: 10.0,
            context: Some(32768),
            modalities: vec!["text".into(), "image_in".into()],
            facets: vec!["vision/render-critique/qa".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "flux-pbr-tex".into(),
        ModelSpec {
            tier: Some("medium".into()),
            memory_gib: 8.0,
            modalities: vec!["image_out".into()],
            facets: vec!["art-2d/texture/pbr".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("big-coder")),
        slot("gpu1", "gpu", "worker-a", 16.0, Some("qwen-vl-critic")),
        slot("gpu2", "gpu", "worker-b", 12.0, Some("flux-pbr-tex")),
    ];
    let req = PlanRequest {
        prompt: "Build a procedural Blender bpy archviz room with seamless PBR texture normal maps and render a Cycles preview".into(),
        allow_chain: true,
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(plan.strategy, ExecutionStrategy::Chain);
    let roles: Vec<&str> = plan.steps.iter().map(|s| s.role.as_str()).collect();
    assert_eq!(roles, vec!["author", "asset_gen", "render_critic"]);
    assert_eq!(plan.steps.last().unwrap().model, "qwen-vl-critic");
    assert_eq!(plan.steps[1].model, "flux-pbr-tex");
}

#[test]
fn critic_excludes_dedicated_media_runtimes_on_cold_db() {
    let mut cfg = Config::default();
    cfg.models.insert(
        "piper-lessac".into(),
        ModelSpec {
            runtime: Some("piper".into()),
            tier: Some("small".into()),
            memory_gib: 0.5,
            modalities: vec!["audio_out".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "sd15-q4".into(),
        ModelSpec {
            runtime: Some("sdcpp".into()),
            tier: Some("small".into()),
            memory_gib: 2.6,
            modalities: vec!["image_out".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "whisper-turbo".into(),
        ModelSpec {
            runtime: Some("whispercpp".into()),
            tier: Some("medium".into()),
            memory_gib: 0.7,
            modalities: vec!["audio_in".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "qwen4".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 20.0,
            context: Some(65536),
            roles: vec!["code".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "z-critic-32b".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 16.0,
            context: Some(32768),
            roles: vec!["critique".into(), "review".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("qwen4")),
        slot("cpu0", "cpu", "worker-a", 24.0, None),
    ];
    let req = PlanRequest {
        prompt: "Implement parser:\n```rust\nfn parse() {}\n```".into(),
        allow_chain: true,
        allow_swap: true,
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(plan.strategy, ExecutionStrategy::Chain);
    assert_eq!(plan.steps[1].model, "z-critic-32b");
}

#[test]
fn critic_rejects_uncalibrated_small_model_on_empty_nvme_and_charges_cold_load() {
    let mut cfg = Config::default();
    cfg.models.insert(
        "qwen4".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 20.0,
            context: Some(65536),
            roles: vec!["code".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "qwen3-4b".into(),
        ModelSpec {
            tier: Some("small".into()),
            memory_gib: 4.6,
            context: Some(32768),
            roles: vec!["triage".into(), "writing".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "qwen".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 17.2,
            context: Some(32768),
            roles: vec!["critique".into(), "reasoning".into()],
            ..ModelSpec::default()
        },
    );
    let mut history = BTreeMap::new();
    history.insert(
        "qwen3-4b".into(),
        ModelPerfStats {
            samples: 20,
            avg_tok_s: 120.0,
            avg_ttft_ms: 80.0,
            clean_first_pass_rate: 0.95,
            ..ModelPerfStats::default()
        },
    );
    let slots = vec![
        slot("local-gpu", "gpu", "local", 22.0, Some("qwen4")),
        slot("local-nvme", "nvme", "local", 22.0, None),
        slot("worker-cpu", "cpu", "worker-a", 26.0, None),
    ];
    let req = PlanRequest {
        prompt: "Implement parser:\n```rust\nfn parse() {}\n```".into(),
        allow_chain: true,
        allow_swap: true,
        history: Some(history),
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(plan.strategy, ExecutionStrategy::Chain);
    assert_eq!(plan.steps[1].model, "qwen");
    assert_eq!(plan.steps[1].slot.as_deref(), Some("worker-cpu"));
    assert!(plan.steps[1].would_swap);
}

#[test]
fn critic_independence_prefers_distinct_family_over_same_family_and_same_adapter() {
    let mut cfg = Config::default();
    cfg.models.insert(
        "qwen4".into(),
        ModelSpec {
            source: Some("Qwen/Qwen4-35B-A3B-GGUF".into()),
            tier: Some("large".into()),
            memory_gib: 20.0,
            roles: vec!["code".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "a-qwen4-lora".into(),
        ModelSpec {
            adapter_of: Some("qwen4".into()),
            tier: Some("large".into()),
            memory_gib: 16.0,
            roles: vec!["critique".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "b-qwen-critic".into(),
        ModelSpec {
            source: Some("Qwen/Qwen3-32B-GGUF".into()),
            tier: Some("large".into()),
            memory_gib: 16.0,
            roles: vec!["critique".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "c-deepseek-critic".into(),
        ModelSpec {
            source: Some("deepseek-ai/DeepSeek-R1-Distill-32B-GGUF".into()),
            tier: Some("large".into()),
            memory_gib: 16.0,
            roles: vec!["critique".into()],
            ..ModelSpec::default()
        },
    );
    let slots = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("qwen4")),
        slot("gpu1", "gpu", "worker-a", 24.0, Some("a-qwen4-lora")),
        slot("gpu2", "gpu", "worker-b", 24.0, Some("b-qwen-critic")),
        slot("gpu3", "gpu", "worker-c", 24.0, Some("c-deepseek-critic")),
    ];
    let req = PlanRequest {
        prompt: "Implement parser:\n```rust\nfn parse() {}\n```".into(),
        allow_chain: true,
        ..PlanRequest::default()
    };
    let plan = select_plan(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(plan.strategy, ExecutionStrategy::Chain);
    assert_eq!(plan.steps[1].model, "c-deepseek-critic");
    assert_eq!(
        plan.steps[1].critic_independence.as_deref(),
        Some("distinct_family")
    );

    // Without deepseek, distinct checkpoint beats same-base LoRA adapter.
    cfg.models.remove("c-deepseek-critic");
    let slots2 = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("qwen4")),
        slot("gpu1", "gpu", "worker-a", 24.0, Some("a-qwen4-lora")),
        slot("gpu2", "gpu", "worker-b", 24.0, Some("b-qwen-critic")),
    ];
    let plan2 = select_plan(&cfg, &slots2, &|_| true, &req).unwrap();
    assert_eq!(plan2.steps[1].model, "b-qwen-critic");
    assert_eq!(
        plan2.steps[1].critic_independence.as_deref(),
        Some("distinct_checkpoint")
    );
}

#[test]
fn balanced_mode_adaptively_chains_on_high_risk_or_warm_critic_and_skips_in_speed_mode() {
    let cfg = test_cfg();
    // 1. Warm secondary critic in Balanced mode -> auto-chains without allow_chain!
    let warm_slots = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("big-coder")),
        slot("gpu1", "gpu", "worker-a", 24.0, Some("big-critic")),
    ];
    let routine_req = PlanRequest {
        prompt: "Add helper:\n```rust\nfn fmt_ts() {}\n```".into(),
        allow_chain: false,
        ..PlanRequest::default()
    };
    let warm_plan = select_plan(&cfg, &warm_slots, &|_| true, &routine_req).unwrap();
    assert_eq!(warm_plan.strategy, ExecutionStrategy::Chain);
    assert_eq!(
        warm_plan.audit_trigger.as_deref(),
        Some("warm_zero_eviction_critic")
    );

    // 2. Speed profile suppresses automatic chaining even with warm critic.
    let speed_req = PlanRequest {
        optimize: Some(crate::config::OptimizationProfile::Speed),
        ..routine_req.clone()
    };
    let speed_plan = select_plan(&cfg, &warm_slots, &|_| true, &speed_req).unwrap();
    assert_eq!(speed_plan.strategy, ExecutionStrategy::SingleLarge);
    assert!(speed_plan.audit_trigger.is_none());

    // 3. Cold empty secondary slot: high-risk prompt auto-chains when ROI-positive,
    //    whereas routine prompt with high-confidence author stays SingleLarge.
    let dir = crate::kit::test_env::unique_temp_dir("locaility-strat-adaptive");
    std::fs::write(dir.join("config.json"), "{}").unwrap();
    let mut seeded_cfg = cfg.clone();
    seeded_cfg.source_path = Some(dir.join("config.json"));
    let conn = crate::scorecard::store::open_readwrite(&dir).unwrap();
    let base_fp =
        crate::scorecard::fingerprint::local_hardware_fingerprint(&seeded_cfg, &warm_slots[..1]);
    let arm_fp = crate::scorecard::fingerprint::compute_arm_fingerprint(
        &base_fp,
        crate::config::ExecutionMode::Gpu,
        &seeded_cfg.runtime,
        &seeded_cfg.runtime,
    );
    for _ in 0..25 {
        crate::scorecard::store::apply_task_outcome(
            &conn,
            &crate::scorecard::TaskOutcome {
                key: crate::scorecard::ScorecardKey::new(
                    "local",
                    &arm_fp,
                    "big-coder",
                    Tier::Large,
                ),
                local_passed: true,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms: Some(400.0),
                tok_s: Some(90.0),
                measured_wh: Some(0.02),
                is_bootstrap_seed: true,
                prior_source: None,
            },
            &seeded_cfg.router,
        )
        .unwrap();
    }
    drop(conn);
    crate::scorecard::cache::invalidate_state_dir(&dir);

    let cold_secondary_slots = vec![
        slot("gpu0", "gpu", "local", 24.0, Some("big-coder")),
        slot("gpu1", "gpu", "worker-a", 24.0, None),
    ];
    let routine_cold =
        select_plan(&seeded_cfg, &cold_secondary_slots, &|_| true, &routine_req).unwrap();
    assert_eq!(routine_cold.strategy, ExecutionStrategy::SingleLarge);

    let risky_req = PlanRequest {
        prompt:
            "Implement unsafe RwLock JWT HMAC auth validator:\n```rust\nunsafe fn verify() {}\n```"
                .into(),
        allow_chain: false,
        ..PlanRequest::default()
    };
    let risky_cold =
        select_plan(&seeded_cfg, &cold_secondary_slots, &|_| true, &risky_req).unwrap();
    assert_eq!(risky_cold.strategy, ExecutionStrategy::Chain);
    assert_eq!(
        risky_cold.audit_trigger.as_deref(),
        Some("high_risk_signals")
    );

    // 4. Degrading author model confidence below 0.88 triggers borderline_author_confidence.
    let conn2 = crate::scorecard::store::open_readwrite(&dir).unwrap();
    for _ in 0..8 {
        crate::scorecard::store::apply_task_outcome(
            &conn2,
            &crate::scorecard::TaskOutcome {
                key: crate::scorecard::ScorecardKey::new(
                    "local",
                    &arm_fp,
                    "big-coder",
                    Tier::Large,
                ),
                local_passed: false,
                cloud_reviews: 0,
                escalated_to_cloud: false,
                latency_ms: Some(900.0),
                tok_s: Some(40.0),
                measured_wh: Some(0.03),
                is_bootstrap_seed: false,
                prior_source: None,
            },
            &seeded_cfg.router,
        )
        .unwrap();
    }
    drop(conn2);
    crate::scorecard::cache::invalidate_state_dir(&dir);

    let borderline_plan =
        select_plan(&seeded_cfg, &cold_secondary_slots, &|_| true, &routine_req).unwrap();
    assert_eq!(borderline_plan.strategy, ExecutionStrategy::Chain);
    assert_eq!(
        borderline_plan.audit_trigger.as_deref(),
        Some("borderline_author_confidence")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lora_critic_enforces_base_plus_adapter_slot_memory_and_hot_mounts_when_base_warm() {
    let mut cfg = Config::default();
    cfg.models.insert(
        "qwen4".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 20.0,
            roles: vec!["code".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "qwen".into(),
        ModelSpec {
            tier: Some("large".into()),
            memory_gib: 17.2,
            roles: vec!["critique".into()],
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "qwen-super-lora".into(),
        ModelSpec {
            adapter_of: Some("qwen".into()),
            tier: Some("large".into()),
            memory_gib: 2.52,
            size_gib: Some(0.47),
            roles: vec!["critique".into()],
            ..ModelSpec::default()
        },
    );

    let small_sec_slots = vec![
        slot("local-gpu", "gpu", "local", 22.0, Some("qwen4")),
        slot("worker-gpu", "gpu", "worker-a", 6.0, None),
    ];
    let no_swap_critic = crate::strategy::critic::select_distinct_critic(
        &cfg,
        &small_sec_slots,
        &|_| true,
        None,
        Some("qwen4"),
        Some("local-gpu"),
        Tier::Large,
        4096,
        false,
        false,
        2048,
        &BTreeMap::new(),
        None,
    );
    assert!(
        no_swap_critic.is_none(),
        "LoRA of 17.2 GiB base model must not fit a 6.0 GiB secondary slot"
    );

    let cold_empty_slots = vec![
        slot("local-gpu", "gpu", "local", 22.0, Some("qwen4")),
        slot("worker-gpu24", "gpu", "worker-a", 24.0, None),
    ];
    let mut lora_pref_cfg = cfg.clone();
    lora_pref_cfg.models.get_mut("qwen").unwrap().roles.clear();
    let cold_lora = crate::strategy::critic::select_distinct_critic(
        &lora_pref_cfg,
        &cold_empty_slots,
        &|_| true,
        None,
        Some("qwen4"),
        Some("local-gpu"),
        Tier::Large,
        4096,
        false,
        true,
        2048,
        &BTreeMap::new(),
        None,
    )
    .unwrap();
    assert!(
        cold_lora.est_load_s > 10.0,
        "cold LoRA load must charge base+adapter load time, got {:.2}s",
        cold_lora.est_load_s
    );
}
