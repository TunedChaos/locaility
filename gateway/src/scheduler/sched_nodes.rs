// gateway/src/scheduler/sched_nodes.rs
// Node routing metadata and the load-aware ranking helpers the scheduler
// uses (issue #1: distribute load across nodes on separate machines).
// Lives outside scheduler.rs, which is already over the line cap: the
// inherent impl block on Scheduler and the pub(crate) State fields keep
// visibility unchanged. Weighted dispatch ranks candidate slots by the
// node's weighted load ratio (node in-flight total / node weight, 0 or
// negative weights treated as 1.0), then node priority, then slot in-flight
// count. Replica placement policies ("spread" default, "pack",
// "prefer_local") decide which node receives a new replica when a model
// scales out. Single-node and loopback installs keep their exact old
// behavior: one node means every ratio and policy key ties, so the old
// smallest-memory / least-in-flight tie-breakers decide.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use crate::config::Config;
use crate::scheduler::{Slot, SlotState, State};

/// Per-node routing metadata mirrored into the scheduler state so ranking
/// never re-reads the config under the state mutex. Only the fields ranking
/// needs live here (weight, priority); tags are read straight from the config
/// by `node_tags` for pin matching.
#[derive(Debug, Clone, Default)]
pub(crate) struct NodeRouting {
    pub weight: f64,
    pub priority: i32,
}

impl NodeRouting {
    /// Weight <= 0 falls back to 1.0 so a missing or bogus value never
    /// starves a node of work.
    pub(crate) fn effective_weight(&self) -> f64 {
        if self.weight > 0.0 {
            self.weight
        } else {
            1.0
        }
    }
}

/// Build the routing map for a fresh scheduler state from the config.
pub(crate) fn node_routing_map(cfg: &Config) -> BTreeMap<String, NodeRouting> {
    cfg.nodes
        .iter()
        .map(|(name, node)| {
            (
                name.clone(),
                NodeRouting {
                    weight: node.weight,
                    priority: node.priority,
                },
            )
        })
        .collect()
}

/// The configured tags of one node; empty when the node is unknown or has
/// none. Backs "tag:<tag>" pins.
pub(crate) fn node_tags<'a>(cfg: &'a Config, node: &str) -> &'a [String] {
    match cfg.nodes.get(node) {
        Some(n) => n.tags.as_slice(),
        None => &[],
    }
}

/// True when a slot satisfies a model's optional `pin` rule: exact slot name,
/// `"node:<name>"`, `"device:cpu"`/`"device:gpu"`, or `"tag:<tag>"` against
/// either `extra_tags` (from a live snapshot) or `cfg.nodes[node].tags`.
/// Shared by scheduler placement and swap-aware model selection so pin
/// enforcement never drifts between the two.
pub(crate) fn pin_matches_slot(
    cfg: &Config,
    slot_name: &str,
    slot_node: &str,
    slot_device: &str,
    extra_tags: &[String],
    spec: Option<&crate::config::ModelSpec>,
) -> bool {
    let Some(pin) = spec.and_then(|m| m.pin.as_ref()) else {
        return true;
    };
    let pins: Vec<&str> = match pin {
        serde_json::Value::String(s) if !s.is_empty() => vec![s.as_str()],
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .collect(),
        _ => return true,
    };
    if pins.is_empty() {
        return true;
    }
    let norm_node = if slot_node.is_empty() {
        "local"
    } else {
        slot_node
    };
    let node_pin = format!("node:{norm_node}");
    let node_uuid = cfg.node_uuid(norm_node);
    let slot_uuid = cfg
        .slots
        .iter()
        .find(|s| s.name == slot_name)
        .and_then(|s| s.uuid.as_deref());
    let tags = if !extra_tags.is_empty() {
        extra_tags
    } else {
        node_tags(cfg, norm_node)
    };
    pins.iter().any(|&p| {
        p == slot_name
            || slot_uuid.is_some_and(|u| crate::slot_identity::matches_entity_ref(slot_name, u, p))
            || p == node_pin.as_str()
            || p.strip_prefix("node:").is_some_and(|np| {
                crate::slot_identity::matches_entity_ref(norm_node, &node_uuid, np)
            })
            || crate::device::pin_targets_device(p, slot_device)
            || p.strip_prefix("tag:")
                .is_some_and(|tag| tags.iter().any(|t| t == tag))
    })
}

/// Effective weight for `node` from mirrored routing metadata (default 1.0).
pub(crate) fn node_weight(st: &State, node: &str) -> f64 {
    st.node_routing
        .get(node)
        .map_or(1.0, NodeRouting::effective_weight)
}

/// Capacity-normalized utilization of a node across its enabled, healthy slots:
/// `sum(in_flight) / (sum(max_concurrency.max(1)) * node_weight)`.
pub(crate) fn load_ratio(st: &State, node: &str) -> f64 {
    if st.down_nodes.contains(node) || st.disabled_nodes.contains(node) {
        return 0.0;
    }
    let mut total_in_flight = 0usize;
    let mut total_concurrency = 0usize;
    for s in st.slots.iter().filter(|s| s.node == node) {
        total_in_flight += s.in_flight;
        total_concurrency += s.max_concurrency.max(1);
    }
    crate::lb::node_util(total_in_flight, total_concurrency, node_weight(st, node))
}

/// Capacity-normalized utilization of one slot:
/// `slot.in_flight / (slot.max_concurrency.max(1) * node_weight)`.
#[cfg(test)]
pub(crate) fn slot_load_ratio(st: &State, slot: &Slot) -> f64 {
    crate::lb::slot_util(
        slot.in_flight,
        slot.max_concurrency,
        node_weight(st, &slot.node),
    )
}

/// Refresh the node routing map and the disabled-node set from the live
/// config. Called at construction, after /admin/reload, and after discovery
/// so weight, priority, tags, and enabled changes take effect without a
/// restart.
pub(crate) fn sync_node_meta(cfg: &Config, st: &mut State) {
    st.node_routing = node_routing_map(cfg);
    st.disabled_nodes = cfg
        .nodes
        .iter()
        .filter(|(_, node)| !node.enabled)
        .map(|(name, _)| name.clone())
        .collect::<HashSet<String>>();
    for slot in &mut st.slots {
        slot.node_uuid = cfg.node_uuid(&slot.node);
    }
}

/// Dispatch rank of one candidate slot (issues #1, #78): lower sorts first.
/// Capacity-normalized slot utilization (`in_flight / (max_concurrency * weight)`)
/// comes first, then the node priority negated so higher priority wins ties.
#[cfg(test)]
pub(crate) fn dispatch_rank(st: &State, slot: &Slot) -> (f64, i32) {
    let priority = st.node_routing.get(&slot.node).map_or(0, |m| m.priority);
    (slot_load_ratio(st, slot), -priority)
}

/// True when the node already runs a replica of the model (a Ready or
/// Loading slot carrying it).
fn node_has_replica(st: &State, model: &str, node: &str) -> bool {
    st.slots.iter().any(|s| {
        s.node == node
            && s.model.as_deref() == Some(model)
            && (s.state == SlotState::Ready || s.state == SlotState::Loading)
    })
}

/// Replica placement comparator (issue #1): lower sorts first. Own-claimed
/// slots stay first; the callers apply that before this. `policy` is the
/// model's replica_policy:
/// - "spread" (default): prefer nodes without an existing replica, then the
///   least loaded node.
/// - "pack": prefer the node that already runs a replica, then the least
///   loaded node.
/// - "prefer_local": prefer the local node, then the least loaded node.
///
/// Unknown policy strings fall back to spread. Memory size is the final
/// tie-breaker so single-node installs keep the old smallest-memory choice.
pub(crate) fn replica_rank(st: &State, policy: &str, model: &str, a: &Slot, b: &Slot) -> Ordering {
    let has_replica = |node: &str| node_has_replica(st, model, node);
    let key = match policy {
        "pack" => (has_replica(&a.node), has_replica(&b.node)),
        "prefer_local" => (a.node == "local", b.node == "local"),
        _ => (!has_replica(&a.node), !has_replica(&b.node)),
    };
    key.1
        .cmp(&key.0)
        .then_with(|| load_ratio(st, &a.node).total_cmp(&load_ratio(st, &b.node)))
        .then_with(|| {
            crate::device::device_tier_rank(&a.device)
                .cmp(&crate::device::device_tier_rank(&b.device))
        })
        .then_with(|| a.memory_gib.total_cmp(&b.memory_gib))
        .then_with(|| {
            crate::slot_identity::prefix_priority_group(&a.name)
                .cmp(&crate::slot_identity::prefix_priority_group(&b.name))
        })
        .then_with(|| {
            crate::slot_identity::prefix_priority_group(&a.node)
                .cmp(&crate::slot_identity::prefix_priority_group(&b.node))
        })
}

/// Scheduler methods for node routing (issue #1). Inherent impl block: the
/// fields involved are pub(crate), same crate.
impl crate::scheduler::Scheduler {
    /// Refresh node routing metadata and the disabled-node set from the live
    /// config so routing changes take effect without a restart, then wake
    /// waiters so queued requests re-rank immediately.
    pub fn sync_node_meta(&self) {
        let cfg = self.inner.cfg.read().unwrap_or_else(|e| e.into_inner());
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        sync_node_meta(&cfg, &mut st);
        drop(st);
        drop(cfg);
        self.inner.notify.notify_waiters();
    }
}

#[cfg(test)]
#[path = "sched_nodes_tests.rs"]
mod tests;
