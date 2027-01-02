// crates/locaility-server/src/scheduler/sched_nodes_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for the multi-node scheduling helpers (issue #1): the routing
//! map, dispatch ranking, and replica placement policies. Pure functions and
//! State-only checks; no network, no real addresses.

use super::*;
use crate::config::{Config, NodeConfig};
use crate::scheduler::{Slot, SlotState, State};
use std::collections::{HashMap, HashSet};

fn node_cfg(weight: f64, priority: i32, enabled: bool, tags: &[&str]) -> NodeConfig {
    NodeConfig {
        url: "http://192.0.2.10:8080".to_string(),
        uuid: None,
        token_env: "LOCAILITY_NODE_TOKEN".to_string(),
        timeout_s: 900.0,
        node_id: None,
        allow_plaintext: false,
        ca_cert: None,
        signing_key_env: None,
        tags: tags.iter().map(|t| t.to_string()).collect(),
        models: Vec::new(),
        weight,
        priority,
        enabled,
    }
}

fn cfg_with_nodes(nodes: BTreeMap<String, NodeConfig>) -> Config {
    Config {
        nodes,
        ..Default::default()
    }
}

fn slot(name: &str, node: &str, in_flight: usize, max_conc: usize) -> Slot {
    Slot {
        name: name.to_string(),
        uuid: crate::slot_identity::deterministic_uuid("slot", &format!("{node}:{name}")),
        node_uuid: crate::slot_identity::deterministic_uuid("node", node),
        role: "general".to_string(),
        node: node.to_string(),
        gpus: Vec::new(),
        memory_gib: 10.0,
        max_concurrency: max_conc,
        model: None,
        api_model: None,
        state: SlotState::Ready,
        in_flight,
        last_used: None,
        loaded_at: None,
        base_url: None,
        held_by: None,
        device: "gpu".to_string(),
        keep_warm: false,
        idle_timeout_s: None,
        last_error: None,
        last_agent: None,
        last_task: None,
        shard_nodes: Vec::new(),
        allow_cpu_shards: false,
        shard_plan: None,
    }
}

fn state(slots: Vec<Slot>) -> State {
    State {
        slots,
        queues: BTreeMap::new(),
        model_in_flight: HashMap::new(),
        down_nodes: HashSet::new(),
        disabled_nodes: HashSet::new(),
        node_routing: BTreeMap::new(),
        queued_cancels: HashMap::new(),
        running_requests: HashSet::new(),
    }
}

#[test]
fn routing_map_reads_node_metadata() {
    let mut nodes = BTreeMap::new();
    nodes.insert("a".to_string(), node_cfg(2.5, 3, true, &["gpu"]));
    nodes.insert("b".to_string(), node_cfg(0.0, -2, false, &[]));
    let cfg = cfg_with_nodes(nodes);
    let map = node_routing_map(&cfg);
    assert_eq!(map["a"].weight, 2.5);
    assert_eq!(map["a"].priority, 3);
    assert_eq!(map["b"].weight, 0.0);
    assert_eq!(map["b"].priority, -2);
    assert_eq!(node_tags(&cfg, "a"), vec!["gpu".to_string()]);
    assert!(node_tags(&cfg, "missing").is_empty());
}

#[test]
fn sync_populates_routing_and_disabled_nodes() {
    let mut nodes = BTreeMap::new();
    nodes.insert("a".to_string(), node_cfg(2.0, 1, true, &[]));
    nodes.insert("off".to_string(), node_cfg(1.0, 0, false, &[]));
    let cfg = cfg_with_nodes(nodes);
    let mut st = state(vec![]);
    sync_node_meta(&cfg, &mut st);
    assert_eq!(st.node_routing["a"].weight, 2.0);
    assert!(st.disabled_nodes.contains("off"));
    assert!(!st.disabled_nodes.contains("a"));
}

#[test]
fn dispatch_rank_orders_by_load_then_priority() {
    let mut nodes = BTreeMap::new();
    nodes.insert("heavy".to_string(), node_cfg(1.0, 0, true, &[]));
    nodes.insert("light".to_string(), node_cfg(1.0, 0, true, &[]));
    nodes.insert("high".to_string(), node_cfg(1.0, 10, true, &[]));
    let cfg = cfg_with_nodes(nodes);
    let mut st = state(vec![
        slot("s1", "heavy", 8, 10),
        slot("s2", "light", 1, 10),
        slot("s3", "high", 2, 10),
    ]);
    sync_node_meta(&cfg, &mut st);
    // Lower capacity-normalized load ratio ranks first; equal ratios break by
    // higher priority (returned priority is negated, so higher priority is lower).
    let (l1, p1) = dispatch_rank(&st, &st.slots[0]);
    let (l2, p2) = dispatch_rank(&st, &st.slots[1]);
    let (l3, p3) = dispatch_rank(&st, &st.slots[2]);
    assert!((l1 - 0.8).abs() < 1e-9);
    assert!((l2 - 0.1).abs() < 1e-9);
    assert!((l3 - 0.2).abs() < 1e-9);
    assert!(l1 > l2);
    assert_eq!(p1, 0);
    assert_eq!(p3, -10);
    assert!(p2 > p3); // light (priority 0) ranks after high (priority 10).
                      // A zero or negative weight is treated as 1.0, never as infinity.
    st.node_routing.get_mut("heavy").unwrap().weight = 0.0;
    let (l_heavy, _) = dispatch_rank(&st, &st.slots[0]);
    assert!((l_heavy - 0.8).abs() < 1e-9);
    st.node_routing.get_mut("heavy").unwrap().weight = -3.0;
    let (l_heavy, _) = dispatch_rank(&st, &st.slots[0]);
    assert!((l_heavy - 0.8).abs() < 1e-9);
}

#[test]
fn dispatch_rank_normalizes_by_max_concurrency() {
    // Slot A (max_concurrency 4, 2 active -> 0.5) beats Slot B (max_concurrency 1, 1 active -> 1.0).
    let st = state(vec![slot("a", "n1", 2, 4), slot("b", "n2", 1, 1)]);
    let (ra, _) = dispatch_rank(&st, &st.slots[0]);
    let (rb, _) = dispatch_rank(&st, &st.slots[1]);
    assert!((ra - 0.5).abs() < 1e-9);
    assert!((rb - 1.0).abs() < 1e-9);
    assert!(ra < rb);
}

#[test]
fn dispatch_rank_unknown_nodes_get_neutral_defaults() {
    let mut st = state(vec![slot("s1", "known", 4, 10), slot("s2", "ghost", 0, 10)]);
    st.node_routing.insert(
        "known".to_string(),
        NodeRouting {
            weight: 2.0,
            priority: 0,
        },
    );
    // known: 4 / (10 * 2.0) = 0.2. ghost: no routing entry, neutral
    // weight 1.0 and priority 0, so 0 / (10 * 1.0) = 0.0.
    let (known_load, _) = dispatch_rank(&st, &st.slots[0]);
    let (ghost_load, ghost_pri) = dispatch_rank(&st, &st.slots[1]);
    assert!((known_load - 0.2).abs() < 1e-9);
    assert_eq!(ghost_load, 0.0);
    assert_eq!(ghost_pri, 0);
}

#[test]
fn replica_spread_prefers_nodes_without_a_replica() {
    let mut st = state(vec![
        slot("s1", "a", 0, 10),
        slot("s2", "a", 0, 10),
        slot("s3", "b", 0, 10),
    ]);
    // Node "a" already runs a replica of "m" (s1 is Ready with the model).
    st.slots[0].model = Some("m".to_string());
    st.slots[0].state = SlotState::Ready;
    // spread: the slot on the node without a replica wins.
    let ord = replica_rank(&st, "spread", "m", &st.slots[1], &st.slots[2]);
    assert_eq!(ord, std::cmp::Ordering::Greater);
    // Loading slots also count as replicas.
    st.slots[0].state = SlotState::Loading;
    let ord = replica_rank(&st, "spread", "m", &st.slots[1], &st.slots[2]);
    assert_eq!(ord, std::cmp::Ordering::Greater);
    // A Ready slot of a different model does not count.
    st.slots[0].state = SlotState::Ready;
    st.slots[0].model = Some("other".to_string());
    let ord = replica_rank(&st, "spread", "m", &st.slots[1], &st.slots[2]);
    assert_eq!(ord, std::cmp::Ordering::Equal);
}

#[test]
fn replica_pack_prefers_nodes_with_a_replica() {
    let mut st = state(vec![
        slot("s1", "a", 0, 10),
        slot("s2", "a", 0, 10),
        slot("s3", "b", 0, 10),
    ]);
    st.slots[0].model = Some("m".to_string());
    // pack: the node that already runs a replica wins.
    let ord = replica_rank(&st, "pack", "m", &st.slots[1], &st.slots[2]);
    assert_eq!(ord, std::cmp::Ordering::Less);
}

#[test]
fn replica_prefer_local_then_weight_then_memory() {
    let mut st = state(vec![slot("s0", "local", 0, 10), slot("s1", "a", 0, 10)]);
    // prefer_local: the local node wins regardless of index.
    let ord = replica_rank(&st, "prefer_local", "m", &st.slots[1], &st.slots[0]);
    assert_eq!(ord, std::cmp::Ordering::Greater);
    let ord = replica_rank(&st, "prefer_local", "m", &st.slots[0], &st.slots[1]);
    assert_eq!(ord, std::cmp::Ordering::Less);

    // Weighted load ratio decides between remote nodes: "b" with weight 4
    // and no load beats "a" with weight 1 and load.
    st.slots[1].node = "b".to_string();
    st.node_routing.insert(
        "b".to_string(),
        NodeRouting {
            weight: 4.0,
            priority: 0,
        },
    );
    st.node_routing.insert(
        "a".to_string(),
        NodeRouting {
            weight: 1.0,
            priority: 0,
        },
    );
    st.slots[0].in_flight = 2; // local node carries load 2.0
    let ord = replica_rank(&st, "spread", "m", &st.slots[0], &st.slots[1]);
    assert_eq!(ord, std::cmp::Ordering::Greater); // local 2.0 > b 0.0

    // Memory is the final tie-break when load ratios tie.
    st.slots[0].in_flight = 0;
    st.slots[0].memory_gib = 5.0;
    st.slots[1].memory_gib = 20.0;
    let ord = replica_rank(&st, "spread", "m", &st.slots[0], &st.slots[1]);
    assert_eq!(ord, std::cmp::Ordering::Less);
}

#[test]
fn replica_unknown_policy_falls_back_to_spread() {
    let mut st = state(vec![
        slot("s1", "a", 0, 10),
        slot("s2", "a", 0, 10),
        slot("s3", "b", 0, 10),
    ]);
    st.slots[0].model = Some("m".to_string());
    let spread = replica_rank(&st, "spread", "m", &st.slots[1], &st.slots[2]);
    let unknown = replica_rank(&st, "quantum", "m", &st.slots[1], &st.slots[2]);
    assert_eq!(spread, unknown);
    assert_eq!(spread, std::cmp::Ordering::Greater);
}

#[test]
fn replica_rank_prefers_gpu_and_cpu_over_smaller_nvme_slot() {
    let mut s_nvme = slot("local-nvme", "local", 0, 20);
    s_nvme.device = "nvme".to_string();
    let mut s_cpu = slot("local-cpu", "local", 0, 26);
    s_cpu.device = "cpu".to_string();
    let mut s_gpu = slot("slot1", "local", 0, 20);
    s_gpu.device = "gpu".to_string();

    let st = state(vec![s_nvme, s_cpu, s_gpu]);
    assert_eq!(
        replica_rank(&st, "spread", "m", &st.slots[2], &st.slots[0]),
        std::cmp::Ordering::Less,
        "GPU slot1 must outrank NVMe local-nvme"
    );
    assert_eq!(
        replica_rank(&st, "spread", "m", &st.slots[1], &st.slots[0]),
        std::cmp::Ordering::Less,
        "CPU local-cpu (26G) must outrank NVMe local-nvme (20G) despite larger memory budget"
    );
}
