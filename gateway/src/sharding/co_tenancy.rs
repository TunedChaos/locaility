// gateway/src/sharding/co_tenancy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mode A (single-node slots) and Mode B (`shard_nodes` pooled slots) hardware
//! mutual exclusion and idle-eviction helpers.

use std::sync::Arc;

use crate::scheduler::{evictable, Inner, Slot, SlotState, State};

pub(crate) fn slot_participating_nodes(slot: &Slot) -> Vec<String> {
    if !slot.shard_nodes.is_empty() {
        return slot.shard_nodes.clone();
    }
    vec![if slot.node.is_empty() {
        "local".to_string()
    } else {
        slot.node.clone()
    }]
}

pub(crate) fn collect_unavailable_slot_nodes(
    st: &State,
    slot: &Slot,
    down_fit_nodes: &mut Vec<String>,
) {
    for n in slot_participating_nodes(slot) {
        if (st.down_nodes.contains(&n) || st.disabled_nodes.contains(&n))
            && !down_fit_nodes.contains(&n)
        {
            down_fit_nodes.push(n);
        }
    }
}

pub(crate) fn unavailable_fit_error(
    st: &State,
    mem: f64,
    model: &str,
    down_fit_nodes: &[String],
) -> crate::error::GatewayError {
    let has_single_down = st.slots.iter().any(|s| {
        s.shard_nodes.is_empty()
            && s.memory_gib >= mem
            && down_fit_nodes.iter().any(|n| n == &s.node)
    });
    let has_sharded_down = st.slots.iter().any(|s| {
        !s.shard_nodes.is_empty()
            && s.memory_gib >= mem
            && s.shard_nodes.iter().any(|n| down_fit_nodes.contains(n))
    });
    if has_sharded_down && !has_single_down {
        crate::error::GatewayError::shard_node_unavailable(format!(
            "sharded model '{model}' requires unavailable shard node(s): {}",
            down_fit_nodes.join(", ")
        ))
    } else {
        crate::error::GatewayError::node_unavailable(format!(
            "model '{model}' fits only on unavailable node(s): {}",
            down_fit_nodes.join(", ")
        ))
    }
}

fn slot_uses_only_pure_cpu(slot: &Slot) -> bool {
    slot.shard_nodes.is_empty() && slot.device.eq_ignore_ascii_case("cpu")
}

/// True when `a` and `b` are distinct slots whose Mode A / Mode B placement
/// would double-book GPU VRAM (or CPU RAM when CPU sharding is active) on a
/// shared participating node.
pub(crate) fn slots_conflict_on_hardware(a: &Slot, b: &Slot) -> bool {
    if a.name == b.name || (a.shard_nodes.is_empty() && b.shard_nodes.is_empty()) {
        return false;
    }
    let a_nodes = slot_participating_nodes(a);
    let b_nodes = slot_participating_nodes(b);
    let shares_node = a_nodes.iter().any(|n| b_nodes.contains(n));
    if !shares_node {
        return false;
    }
    // Pure CPU Mode A slots on a GPU host only conflict when the sharded slot
    // explicitly draws CPU shards (`allow_cpu_shards` or `device == "cpu"`).
    if slot_uses_only_pure_cpu(a) && !b.allow_cpu_shards && !b.device.eq_ignore_ascii_case("cpu") {
        return false;
    }
    if slot_uses_only_pure_cpu(b) && !a.allow_cpu_shards && !a.device.eq_ignore_ascii_case("cpu") {
        return false;
    }
    true
}

fn same_or_compatible_hold(slot: &Slot, task: Option<&str>) -> bool {
    match (&slot.held_by, task) {
        (None, _) => true,
        (Some(held), Some(t)) => crate::scheduler::same_or_sibling_task(held, t),
        (Some(_), None) => false,
    }
}

/// True when `candidate` cannot be placed right now because a conflicting
/// Mode A or Mode B slot on one of its participating nodes is actively
/// `Loading`, `Unloading`, serving (`in_flight > 0`), `keep_warm`, queued,
/// or held by another task. Idle evictable Ready slots return `false` here
/// and are cleanly unloaded first by [`evict_conflicting_idle_slots`].
pub(crate) fn blocked_by_co_tenancy(st: &State, candidate: &Slot, task: Option<&str>) -> bool {
    for other in &st.slots {
        if !slots_conflict_on_hardware(candidate, other) {
            continue;
        }
        if matches!(other.state, SlotState::Loading | SlotState::Unloading) || other.in_flight > 0 {
            return true;
        }
        if !same_or_compatible_hold(other, task) {
            return true;
        }
        if other.state == SlotState::Ready && (other.keep_warm || !evictable(st, other)) {
            return true;
        }
    }
    false
}

/// Before loading `target_idx`, atomically claim and unload any idle evictable
/// conflicting Mode A / Mode B slots on overlapping `shard_nodes` so remote
/// `/rpc/start` (or Mode A `/load`) sees reclaimed VRAM and zero loaded slots.
pub(crate) async fn evict_conflicting_idle_slots(inner: &Arc<Inner>, target_idx: usize) {
    let to_unload: Vec<(usize, Option<String>, String)> = {
        let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(target_snap_nodes) = st.slots.get(target_idx).map(|s| {
            (
                s.name.clone(),
                s.node.clone(),
                s.device.clone(),
                s.shard_nodes.clone(),
                s.allow_cpu_shards,
            )
        }) else {
            return;
        };
        let mut targets = Vec::new();
        for (idx, other) in st.slots.iter_mut().enumerate() {
            if idx == target_idx || other.state != SlotState::Ready || other.in_flight > 0 {
                continue;
            }
            if other.keep_warm || other.held_by.is_some() {
                continue;
            }
            // Check conflict against target snapshot fields.
            let target_is_sharded = !target_snap_nodes.3.is_empty();
            let other_is_sharded = !other.shard_nodes.is_empty();
            if !target_is_sharded && !other_is_sharded {
                continue;
            }
            let t_nodes = if target_is_sharded {
                target_snap_nodes.3.clone()
            } else {
                vec![if target_snap_nodes.1.is_empty() {
                    "local".to_string()
                } else {
                    target_snap_nodes.1.clone()
                }]
            };
            let o_nodes = slot_participating_nodes(other);
            if !t_nodes.iter().any(|n| o_nodes.contains(n)) {
                continue;
            }
            let t_pure_cpu = !target_is_sharded && target_snap_nodes.2.eq_ignore_ascii_case("cpu");
            let o_pure_cpu = slot_uses_only_pure_cpu(other);
            if t_pure_cpu && !other.allow_cpu_shards && !other.device.eq_ignore_ascii_case("cpu") {
                continue;
            }
            if o_pure_cpu
                && !target_snap_nodes.4
                && !target_snap_nodes.2.eq_ignore_ascii_case("cpu")
            {
                continue;
            }
            other.state = SlotState::Unloading;
            targets.push((idx, other.model.clone(), other.name.clone()));
        }
        targets
    };

    for (idx, prev_model, slot_name) in to_unload {
        crate::sched_admin::run_unload(Arc::clone(inner), idx, prev_model, slot_name).await;
    }
}
