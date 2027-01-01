// gateway/src/strategy_tests.rs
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
