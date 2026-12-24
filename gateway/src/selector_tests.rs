// gateway/src/selector_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for swap-aware model selection, extracted from selector.rs to
//! keep that file under the 750-line limit. Wired in via
//! #[path = "selector_tests.rs"].
use super::*;
use crate::config::{Config, SlotConfig};
use crate::kit::test_env::{lock_env, EnvGuard};

/// Pin the app-guard process scan and state dir so select_model tests are
/// deterministic regardless of what runs on the host or what the real user
/// config says. `LOCAILITY_TEST_PROCESSES` is injected (pass "[]" for no
/// apps) and `LOCAILITY_STATE` points at an empty temp dir so the builtin
/// profiles and the default app_aware=true apply. Returns the guards in
/// lock-first order so env vars restore before the lock releases (locals
/// drop in reverse declaration order).
fn app_test_env(
    procs_json: &str,
) -> (
    std::sync::MutexGuard<'static, ()>,
    crate::kit::test_env::EnvGuard,
    crate::kit::test_env::EnvGuard,
) {
    let lock = lock_env();
    let procs_guard = EnvGuard::set("LOCAILITY_TEST_PROCESSES", procs_json);
    let state_dir = crate::kit::test_env::unique_temp_dir("locaility-selector-test");
    let state_guard = EnvGuard::set("LOCAILITY_STATE", &state_dir);
    (lock, procs_guard, state_guard)
}

fn mk_spec(source: &str, mem: f64, tags: &[&str]) -> ModelSpec {
    ModelSpec {
        source: Some(source.to_string()),
        memory_gib: mem,
        tags: tags.iter().map(|s| s.to_string()).collect(),
        ..ModelSpec::default()
    }
}

fn base_cfg() -> Config {
    let mut cfg = Config {
        slots: vec![SlotConfig {
            name: "slot1".into(),
            memory_gib: 20.4,
            ..SlotConfig::default()
        }],
        ..Config::default()
    };
    cfg.models.insert(
        "small-7b".into(),
        mk_spec(
            "Qwen/Qwen2.5-7B-Instruct-GGUF:Q4_K_M",
            5.5,
            &["triage", "summarize"],
        ),
    );
    cfg.models.insert(
        "qwen4".into(),
        mk_spec(
            "unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS",
            18.5,
            &["code", "reasoning", "triage"],
        ),
    );
    cfg
}

#[test]
fn infers_tiers_from_explicit_params_name_and_memory() {
    assert_eq!(
        infer_tier(
            "qwen4",
            &mk_spec("unsloth/Qwen4-35B-A3B-GGUF:IQ4_XS", 18.0, &[])
        ),
        Tier::Large
    );
    assert_eq!(
        infer_tier("fast", &mk_spec("org/Gemma-3-12B-GGUF:Q4_K_M", 8.0, &[])),
        Tier::Small
    );
    let mut ov = mk_spec("org/Custom-70B-GGUF", 4.0, &[]);
    ov.tier = Some("small".into());
    assert_eq!(infer_tier("custom", &ov), Tier::Small);
}

#[test]
fn single_slot_reuses_warm_large_model_unless_allow_swap() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        memory_gib: 20.4,
        model: Some("qwen4".into()),
        ready: true,
        device: "gpu".into(),
        ..SlotSnapshot::default()
    }];
    let reuse = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(reuse.model, "qwen4");
    assert!(!reuse.would_swap);

    let swap = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            allow_swap: true,
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(swap.model, "small-7b");
    assert!(swap.would_swap);
}

#[test]
fn empty_slot_after_unload_picks_small_model_for_triage() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        memory_gib: 20.4,
        model: None,
        ready: false,
        device: "gpu".into(),
        ..SlotSnapshot::default()
    }];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("log".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(pick.model, "small-7b");
    assert_eq!(pick.tier, Tier::Small);
    assert!(!pick.would_swap);
}

#[test]
fn multi_slot_prefers_warm_small_for_triage_and_warm_large_for_code() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    let slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            model: Some("qwen4".into()),
            ready: true,
            device: "gpu".into(),
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot2".into(),
            memory_gib: 8.0,
            model: Some("small-7b".into()),
            ready: true,
            device: "gpu".into(),
            ..SlotSnapshot::default()
        },
    ];
    let triage = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(triage.model, "small-7b");
    assert_eq!(triage.loaded_slot.as_deref(), Some("slot2"));
    assert!(!triage.would_swap);

    let code = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(code.model, "qwen4");
    assert_eq!(code.loaded_slot.as_deref(), Some("slot1"));
}

#[test]
fn no_apps_picks_large_model_for_code() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        memory_gib: 20.4,
        model: None,
        ready: false,
        device: "gpu".into(),
        ..SlotSnapshot::default()
    }];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    // No heavy app: the full 20.4 GiB slot is the budget, so the 18.5 GiB
    // large model wins and no app-guard note is added.
    assert_eq!(pick.model, "qwen4");
    assert!(
        !pick.reason.contains("app guard"),
        "unexpected: {}",
        pick.reason
    );
}

#[test]
fn app_guard_budget_downsizes_and_annotates() {
    let (_l, _p, _s) =
        app_test_env(r#"[{"pid":1,"name":"blender","cmdline":"blender","rss_gib":2.0}]"#);
    let cfg = base_cfg();
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        memory_gib: 20.4,
        model: None,
        ready: false,
        device: "gpu".into(),
        ..SlotSnapshot::default()
    }];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    // Active Blender holds 2.0 GiB VRAM, so the budget drops to 18.4 GiB and
    // the 18.5 GiB model no longer fits; the selector downsizes and the
    // reason explains the reduction.
    assert_eq!(pick.model, "small-7b");
    assert!(
        pick.reason
            .contains("app guard: budget reduced to 18.4 GiB VRAM"),
        "unexpected: {}",
        pick.reason
    );
    assert!(
        pick.reason.contains("blender (active"),
        "unexpected: {}",
        pick.reason
    );
}

#[test]
fn explicit_memory_budget_filters_without_app_note() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        memory_gib: 20.4,
        model: None,
        ready: false,
        device: "gpu".into(),
        ..SlotSnapshot::default()
    }];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            memory_budget_gib: Some(10.0),
            ..PickRequest::default()
        },
    )
    .unwrap();
    // An explicit budget overrides the app-guard derivation: the 18.5 GiB
    // model is filtered out, but since this budget was not derived from an
    // app scan, no app-guard note is appended.
    assert_eq!(pick.model, "small-7b");
    assert!(
        !pick.reason.contains("app guard"),
        "unexpected: {}",
        pick.reason
    );
}

#[test]
fn parse_auto_target_handles_plain_task_and_tier() {
    assert_eq!(parse_auto_target("qwen4"), None);
    assert_eq!(parse_auto_target("auto"), Some((None, None)));
    assert_eq!(
        parse_auto_target("auto:triage"),
        Some((Some("triage".into()), None))
    );
    assert_eq!(
        parse_auto_target("auto:small"),
        Some((None, Some(Tier::Small)))
    );
}

#[test]
fn small_task_prefers_empty_cpu_slot_over_warm_gpu_slot() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    // Hybrid layout: a warm large GPU model plus an empty dedicated CPU
    // slot. A triage task must route to the CPU slot and leave the warm
    // GPU model alone (issue #27).
    let slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            model: Some("qwen4".into()),
            ready: true,
            device: "gpu".into(),
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot2".into(),
            memory_gib: 8.0,
            model: None,
            ready: false,
            device: "cpu".into(),
            ..SlotSnapshot::default()
        },
    ];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    // The CPU slot fits small-7b (5.5 GiB), so triage goes there instead
    // of swapping out the warm GPU model.
    assert_eq!(pick.model, "small-7b");
    assert_eq!(pick.tier, Tier::Small);
    assert!(!pick.would_swap);
    assert!(
        pick.reason.contains("CPU slot"),
        "unexpected: {}",
        pick.reason
    );
}

#[test]
fn large_task_ignores_cpu_slot_and_uses_gpu_slot() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    let slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            memory_gib: 20.4,
            model: None,
            ready: false,
            device: "gpu".into(),
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot2".into(),
            memory_gib: 8.0,
            model: None,
            ready: false,
            device: "cpu".into(),
            ..SlotSnapshot::default()
        },
    ];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    // A code task is a Large tier: the small CPU slot must not take it.
    assert_eq!(pick.model, "qwen4");
    assert_eq!(pick.tier, Tier::Large);
}

#[test]
fn busy_primary_slot_spills_to_idle_worker_warm_and_empty_slots() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = base_cfg();
    cfg.models.insert(
        "coder-worker".into(),
        mk_spec("org/Coder-32B-GGUF:Q4_K_M", 18.0, &["code"]),
    );

    // Case 1: primary slot1 (local) is saturated, worker-a slot2 is warm and idle.
    let slots_warm = vec![
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            memory_gib: 20.4,
            model: Some("qwen4".into()),
            ready: true,
            in_flight: 1,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot2".into(),
            node: "worker-a".into(),
            memory_gib: 20.4,
            model: Some("coder-worker".into()),
            ready: true,
            in_flight: 0,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
    ];
    let pick = select_model(
        &cfg,
        &slots_warm,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(pick.model, "coder-worker");
    assert_eq!(pick.node.as_deref(), Some("worker-a"));
    assert_eq!(pick.slot.as_deref(), Some("slot2"));
    assert_eq!(pick.loaded_slot.as_deref(), Some("slot2"));
    assert!(!pick.busy);
    assert!(pick.parallel_ready);
    assert!(!pick.would_swap);

    // Case 2: primary slot1 (local) is saturated, worker-a slot2 is empty and fits coder-worker.
    let slots_empty = vec![
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            memory_gib: 20.4,
            model: Some("qwen4".into()),
            ready: true,
            in_flight: 1,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot2".into(),
            node: "worker-a".into(),
            memory_gib: 20.4,
            model: None,
            ready: false,
            in_flight: 0,
            max_concurrency: 2,
            ..SlotSnapshot::default()
        },
    ];
    let pick2 = select_model(
        &cfg,
        &slots_empty,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(pick2.model, "coder-worker");
    assert_eq!(pick2.node.as_deref(), Some("worker-a"));
    assert_eq!(pick2.slot.as_deref(), Some("slot2"));
    assert_eq!(pick2.loaded_slot, None);
    assert_eq!(pick2.in_flight, 0);
    assert_eq!(pick2.max_concurrency, 2);
    assert!(!pick2.busy);
    assert!(pick2.parallel_ready);
    assert!(!pick2.would_swap);
}

#[test]
fn busy_single_slot_reuses_warm_model_without_thrashing() {
    let (_l, _p, _s) = app_test_env("[]");
    let cfg = base_cfg();
    let slots = vec![SlotSnapshot {
        name: "slot1".into(),
        node: "local".into(),
        memory_gib: 20.4,
        model: Some("qwen4".into()),
        ready: true,
        in_flight: 1,
        max_concurrency: 1,
        ..SlotSnapshot::default()
    }];
    let reuse = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(reuse.model, "qwen4");
    assert_eq!(reuse.node.as_deref(), Some("local"));
    assert_eq!(reuse.slot.as_deref(), Some("slot1"));
    assert_eq!(reuse.in_flight, 1);
    assert_eq!(reuse.max_concurrency, 1);
    assert!(reuse.busy);
    assert!(!reuse.parallel_ready);
    assert!(!reuse.would_swap);
}

#[test]
fn unhealthy_node_is_excluded_when_healthy_candidate_exists() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = base_cfg();
    let mut pinned_worker = mk_spec("org/Worker-32B-GGUF:Q4_K_M", 18.0, &["code"]);
    pinned_worker.pin = Some(serde_json::json!("node:worker-down"));
    cfg.models.insert("worker-32b".into(), pinned_worker);

    let slots = vec![
        SlotSnapshot {
            name: "slot-w".into(),
            node: "worker-down".into(),
            memory_gib: 24.0,
            model: Some("worker-32b".into()),
            ready: true,
            node_healthy: false,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            memory_gib: 20.4,
            model: None,
            ready: false,
            node_healthy: true,
            ..SlotSnapshot::default()
        },
    ];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("code".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(pick.model, "qwen4");
    assert_eq!(pick.node.as_deref(), Some("local"));
    assert_eq!(pick.slot.as_deref(), Some("slot1"));
    assert!(pick.parallel_ready);
}

#[test]
fn model_pins_slot_node_and_tag_are_strictly_enforced() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = Config::default();
    let mut tagged = mk_spec("org/Tagged-7B-GGUF:Q4_K_M", 5.0, &["triage"]);
    tagged.pin = Some(serde_json::json!("tag:fast-pool"));
    cfg.models.insert("tagged-7b".into(), tagged);

    let mut local_only = mk_spec("org/Local-7B-GGUF:Q4_K_M", 5.0, &["triage"]);
    local_only.pin = Some(serde_json::json!("node:local"));
    cfg.models.insert("local-7b".into(), local_only);

    let slots = vec![
        SlotSnapshot {
            name: "slot1".into(),
            node: "local".into(),
            memory_gib: 16.0,
            model: Some("local-7b".into()),
            ready: true,
            in_flight: 1,
            max_concurrency: 1,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot2".into(),
            node: "worker-fast".into(),
            memory_gib: 16.0,
            model: None,
            ready: false,
            node_tags: vec!["fast-pool".into()],
            ..SlotSnapshot::default()
        },
    ];
    let pick = select_model(
        &cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .unwrap();
    assert_eq!(pick.model, "tagged-7b");
    assert_eq!(pick.node.as_deref(), Some("worker-fast"));
    assert_eq!(pick.slot.as_deref(), Some("slot2"));

    // A model whose pin matches no slot is never selected.
    let mut unreachable_cfg = Config::default();
    let mut impossible = mk_spec("org/Impossible-7B-GGUF:Q4_K_M", 5.0, &["triage"]);
    impossible.pin = Some(serde_json::json!("slot-missing"));
    unreachable_cfg
        .models
        .insert("impossible".into(), impossible);
    assert!(select_model(
        &unreachable_cfg,
        &slots,
        &|_| true,
        &PickRequest {
            task: Some("triage".into()),
            ..PickRequest::default()
        },
    )
    .is_err());
}

#[test]
fn selection_tie_breaking_and_json_shape_are_deterministic() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = Config::default();
    cfg.models.insert(
        "m-alpha".into(),
        mk_spec("org/Alpha-7B-GGUF:Q4_K_M", 5.0, &["triage"]),
    );
    cfg.models.insert(
        "m-beta".into(),
        mk_spec("org/Beta-7B-GGUF:Q4_K_M", 5.0, &["triage"]),
    );
    let slots = vec![
        SlotSnapshot {
            name: "slot-b".into(),
            node: "worker-b".into(),
            memory_gib: 12.0,
            model: Some("m-beta".into()),
            ready: true,
            ..SlotSnapshot::default()
        },
        SlotSnapshot {
            name: "slot-a".into(),
            node: "worker-a".into(),
            memory_gib: 12.0,
            model: Some("m-alpha".into()),
            ready: true,
            ..SlotSnapshot::default()
        },
    ];
    let req = PickRequest {
        task: Some("triage".into()),
        ..PickRequest::default()
    };
    let p1 = select_model(&cfg, &slots, &|_| true, &req).unwrap();
    let p2 = select_model(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(p1.model, "m-alpha");
    assert_eq!(p1.slot.as_deref(), Some("slot-a"));
    assert_eq!(p1.node.as_deref(), Some("worker-a"));
    assert_eq!(
        serde_json::to_value(&p1).unwrap(),
        serde_json::to_value(&p2).unwrap()
    );
    let json = serde_json::to_value(&p1).unwrap();
    for key in [
        "model",
        "tier",
        "loaded_slot",
        "would_swap",
        "reason",
        "node",
        "slot",
        "in_flight",
        "max_concurrency",
        "busy",
        "parallel_ready",
    ] {
        assert!(json.get(key).is_some(), "missing key {key}: {json}");
    }
}

#[test]
fn disk_offload_models_are_skipped_by_auto_pick_unless_sole_option() {
    let (_l, _p, _s) = app_test_env("[]");
    let mut cfg = Config::default();
    cfg.models.insert(
        "resident-14b".into(),
        mk_spec("org/Coder-14B-GGUF:Q4_K_M", 10.0, &["coding"]),
    );
    let mut offload = mk_spec("org/Huge-70B-GGUF:Q4_K_M", 45.0, &["coding"]);
    offload.allow_disk_offload = true;
    cfg.models.insert("offload-70b".into(), offload.clone());
    let slots = vec![SlotSnapshot {
        name: "gpu0".into(),
        memory_gib: 16.0,
        ..SlotSnapshot::default()
    }];
    let req = PickRequest {
        task: Some("coding".into()),
        ..PickRequest::default()
    };
    let picked = select_model(&cfg, &slots, &|_| true, &req).unwrap();
    assert_eq!(picked.model, "resident-14b");

    let mut only_offload = Config::default();
    only_offload.models.insert("offload-70b".into(), offload);
    let fallback = select_model(&only_offload, &slots, &|_| true, &req).unwrap();
    assert_eq!(fallback.model, "offload-70b");
}
