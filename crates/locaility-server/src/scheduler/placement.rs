// crates/locaility-server/src/scheduler/placement.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dynamic per-subtask model placement, GPU/CPU execution splitting, multi-node
//! fleet water-filling scheduling, trusted LAN staging plans, and
//! download-approval guardrails (issue #48).

use std::collections::{BTreeMap, BTreeSet};

use crate::config::Config;
#[cfg(test)]
use crate::config::ModelSpec;
use crate::selector::SlotSnapshot;

#[path = "placement_fleet.rs"]
mod fleet;
#[path = "placement_leases.rs"]
mod leases;
#[path = "placement_types.rs"]
mod types;

use fleet::{
    constrained_order, find_cluster_source, node_has_model, pick_best_for_subtask, SlotBatchState,
    GEN_TOKENS, LAN_GIB_PER_S, SWAP_SECONDS_PER_GIB,
};
pub use leases::{now_ms, PlacementLeaseTracker, TemporaryLease};
#[cfg(test)]
use types::PlacementOverrides;
pub use types::{
    DownloadApproval, ModelInventoryEntry, NodeProfile, PlacementAction, PlacementPlan,
    PlacementRequest, StagingAction, SubtaskAssignment, SubtaskSpec,
};

fn round_1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Compute a hardware-aware, non-disruptive per-subtask placement plan across
/// `1..N` local GPU/CPU slots and healthy remote worker nodes.
pub fn compute_placement(
    cfg: &Config,
    slots: &[SlotSnapshot],
    nodes: &[NodeProfile],
    req: &PlacementRequest,
) -> Result<PlacementPlan, String> {
    let mut warnings: Vec<String> = Vec::new();
    let ov = req.overrides.as_ref();
    let allow_swap = ov.and_then(|o| o.allow_swap).unwrap_or(req.allow_swap);
    let allow_lan_stage = ov
        .and_then(|o| o.allow_lan_stage)
        .unwrap_or(req.allow_lan_stage);
    let global_allow_downgrade = ov
        .and_then(|o| o.allow_tier_downgrade)
        .unwrap_or(req.allow_tier_downgrade);
    let prefer_split = ov.and_then(|o| o.prefer_split).unwrap_or(true);
    let max_parallel = match ov.and_then(|o| o.max_parallel) {
        Some(0) => {
            warnings.push("override max_parallel=0 clamped to 1".to_string());
            1
        }
        Some(n) => n,
        None => slots.len().max(1),
    };

    // Build complete node profile map (supplied profiles plus implicit nodes from slots).
    let mut profiles: Vec<NodeProfile> = nodes.to_vec();
    for s in slots {
        let n = s.norm_node();
        if !profiles.iter().any(|p| p.name == n) {
            profiles.push(NodeProfile {
                name: n.to_string(),
                healthy: s.node_healthy,
                enabled: true,
                disk_free_gib: 100.0,
                disk_reserve_gib: 10.0,
                ..NodeProfile::default()
            });
        }
    }
    let profile_map: BTreeMap<String, &NodeProfile> =
        profiles.iter().map(|p| (p.name.clone(), p)).collect();
    let active_nodes: BTreeSet<String> = profiles
        .iter()
        .filter(|p| p.healthy && p.enabled)
        .map(|p| p.name.clone())
        .collect();
    let mode = if active_nodes.len() > 1 {
        "multi-node".to_string()
    } else {
        "single-device".to_string()
    };

    let subtasks: Vec<SubtaskSpec> = if !req.subtasks.is_empty() {
        req.subtasks.clone()
    } else if let Some(task) = req.task.clone() {
        vec![SubtaskSpec {
            id: "subtask-1".to_string(),
            role: "primary".to_string(),
            task: Some(task),
            parallelizable: false,
            ..SubtaskSpec::default()
        }]
    } else {
        return Err("placement request requires at least one subtask or task".to_string());
    };

    let plan_task_prefix = req
        .task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let order = constrained_order(&subtasks, cfg);
    let mut ordered_assignments: Vec<Option<SubtaskAssignment>> = vec![None; subtasks.len()];
    let mut staging_actions = Vec::new();
    let mut staged_dedup: BTreeSet<(String, String)> = BTreeSet::new();
    let mut download_approvals = Vec::new();
    let mut download_dedup: BTreeSet<(String, String)> = BTreeSet::new();
    let mut claimed_slots: BTreeSet<String> = BTreeSet::new();
    let mut batch_states: BTreeMap<String, SlotBatchState> = BTreeMap::new();
    let mut gpu_slots_used: BTreeSet<String> = BTreeSet::new();
    let mut cpu_slots_used: BTreeSet<String> = BTreeSet::new();
    let mut nodes_used: BTreeSet<String> = BTreeSet::new();

    for idx in order {
        let sub = &subtasks[idx];
        let allow_downgrade = global_allow_downgrade || sub.allow_tier_downgrade;

        let mut preferred_node = sub
            .preferred_node
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ref pn) = preferred_node {
            if !active_nodes.contains(pn) {
                warnings.push(format!(
                    "subtask '{}' preferred_node '{}' is unknown or unhealthy; ignoring override",
                    sub.id, pn
                ));
                preferred_node = None;
            }
        }
        let mut preferred_device = sub
            .preferred_device
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        if let Some(ref pd) = preferred_device {
            if !matches!(pd.as_str(), "gpu" | "hybrid" | "cpu" | "nvme" | "disk") {
                warnings.push(format!(
                    "subtask '{}' preferred_device '{}' is invalid (use gpu, hybrid, cpu, or nvme); ignoring override",
                    sub.id, pd
                ));
                preferred_device = None;
            }
        }

        let can_open_new_slot =
            prefer_split && sub.parallelizable && claimed_slots.len() < max_parallel;

        let Some(picked) = pick_best_for_subtask(
            cfg,
            slots,
            &profiles,
            &profile_map,
            &active_nodes,
            sub,
            allow_swap,
            allow_lan_stage,
            allow_downgrade,
            can_open_new_slot,
            &claimed_slots,
            &batch_states,
            preferred_node.as_deref(),
            preferred_device.as_deref(),
            &mut warnings,
        )?
        else {
            continue;
        };

        if picked.tier_downgraded && allow_downgrade {
            warnings.push(format!(
                "subtask '{}' downgraded from '{}' to '{}' tier",
                sub.id,
                picked.min_tier.as_str(),
                picked.model_tier.as_str()
            ));
        }

        let best = &slots[picked.slot_idx];
        let model = picked.model;
        let size_gib = picked.size_gib;
        let need_mem = picked.need_mem;
        let spec = cfg.models.get(&model);
        let target_node = best.norm_node().to_string();
        let target_profile = profile_map.get(&target_node).copied();
        let has_inventory_tracking = target_profile.is_some_and(|p| !p.installed_models.is_empty())
            || profiles.iter().any(|p| !p.installed_models.is_empty());
        let target_installed = !has_inventory_tracking
            || target_profile
                .and_then(|p| node_has_model(p, &model))
                .is_some();

        let prev_batch = batch_states.get(&best.name);
        let effective_warm = if let Some(bm) = prev_batch.and_then(|b| b.assigned_model.as_deref())
        {
            bm == model
        } else {
            best.ready && best.model.as_deref() == Some(model.as_str())
        };
        let empty_unclaimed =
            prev_batch.is_none_or(|b| b.assigned_count == 0) && best.model.is_none();
        let idle_unclaimed = prev_batch.is_none_or(|b| b.assigned_count == 0) && !best.is_busy();

        let action;
        let mut estimated_swap_s = 0.0;
        let mut estimated_transfer_s = 0.0;
        let reason;

        if !target_installed {
            if let Some((src_profile, src_entry)) =
                find_cluster_source(&profiles, &model, &target_node)
            {
                let disk_free = target_profile.map(|p| p.disk_free_gib).unwrap_or(0.0);
                let disk_res = target_profile.map(|p| p.disk_reserve_gib).unwrap_or(10.0);
                let usable_disk = (disk_free - disk_res).max(0.0);
                if allow_lan_stage && usable_disk >= size_gib {
                    estimated_transfer_s = round_1(size_gib / LAN_GIB_PER_S);
                    estimated_swap_s = round_1(size_gib * SWAP_SECONDS_PER_GIB);
                    action = PlacementAction::LanStageAndLoad;
                    reason = format!(
                        "stage '{model}' over trusted LAN from '{}' to '{}' ({size_gib:.1} GiB, usable disk {usable_disk:.1} GiB)",
                        src_profile.name, target_node
                    );
                    if staged_dedup.insert((model.clone(), target_node.clone())) {
                        staging_actions.push(StagingAction {
                            model: model.clone(),
                            source_node: src_profile.name.clone(),
                            target_node: target_node.clone(),
                            size_gib: round_1(size_gib),
                            checksum_sha256: src_entry.checksum_sha256.clone(),
                            target_disk_free_gib: round_1(disk_free),
                            target_usable_disk_gib: round_1(usable_disk),
                        });
                    }
                } else {
                    action = PlacementAction::ApprovalRequired;
                    reason = if !allow_lan_stage {
                        format!(
                            "model '{model}' is installed on '{}' but not on '{target_node}'; enable allow_lan_stage to copy over LAN",
                            src_profile.name
                        )
                    } else {
                        format!(
                            "insufficient usable disk on '{target_node}' ({usable_disk:.1} GiB < {size_gib:.1} GiB) for LAN staging"
                        )
                    };
                }
            } else {
                action = PlacementAction::ApprovalRequired;
                reason = format!(
                    "model '{model}' is not installed on any cluster node; explicit user download approval required"
                );
                let disk_free = target_profile.map(|p| p.disk_free_gib).unwrap_or(0.0);
                if download_dedup.insert((model.clone(), target_node.clone())) {
                    download_approvals.push(DownloadApproval {
                        model: model.clone(),
                        repo: spec.and_then(|s| s.source.clone()),
                        estimated_download_gib: round_1(size_gib),
                        estimated_memory_gib: round_1(need_mem),
                        target_node: target_node.clone(),
                        target_disk_free_gib: round_1(disk_free),
                        requires_user_approval: true,
                        reason: "internet downloads are never started automatically; confirm via llm-find get --download".to_string(),
                    });
                }
            }
        } else if effective_warm
            && (best.in_flight + prev_batch.map_or(0, |b| b.assigned_count))
                < best.max_concurrency.max(1)
        {
            action = PlacementAction::ReuseWarm;
            reason = format!(
                "reuse warm '{}' slot '{}' on '{}' ({})",
                model, best.name, target_node, best.device
            );
        } else if empty_unclaimed {
            action = PlacementAction::LoadEmpty;
            estimated_swap_s = round_1(size_gib * SWAP_SECONDS_PER_GIB);
            reason = format!(
                "load '{model}' into empty {} slot '{}' on '{}'",
                best.device, best.name, target_node
            );
        } else if idle_unclaimed && allow_swap {
            action = PlacementAction::ReassignIdle;
            estimated_swap_s = round_1(size_gib * SWAP_SECONDS_PER_GIB);
            reason = format!(
                "temporarily reassign idle {} slot '{}' on '{}' to '{model}'",
                best.device, best.name, target_node
            );
        } else {
            action = PlacementAction::ReuseWarm;
            reason = format!(
                "queue behind '{}' on slot '{}' on '{}' (tier floor '{}' preserved)",
                model,
                best.name,
                target_node,
                picked.min_tier.as_str()
            );
        }

        let gen_s = GEN_TOKENS / picked.tok_s.max(1.0);
        let step_work_s = estimated_swap_s + estimated_transfer_s + gen_s;
        {
            let entry = batch_states.entry(best.name.clone()).or_default();
            entry.assigned_count += 1;
            entry.assigned_model = Some(model.clone());
            entry.accumulated_s += step_work_s;
        }

        claimed_slots.insert(best.name.clone());
        nodes_used.insert(target_node.clone());
        if best.device.eq_ignore_ascii_case("cpu") {
            cpu_slots_used.insert(best.name.clone());
        } else {
            gpu_slots_used.insert(best.name.clone());
        }

        ordered_assignments[idx] = Some(SubtaskAssignment {
            subtask_id: sub.id.clone(),
            task_id: plan_task_prefix.map(|p| format!("{p}:{}", sub.id)),
            role: sub.role.clone(),
            min_tier: picked.min_tier.as_str().to_string(),
            model,
            node: target_node,
            device: best.device.to_ascii_lowercase(),
            slot: best.name.clone(),
            action,
            estimated_swap_s,
            estimated_transfer_s,
            estimated_tok_s: round_1(picked.tok_s),
            estimated_total_s: round_1(picked.eta_s),
            memory_gib: round_1(need_mem),
            reason,
        });
    }

    let assignments: Vec<SubtaskAssignment> = ordered_assignments.into_iter().flatten().collect();

    let split_strategy = if nodes_used.len() > 1 {
        "multi-node-split"
    } else if !gpu_slots_used.is_empty() && !cpu_slots_used.is_empty() {
        "gpu-cpu-split"
    } else if gpu_slots_used.len() > 1 {
        "multi-gpu"
    } else {
        "single-slot"
    };

    let mut per_slot_time: BTreeMap<&str, f64> = BTreeMap::new();
    let mut serial_time = 0.0f64;
    for a in &assignments {
        let conc = slots
            .iter()
            .find(|s| s.name == a.slot)
            .map(|s| s.max_concurrency.max(1) as f64)
            .unwrap_or(1.0);
        let gen_s = GEN_TOKENS / a.estimated_tok_s.max(1.0);
        let step_s = a.estimated_swap_s + a.estimated_transfer_s + gen_s;
        serial_time += step_s;
        *per_slot_time.entry(a.slot.as_str()).or_insert(0.0) += step_s / conc;
    }
    let parallel_time = per_slot_time.values().copied().fold(0.0_f64, f64::max);
    let estimated_speedup = if parallel_time > 0.0 {
        round_1((serial_time / parallel_time).max(1.0))
    } else {
        1.0
    };

    Ok(PlacementPlan {
        mode,
        split_strategy: split_strategy.to_string(),
        assignments,
        staging_actions,
        download_approvals_required: download_approvals,
        override_warnings: warnings,
        parallel_slots_used: claimed_slots.len(),
        estimated_speedup,
    })
}

#[cfg(test)]
#[path = "placement_tests.rs"]
mod tests;
