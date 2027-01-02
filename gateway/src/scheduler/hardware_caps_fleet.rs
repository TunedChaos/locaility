// gateway/src/scheduler/hardware_caps_fleet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Scheduler live hardware capability integration (`effective_slot_mem`,
//! `fits_model_live`, `has_other_fitting_slot`, and `Scheduler` capability
//! update accessors; issue #60).

use crate::config::Config;
use crate::hardware_caps::{NodeCapabilities, NodeCapability};
use crate::resources::Reserves;

pub(crate) fn effective_slot_mem(
    caps: &NodeCapabilities,
    reserves: &Reserves,
    slots: &[crate::scheduler::Slot],
    slot: &crate::scheduler::Slot,
) -> f64 {
    if !slot.shard_nodes.is_empty() {
        let mut pooled = 0.0f64;
        for n in &slot.shard_nodes {
            let Some(snap) = caps.get_snapshot(n).filter(|c| c.verified) else {
                return slot.memory_gib;
            };
            let dev = if slot.allow_cpu_shards || slot.device.eq_ignore_ascii_case("cpu") {
                "cpu"
            } else {
                "gpu"
            };
            let Some(b) =
                crate::hardware_caps::node_live_device_budget_gib(&snap.info, dev, reserves)
            else {
                return slot.memory_gib;
            };
            pooled += b;
        }
        return pooled.max(0.0);
    }
    let same_dev = slots
        .iter()
        .filter(|s| {
            s.shard_nodes.is_empty()
                && s.node == slot.node
                && s.device.eq_ignore_ascii_case(&slot.device)
        })
        .count();
    caps.effective_slot_memory_gib(
        &slot.node,
        &slot.device,
        slot.memory_gib,
        same_dev,
        reserves,
    )
}

/// Admission-time capacity check for one slot, returning `Err` when a prior
/// permanent capacity failure blocks `(slot.node, slot.device)` for `mem`
/// (even for `allow_disk_offload` models, preventing infinite failover loops),
/// or `Ok(false)` when `slot` cannot satisfy `mem` on `slot.device`.
pub(crate) fn slot_fits_admission(
    cfg: &Config,
    caps: &NodeCapabilities,
    reserves: &crate::resources::Reserves,
    slots: &[crate::scheduler::Slot],
    slot: &crate::scheduler::Slot,
    spec: Option<&crate::config::ModelSpec>,
    mem: f64,
) -> Result<bool, crate::resources::HardwareCapacityError> {
    if slot.shard_nodes.is_empty() {
        if let Some(cap_err) = caps.capacity_block_error(&slot.node, &slot.device, mem) {
            return Err(cap_err);
        }
    }
    let bypass_mem = spec.is_some_and(|m| m.bypasses_mem_cap(&cfg.runtime));
    Ok(bypass_mem || effective_slot_mem(caps, reserves, slots, slot) >= mem)
}

/// Live fit check for one slot: effective live memory fits `model`, the node
/// has no active permanent capacity block for that requirement, the model's
/// device target matches, and the model's pin allows the slot.
pub(crate) fn fits_model_live(
    cfg: &Config,
    caps: &NodeCapabilities,
    st: &crate::scheduler::State,
    slot: &crate::scheduler::Slot,
    model: &str,
) -> bool {
    let spec = cfg.models.get(model);
    let mem = cfg.model_mem(model);
    let blocked = slot.shard_nodes.is_empty() && caps.is_blocked_for(&slot.node, &slot.device, mem);
    if blocked {
        return false;
    }
    let bypass_mem = spec.is_some_and(|m| m.bypasses_mem_cap(&cfg.runtime));
    let mem_ok = if bypass_mem {
        true
    } else {
        let reserves = cfg.reserves();
        effective_slot_mem(caps, &reserves, &st.slots, slot) >= mem
    };
    mem_ok
        && spec.is_none_or(|m| crate::device::model_fits_device(&m.device, &slot.device))
        && crate::scheduler::allowed_by_pin(cfg, slot, spec)
}

pub(crate) fn has_other_fitting_slot(
    cfg: &Config,
    caps: &NodeCapabilities,
    st: &crate::scheduler::State,
    model: &str,
    exclude_idx: usize,
) -> bool {
    st.slots.iter().enumerate().any(|(idx, slot)| {
        idx != exclude_idx
            && crate::scheduler::placeable(st, slot, &[])
            && fits_model_live(cfg, caps, st, slot, model)
    })
}

impl crate::scheduler::Scheduler {
    pub fn node_capabilities(&self) -> std::sync::Arc<NodeCapabilities> {
        std::sync::Arc::clone(&self.inner.node_caps)
    }

    pub fn update_node_capability(&self, node: &str, cap: NodeCapability) {
        self.inner.node_caps.update(node, cap);
        self.inner.notify.notify_waiters();
    }
}
