// crates/locaility-server/src/sharding/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for Milestone 2 Mode B RPC-first `--tensor-split` & layer-range
//! planning, Mode A / Mode B scheduler mutual exclusion, and multi-node locks.

use std::sync::{Arc, RwLock};

use serde_json::json;

use super::split::{compute_shard_plan, derive_node_budget_from_hardware, NodeDeviceBudget};
use crate::config::{Config, ModelSpec, NodeConfig, SlotConfig};
use crate::control::locks::{compute_locks, matching_locks, LockScope};
use crate::controller::Controller;
use crate::hardware::{GpuInfo, HardwareInfo, GIB};
use crate::kit::test_env::unique_temp_dir;
use crate::resources::preset;
use crate::scheduler::{pick_slot, Scheduler, SlotState};
use crate::state::AppState;
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

pub(super) fn mk_node_cfg(url: &str, token_env: &str, node_id: Option<&str>) -> NodeConfig {
    let mut val = json!({
        "url": url,
        "token_env": token_env,
    });
    if let Some(id) = node_id {
        val["node_id"] = json!(id);
    }
    serde_json::from_value(val).unwrap()
}

#[test]
fn asymmetric_cluster_orders_remote_rpc_weights_first_and_local_gpus_last() {
    let budgets = vec![
        NodeDeviceBudget {
            node: "local".to_string(),
            is_remote: false,
            device: "gpu".to_string(),
            usable_gib: 24.0,
            per_device_gib: vec![24.0],
            cache_enabled: false,
        },
        NodeDeviceBudget {
            node: "worker-a".to_string(),
            is_remote: true,
            device: "gpu".to_string(),
            usable_gib: 8.0,
            per_device_gib: vec![8.0],
            cache_enabled: true,
        },
    ];
    let plan = compute_shard_plan(
        &budgets,
        24.0,
        Some(64),
        "sess-asymmetric-24-8".to_string(),
        &["127.0.0.1:45123".to_string()],
    )
    .expect("24 GiB model fits 32 GiB pooled VRAM");

    assert_eq!(plan.pooled_usable_gib, 32.0);
    // Upstream llama.cpp places remote RPC workers FIRST in model->devices and local GPUs LAST!
    assert_eq!(
        plan.tensor_split_arg, "6.00,18.00",
        "remote worker-a weight (6.00) must precede local GPU weight (18.00)"
    );
    assert_eq!(plan.rpc_arg, "127.0.0.1:45123");
    assert_eq!(plan.slices.len(), 2);
    assert_eq!(plan.slices[0].node, "local");
    assert_eq!(plan.slices[0].allocated_gib, 18.0);
    assert_eq!(plan.slices[0].share_pct, 75.0);
    assert_eq!(plan.slices[0].layer_start, Some(0));
    assert_eq!(plan.slices[0].layer_end, Some(47));
    assert_eq!(plan.slices[0].layer_count, Some(48));

    assert_eq!(plan.slices[1].node, "worker-a");
    assert_eq!(plan.slices[1].allocated_gib, 6.0);
    assert_eq!(plan.slices[1].share_pct, 25.0);
    assert_eq!(plan.slices[1].layer_start, Some(48));
    assert_eq!(plan.slices[1].layer_end, Some(63));
    assert_eq!(plan.slices[1].layer_count, Some(16));
    assert!(plan.slices[1].cache_enabled);

    // Multi-GPU local (2x 12 GiB) + 2 remote workers (8 GiB each): 4 tensor-split entries, RPC first!
    let multi = vec![
        NodeDeviceBudget {
            node: "local".to_string(),
            is_remote: false,
            device: "gpu".to_string(),
            usable_gib: 24.0,
            per_device_gib: vec![12.0, 12.0],
            cache_enabled: false,
        },
        NodeDeviceBudget {
            node: "worker-a".to_string(),
            is_remote: true,
            device: "gpu".to_string(),
            usable_gib: 8.0,
            per_device_gib: vec![8.0],
            cache_enabled: true,
        },
        NodeDeviceBudget {
            node: "worker-b".to_string(),
            is_remote: true,
            device: "gpu".to_string(),
            usable_gib: 8.0,
            per_device_gib: vec![8.0],
            cache_enabled: true,
        },
    ];
    let multi_plan = compute_shard_plan(
        &multi,
        20.0,
        Some(80),
        "sess-multi".to_string(),
        &["127.0.0.1:45001".into(), "127.0.0.1:45002".into()],
    )
    .expect("multi-gpu sharded plan");
    assert_eq!(multi_plan.tensor_split_arg, "4.00,4.00,6.00,6.00");

    // VRAM-only default vs allow_cpu_shards on a GPU host:
    let gpu_hw = HardwareInfo {
        ram_total_bytes: 64 * GIB,
        ram_available_bytes: 48 * GIB,
        gpus: vec![GpuInfo {
            vendor: "nvidia".into(),
            index: 0,
            name: "RTX".into(),
            vram_total_mib: 16384,
            vram_free_mib: 16384,
            unified: Some(false),
        }],
        gpu_count: 1,
        profile: "llamacpp-single".into(),
        ..HardwareInfo::default()
    };
    let res = preset("dedicated").unwrap();
    let default_slot = SlotConfig {
        shard_nodes: vec!["local".into(), "worker-a".into()],
        allow_cpu_shards: false,
        ..SlotConfig::default()
    };
    let b_vram =
        derive_node_budget_from_hardware("local", false, &gpu_hw, &res, &default_slot, false);
    assert_eq!(b_vram.device, "gpu");
    assert!(b_vram.usable_gib <= 16.0 && b_vram.usable_gib >= 15.0);

    // Pooled capacity shortfall returns HardwareCapacity (413):
    let err = compute_shard_plan(
        &budgets,
        40.0,
        Some(64),
        "sess-too-big".to_string(),
        &["127.0.0.1:45123".to_string()],
    )
    .expect_err("40 GiB must exceed 32 GiB pooled VRAM");
    assert!(err.is_hardware_capacity());
}

#[test]
fn scheduler_prefers_mode_a_single_node_and_enforces_mode_a_mode_b_mutual_exclusion() {
    let mut cfg = Config::default();
    cfg.nodes.insert(
        "worker-a".into(),
        mk_node_cfg(
            "http://127.0.0.1:18770",
            "LOCAILITY_NODE_TOKEN",
            Some("worker-a"),
        ),
    );
    cfg.slots = vec![
        SlotConfig {
            name: "local-gpu".into(),
            memory_gib: 16.0,
            ..SlotConfig::default()
        },
        SlotConfig {
            name: "worker-a-gpu".into(),
            node: Some("worker-a".into()),
            memory_gib: 16.0,
            ..SlotConfig::default()
        },
        SlotConfig {
            name: "cluster-sharded".into(),
            memory_gib: 32.0,
            shard_nodes: vec!["local".into(), "worker-a".into()],
            ..SlotConfig::default()
        },
    ];
    cfg.models.insert(
        "small-8b".into(),
        ModelSpec {
            memory_gib: 8.0,
            ..ModelSpec::default()
        },
    );
    cfg.models.insert(
        "giant-28b".into(),
        ModelSpec {
            memory_gib: 28.0,
            ..ModelSpec::default()
        },
    );

    let cfg_arc = Arc::new(RwLock::new(cfg.clone()));
    let sched = Scheduler::new(Arc::clone(&cfg_arc), Controller::Static);
    let caps = sched.node_capabilities();

    {
        let mut st = sched.inner.state.lock().unwrap();
        // 1. Small 8B model picks Mode A single-node slot, NEVER the sharded slot!
        let picked_small =
            pick_slot(&cfg, &caps, &st, "small-8b", None, &[]).expect("small-8b should fit");
        assert_ne!(
            st.slots[picked_small].name, "cluster-sharded",
            "single-node Mode A must outrank Mode B sharded slot for fitting models"
        );

        // 2. Oversized 28B model picks cluster-sharded!
        let picked_giant = pick_slot(&cfg, &caps, &st, "giant-28b", None, &[])
            .expect("giant-28b should fit cluster-sharded");
        assert_eq!(st.slots[picked_giant].name, "cluster-sharded");

        // 3. While cluster-sharded is Loading or busy (in_flight > 0) or held by another task,
        // Mode A slots on local and worker-a are blocked!
        st.slots[2].state = SlotState::Ready;
        st.slots[2].model = Some("giant-28b".into());
        st.slots[2].in_flight = 1;
        assert_eq!(
            pick_slot(&cfg, &caps, &st, "small-8b", None, &[]),
            None,
            "Mode A GPU slots on shard_nodes must be blocked while sharded slot has in_flight > 0"
        );

        // 4. Conversely, while worker-a-gpu is busy (in_flight > 0), cluster-sharded is blocked!
        st.slots[2].state = SlotState::Empty;
        st.slots[2].model = None;
        st.slots[2].in_flight = 0;
        st.slots[1].state = SlotState::Ready;
        st.slots[1].model = Some("small-8b".into());
        st.slots[1].in_flight = 1;
        assert_eq!(
            pick_slot(&cfg, &caps, &st, "giant-28b", None, &[]),
            None,
            "sharded slot must be blocked while participating worker-a Mode A slot is busy"
        );

        // 5. Once worker-a-gpu becomes idle (in_flight == 0, no hold), cluster-sharded becomes
        // placeable again so run_load can evict idle worker-a-gpu!
        st.slots[1].in_flight = 0;
        assert_eq!(
            pick_slot(&cfg, &caps, &st, "giant-28b", None, &[]),
            Some(2),
            "idle Mode A slot on worker-a must allow evict-then-shard placement"
        );
    }
}

#[tokio::test]
async fn control_locks_propagate_active_sharded_slot_to_all_participating_nodes() {
    let dir = unique_temp_dir("m2-shard-locks");
    let mut cfg = Config::default();
    cfg.nodes.insert(
        "worker-a".into(),
        mk_node_cfg(
            "http://127.0.0.1:18770",
            "LOCAILITY_NODE_TOKEN",
            Some("worker-a"),
        ),
    );
    cfg.nodes.insert(
        "worker-b".into(),
        mk_node_cfg(
            "http://127.0.0.1:18771",
            "LOCAILITY_NODE_TOKEN",
            Some("worker-b"),
        ),
    );
    cfg.slots = vec![SlotConfig {
        name: "cluster-sharded".into(),
        memory_gib: 48.0,
        shard_nodes: vec!["local".into(), "worker-a".into(), "worker-b".into()],
        ..SlotConfig::default()
    }];
    cfg.models.insert(
        "giant-40b".into(),
        ModelSpec {
            memory_gib: 40.0,
            ..ModelSpec::default()
        },
    );
    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = Scheduler::new(Arc::clone(&cfg_arc), Controller::Static);
    {
        let mut st = sched.inner.state.lock().unwrap();
        st.slots[0].state = SlotState::Loading;
        st.slots[0].model = Some("giant-40b".into());
    }
    let usage = Arc::new(UsageDb::new(&dir).unwrap());
    let holds = TaskHolds::new(&dir.join("locaility.db"), 900, 120, 120, 60, 5).unwrap();
    let app_state = AppState::new(cfg_arc, sched, Controller::Static, usage, holds, None);

    let locks = compute_locks(&app_state).await;
    assert!(!matching_locks(&[LockScope::LocalHost], &locks).is_empty());
    assert!(
        !matching_locks(&[LockScope::Node("worker-a".into())], &locks).is_empty(),
        "active sharded slot must lock worker-a: {locks:?}"
    );
    assert!(
        !matching_locks(&[LockScope::Node("worker-b".into())], &locks).is_empty(),
        "active sharded slot must lock worker-b: {locks:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
