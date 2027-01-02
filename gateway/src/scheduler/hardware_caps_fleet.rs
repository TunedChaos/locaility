// gateway/src/scheduler/hardware_caps_fleet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Scheduler integration and fleet-wide live hardware capability probing
//! (shared by `scheduler`, `sched_admin`, `node_health`, `node_discovery`,
//! `cli_install`, and `doctor`; issue #60).

use crate::config::{Config, NodeConfig, SlotConfig};
use crate::hardware::HardwareInfo;
use crate::hardware_caps::{
    capability_from_info, evaluate_node_drift, probe_remote_hardware, DriftWarning,
    NodeCapabilities, NodeCapability,
};
use crate::resources::Reserves;

/// Effective slot memory in GiB after consulting verified live hardware
/// capabilities (falling back to the configured `slot.memory_gib` when no
/// verified probe exists for the node).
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
                &slot.device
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
        return pooled;
    }
    let same_dev = slots
        .iter()
        .filter(|s| {
            s.shard_nodes.is_empty()
                && s.node == slot.node
                && s.device.eq_ignore_ascii_case(&slot.device)
        })
        .count()
        .max(1);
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

/// True when another healthy, enabled, non-capacity-blocked slot besides
/// `exclude_idx` can serve `model` (used by `run_load` to decide whether to
/// fail over queued waiters after a permanent capacity error).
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

/// Evaluate configured drift for `node` against `cfg` and log only when the
/// warning set changes.
pub(crate) fn log_node_drift(
    caps: &NodeCapabilities,
    cfg: &Config,
    node: &str,
    cap: &NodeCapability,
) {
    let reserves = cfg.reserves();
    let node_slots: Vec<&SlotConfig> = cfg
        .slots
        .iter()
        .filter(|s| s.node.as_deref().unwrap_or("local") == node)
        .collect();
    let configured_profile = (node == "local")
        .then_some(cfg.profile.as_deref())
        .flatten();
    let warnings = evaluate_node_drift(node, configured_profile, &node_slots, cap, &reserves);
    caps.log_drift_if_changed(node, &warnings);
}

impl crate::scheduler::Scheduler {
    /// Shared handle to the coordinator's live per-node hardware capability store.
    pub fn node_capabilities(&self) -> std::sync::Arc<NodeCapabilities> {
        std::sync::Arc::clone(&self.inner.node_caps)
    }

    /// Record a freshly probed capability snapshot for `node` and wake waiters
    /// so upgraded capacity or cleared capacity blocks take effect at once.
    pub fn update_node_capability(&self, node: &str, cap: NodeCapability) {
        self.inner.node_caps.update(node, cap);
        self.inner.notify.notify_waiters();
    }
}

/// Aggregated result of probing live hardware across the local host and every
/// configured remote node (shared by `locaility install/update` and `doctor`).
#[derive(Debug, Clone, Default)]
pub struct FleetDriftReport {
    pub warnings: Vec<DriftWarning>,
    pub probe_errors: Vec<(String, String)>,
    pub probed_nodes: usize,
}

fn block_on_probe<F, T>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("runtime error: {e}"))
                .map(|rt| rt.block_on(fut))
        })
        .join()
        .map_err(|_| "hardware probe thread panicked".to_string())?
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("runtime error: {e}"))
            .map(|rt| rt.block_on(fut))
    }
}

/// Probe live hardware for the local host and all configured remote nodes,
/// comparing each node's configured slots and profile against live capacity.
pub fn probe_configured_nodes_drift(
    cfg: &Config,
    local_info: Option<&HardwareInfo>,
    timeout_s: f64,
) -> FleetDriftReport {
    let mut report = FleetDriftReport::default();
    let reserves = cfg.reserves();
    let local_slots: Vec<&SlotConfig> = cfg
        .slots
        .iter()
        .filter(|s| s.node.as_deref().unwrap_or("local") == "local")
        .collect();
    if !local_slots.is_empty() || cfg.profile.is_some() {
        let detected = match local_info {
            Some(info) => Ok(info.clone()),
            None => crate::hardware::cached_detect_info(),
        };
        match detected {
            Ok(info) => {
                report.probed_nodes += 1;
                let cap = capability_from_info(info);
                report.warnings.extend(evaluate_node_drift(
                    "local",
                    cfg.profile.as_deref(),
                    &local_slots,
                    &cap,
                    &reserves,
                ));
            }
            Err(e) => report.probe_errors.push(("local".to_string(), e)),
        }
    }
    if cfg.nodes.is_empty() {
        return report;
    }
    let remote_nodes: Vec<(String, NodeConfig)> = cfg
        .nodes
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let probed = block_on_probe(async move {
        let mut set = tokio::task::JoinSet::new();
        for (name, node) in remote_nodes {
            set.spawn(async move {
                let res = probe_remote_hardware(&name, &node, timeout_s).await;
                (name, res)
            });
        }
        let mut results = Vec::new();
        while let Some(joined) = set.join_next().await {
            if let Ok(item) = joined {
                results.push(item);
            }
        }
        results.sort_by(|a, b| a.0.cmp(&b.0));
        results
    });
    match probed {
        Ok(results) => {
            for (name, res) in results {
                match res {
                    Ok(cap) => {
                        report.probed_nodes += 1;
                        let node_slots: Vec<&SlotConfig> = cfg
                            .slots
                            .iter()
                            .filter(|s| s.node.as_deref() == Some(name.as_str()))
                            .collect();
                        report.warnings.extend(evaluate_node_drift(
                            &name,
                            None,
                            &node_slots,
                            &cap,
                            &reserves,
                        ));
                    }
                    Err(e) => report.probe_errors.push((name, e)),
                }
            }
        }
        Err(e) => report.probe_errors.push(("remote".to_string(), e)),
    }
    report
}
