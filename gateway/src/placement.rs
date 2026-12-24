// gateway/src/placement.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dynamic per-subtask model placement, GPU/CPU execution splitting, multi-node
//! scheduling, trusted LAN staging plans, and download-approval guardrails
//! (issue #48).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::{Config, ModelSpec};
use crate::selector::{self, PickRequest, SlotSnapshot, Tier};
use crate::strategy_history::ObservedThroughput;

const SWAP_SECONDS_PER_GIB: f64 = 0.6;
const LAN_GIB_PER_S: f64 = 0.11;
const HEAVY_ROLES: [&str; 6] = [
    "coder",
    "coding",
    "reasoning",
    "reasoner",
    "planner",
    "orchestrator",
];
const LIGHT_ROLES: [&str; 6] = [
    "helper",
    "review",
    "triage",
    "summarize",
    "classify",
    "worker",
];

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SubtaskSpec {
    pub id: String,
    pub role: String,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub min_context: Option<usize>,
    #[serde(default = "default_true")]
    pub parallelizable: bool,
    #[serde(default)]
    pub preferred_device: Option<String>,
    #[serde(default)]
    pub preferred_node: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PlacementOverrides {
    pub max_parallel: Option<usize>,
    pub prefer_split: Option<bool>,
    pub allow_swap: Option<bool>,
    pub allow_lan_stage: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PlacementRequest {
    pub task_id: Option<String>,
    pub task: Option<String>,
    #[serde(default)]
    pub subtasks: Vec<SubtaskSpec>,
    #[serde(default)]
    pub allow_swap: bool,
    #[serde(default)]
    pub allow_lan_stage: bool,
    #[serde(default)]
    pub apply: bool,
    pub ttl_s: Option<u64>,
    pub overrides: Option<PlacementOverrides>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ModelInventoryEntry {
    pub name: String,
    pub installed: bool,
    pub size_gib: f64,
    pub memory_gib: f64,
    pub checksum_sha256: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct NodeProfile {
    pub name: String,
    pub healthy: bool,
    pub enabled: bool,
    pub cpu_count: usize,
    pub ram_total_gib: f64,
    pub gpu_budget_gib: f64,
    pub cpu_budget_gib: f64,
    pub disk_free_gib: f64,
    pub disk_reserve_gib: f64,
    #[serde(default)]
    pub installed_models: Vec<ModelInventoryEntry>,
    #[serde(default)]
    pub throughput: Vec<ObservedThroughput>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlacementAction {
    #[default]
    ReuseWarm,
    LoadEmpty,
    ReassignIdle,
    LanStageAndLoad,
    ApprovalRequired,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SubtaskAssignment {
    pub subtask_id: String,
    pub role: String,
    pub model: String,
    pub node: String,
    pub device: String,
    pub slot: String,
    pub action: PlacementAction,
    pub estimated_swap_s: f64,
    pub estimated_transfer_s: f64,
    pub estimated_tok_s: f64,
    pub memory_gib: f64,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct StagingAction {
    pub model: String,
    pub source_node: String,
    pub target_node: String,
    pub size_gib: f64,
    pub checksum_sha256: Option<String>,
    pub target_disk_free_gib: f64,
    pub target_usable_disk_gib: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct DownloadApproval {
    pub model: String,
    pub repo: Option<String>,
    pub estimated_download_gib: f64,
    pub estimated_memory_gib: f64,
    pub target_node: String,
    pub target_disk_free_gib: f64,
    pub requires_user_approval: bool,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PlacementPlan {
    pub mode: String,
    pub split_strategy: String,
    pub assignments: Vec<SubtaskAssignment>,
    pub staging_actions: Vec<StagingAction>,
    pub download_approvals_required: Vec<DownloadApproval>,
    pub override_warnings: Vec<String>,
    pub parallel_slots_used: usize,
    pub estimated_speedup: f64,
}

#[path = "placement_leases.rs"]
mod leases;
pub use leases::{now_ms, PlacementLeaseTracker, TemporaryLease};

fn round_1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn is_heavy_subtask(sub: &SubtaskSpec, model_name: &str, spec: Option<&ModelSpec>) -> bool {
    let role = sub.role.to_ascii_lowercase();
    if HEAVY_ROLES.iter().any(|r| role.contains(r)) {
        return true;
    }
    if LIGHT_ROLES.iter().any(|r| role.contains(r)) {
        return false;
    }
    if let Some(t) = sub.tier.as_deref().and_then(Tier::parse) {
        return matches!(t, Tier::Large);
    }
    if let Some(s) = spec {
        return matches!(selector::infer_tier(model_name, s), Tier::Large);
    }
    false
}

fn model_size_gib(cfg: &Config, profiles: &[NodeProfile], model: &str) -> (f64, f64) {
    let cfg_mem = cfg
        .models
        .get(model)
        .map(|m| m.memory_gib)
        .filter(|&v| v > 0.0);
    let cfg_size = cfg
        .models
        .get(model)
        .and_then(|m| m.size_gib)
        .filter(|&v| v > 0.0);
    let inv = profiles
        .iter()
        .flat_map(|p| p.installed_models.iter())
        .find(|m| m.name == model);
    let mem = cfg_mem
        .or_else(|| inv.map(|m| m.memory_gib).filter(|&v| v > 0.0))
        .unwrap_or(4.0);
    let size = cfg_size
        .or_else(|| inv.map(|m| m.size_gib).filter(|&v| v > 0.0))
        .unwrap_or(mem);
    (mem, size)
}

fn node_has_model<'a>(profile: &'a NodeProfile, model: &str) -> Option<&'a ModelInventoryEntry> {
    profile
        .installed_models
        .iter()
        .find(|m| m.name == model && m.installed)
}

fn find_cluster_source<'a>(
    profiles: &'a [NodeProfile],
    model: &str,
    exclude_node: &str,
) -> Option<(&'a NodeProfile, &'a ModelInventoryEntry)> {
    profiles
        .iter()
        .filter(|p| p.healthy && p.enabled && p.name != exclude_node)
        .find_map(|p| node_has_model(p, model).map(|m| (p, m)))
}

fn observed_or_estimated_tok_s(
    profiles: &[NodeProfile],
    node: &str,
    device: &str,
    model: &str,
    heavy: bool,
) -> f64 {
    if let Some(p) = profiles.iter().find(|p| p.name == node) {
        if let Some(tp) = p.throughput.iter().find(|t| {
            t.model == model && t.device.eq_ignore_ascii_case(device) && t.tok_per_s > 0.0
        }) {
            return tp.tok_per_s;
        }
    }
    match (device.eq_ignore_ascii_case("cpu"), heavy) {
        (false, true) => 45.0,
        (false, false) => 80.0,
        (true, true) => 8.0,
        (true, false) => 22.0,
    }
}

fn resolve_subtask_model(
    cfg: &Config,
    slots: &[SlotSnapshot],
    sub: &SubtaskSpec,
    allow_swap: bool,
) -> Result<String, String> {
    if let Some(m) = sub
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(m.to_string());
    }
    let tier = sub.tier.as_deref().and_then(Tier::parse).or_else(|| {
        let role = sub.role.to_ascii_lowercase();
        if HEAVY_ROLES.iter().any(|r| role.contains(r)) {
            Some(Tier::Large)
        } else if LIGHT_ROLES.iter().any(|r| role.contains(r)) {
            Some(Tier::Small)
        } else {
            None
        }
    });
    let task = sub
        .task
        .clone()
        .or_else(|| (!sub.role.trim().is_empty()).then(|| sub.role.clone()));
    let pick_req = PickRequest {
        task,
        tier,
        allow_swap,
        require_downloaded: false,
        memory_budget_gib: None,
        min_context: sub.min_context,
        history: None,
    };
    selector::select_model(cfg, slots, &|_| true, &pick_req).map(|p| p.model)
}

fn slot_compatible(cfg: &Config, slot: &SlotSnapshot, model: &str, need_mem: f64) -> bool {
    if !slot.node_healthy || slot.memory_gib + 1e-6 < need_mem {
        return false;
    }
    let spec = cfg.models.get(model);
    crate::sched_nodes::pin_matches_slot(
        cfg,
        &slot.name,
        slot.norm_node(),
        &slot.device,
        &slot.node_tags,
        spec,
    )
}

/// Compute a hardware-aware, non-disruptive per-subtask placement plan across
/// local GPU/CPU slots and healthy remote worker nodes.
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

    let mut assignments = Vec::new();
    let mut staging_actions = Vec::new();
    let mut staged_dedup: BTreeSet<(String, String)> = BTreeSet::new();
    let mut download_approvals = Vec::new();
    let mut download_dedup: BTreeSet<(String, String)> = BTreeSet::new();
    let mut claimed_slots: BTreeSet<String> = BTreeSet::new();
    let mut gpu_slots_used: BTreeSet<String> = BTreeSet::new();
    let mut cpu_slots_used: BTreeSet<String> = BTreeSet::new();
    let mut nodes_used: BTreeSet<String> = BTreeSet::new();

    for sub in &subtasks {
        let model = resolve_subtask_model(cfg, slots, sub, allow_swap)?;
        let spec = cfg.models.get(&model);
        let heavy = is_heavy_subtask(sub, &model, spec);
        let (need_mem, size_gib) = model_size_gib(cfg, &profiles, &model);

        // Validate cloud-orchestrator overrides on node/device preferences.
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
            if pd != "gpu" && pd != "cpu" {
                warnings.push(format!(
                    "subtask '{}' preferred_device '{}' is invalid (use gpu or cpu); ignoring override",
                    sub.id, pd
                ));
                preferred_device = None;
            }
        }

        let mut candidates: Vec<&SlotSnapshot> = slots
            .iter()
            .filter(|s| active_nodes.contains(s.norm_node()))
            .filter(|s| slot_compatible(cfg, s, &model, need_mem))
            .collect();
        if candidates.is_empty() {
            warnings.push(format!(
                "no compatible healthy slot fits subtask '{}' model '{}' ({need_mem:.1} GiB)",
                sub.id, model
            ));
            continue;
        }

        if let Some(ref pn) = preferred_node {
            let matching: Vec<&SlotSnapshot> = candidates
                .iter()
                .copied()
                .filter(|s| s.norm_node() == pn.as_str())
                .collect();
            if matching.is_empty() {
                warnings.push(format!(
                    "subtask '{}' cannot fit on preferred_node '{pn}'; falling back to best available slot",
                    sub.id
                ));
            } else {
                candidates = matching;
            }
        }
        if let Some(ref pd) = preferred_device {
            let matching: Vec<&SlotSnapshot> = candidates
                .iter()
                .copied()
                .filter(|s| s.device.eq_ignore_ascii_case(pd))
                .collect();
            if matching.is_empty() {
                warnings.push(format!(
                    "subtask '{}' cannot fit on preferred_device '{pd}'; falling back to best available slot",
                    sub.id
                ));
            } else {
                candidates = matching;
            }
        }

        // Enforce max_parallel when splitting across distinct slots.
        let can_open_new_slot =
            prefer_split && sub.parallelizable && claimed_slots.len() < max_parallel;
        if !can_open_new_slot && !claimed_slots.is_empty() {
            let reused: Vec<&SlotSnapshot> = candidates
                .iter()
                .copied()
                .filter(|s| claimed_slots.contains(&s.name))
                .collect();
            if !reused.is_empty() {
                candidates = reused;
            }
        }

        // Score every candidate slot by:
        // 1. unclaimed (when splitting) -> warm match -> empty idle -> reassign idle -> busy
        // 2. device preference (heavy -> GPU; light when GPU already claimed -> CPU)
        // 3. whether model is already installed locally on that node (vs LAN stage vs download)
        // 4. highest estimated throughput / lowest swap+transfer penalty.
        let prefer_cpu_for_light =
            !heavy && (!gpu_slots_used.is_empty() || preferred_device.as_deref() == Some("cpu"));
        let best = candidates
            .iter()
            .copied()
            .min_by(|a, b| {
                let score = |s: &SlotSnapshot| {
                    let node = s.norm_node();
                    let is_claimed = claimed_slots.contains(&s.name);
                    let warm = s.ready && s.model.as_deref() == Some(model.as_str());
                    let empty = s.model.is_none();
                    let busy = s.is_busy();
                    let claim_rank: u8 = if can_open_new_slot && is_claimed && !warm {
                        1
                    } else {
                        0
                    };
                    let state_rank: u8 = if warm && !busy {
                        0
                    } else if empty && !busy {
                        1
                    } else if !busy && allow_swap {
                        2
                    } else if warm {
                        3
                    } else {
                        4
                    };
                    let dev_rank: u8 = if heavy {
                        if s.device.eq_ignore_ascii_case("gpu") {
                            0
                        } else {
                            1
                        }
                    } else if prefer_cpu_for_light {
                        if s.device.eq_ignore_ascii_case("cpu") {
                            0
                        } else {
                            1
                        }
                    } else {
                        0
                    };
                    let has_inventory = profile_map
                        .get(node)
                        .is_some_and(|p| !p.installed_models.is_empty());
                    let locally_installed = !has_inventory
                        || profile_map
                            .get(node)
                            .and_then(|p| node_has_model(p, &model))
                            .is_some();
                    let inv_rank: u8 = if locally_installed {
                        0
                    } else if find_cluster_source(&profiles, &model, node).is_some() {
                        1
                    } else {
                        2
                    };
                    let tok_s =
                        observed_or_estimated_tok_s(&profiles, node, &s.device, &model, heavy);
                    let swap_s = if warm {
                        0.0
                    } else {
                        size_gib * SWAP_SECONDS_PER_GIB
                    };
                    let xfer_s = if locally_installed {
                        0.0
                    } else {
                        size_gib / LAN_GIB_PER_S
                    };
                    let est_time = swap_s + xfer_s + (512.0 / tok_s.max(1.0));
                    (claim_rank, inv_rank, state_rank, dev_rank, est_time)
                };
                let sa = score(a);
                let sb = score(b);
                sa.0.cmp(&sb.0)
                    .then_with(|| sa.1.cmp(&sb.1))
                    .then_with(|| sa.2.cmp(&sb.2))
                    .then_with(|| sa.3.cmp(&sb.3))
                    .then_with(|| sa.4.total_cmp(&sb.4))
                    .then_with(|| a.name.cmp(&b.name))
            })
            .unwrap();

        let target_node = best.norm_node().to_string();
        let target_profile = profile_map.get(&target_node).copied();
        let has_inventory_tracking = target_profile.is_some_and(|p| !p.installed_models.is_empty())
            || profiles.iter().any(|p| !p.installed_models.is_empty());
        let target_installed = !has_inventory_tracking
            || target_profile
                .and_then(|p| node_has_model(p, &model))
                .is_some();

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
                // Guardrail: never auto-download from internet; always require explicit approval.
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
        } else if best.ready && best.model.as_deref() == Some(model.as_str()) {
            action = PlacementAction::ReuseWarm;
            reason = format!(
                "reuse warm '{}' slot '{}' on '{}' ({})",
                model, best.name, target_node, best.device
            );
        } else if best.model.is_none() {
            action = PlacementAction::LoadEmpty;
            estimated_swap_s = round_1(size_gib * SWAP_SECONDS_PER_GIB);
            reason = format!(
                "load '{model}' into empty {} slot '{}' on '{}'",
                best.device, best.name, target_node
            );
        } else if !best.is_busy() && allow_swap {
            action = PlacementAction::ReassignIdle;
            estimated_swap_s = round_1(size_gib * SWAP_SECONDS_PER_GIB);
            reason = format!(
                "temporarily reassign idle {} slot '{}' on '{}' to '{model}'",
                best.device, best.name, target_node
            );
        } else {
            action = PlacementAction::ReuseWarm;
            reason = format!(
                "slot '{}' on '{}' is occupied and swap is disabled; queueing behind current assignment",
                best.name, target_node
            );
        }

        claimed_slots.insert(best.name.clone());
        nodes_used.insert(target_node.clone());
        if best.device.eq_ignore_ascii_case("cpu") {
            cpu_slots_used.insert(best.name.clone());
        } else {
            gpu_slots_used.insert(best.name.clone());
        }

        let tok_s =
            observed_or_estimated_tok_s(&profiles, &target_node, &best.device, &model, heavy);
        assignments.push(SubtaskAssignment {
            subtask_id: sub.id.clone(),
            role: sub.role.clone(),
            model,
            node: target_node,
            device: best.device.to_ascii_lowercase(),
            slot: best.name.clone(),
            action,
            estimated_swap_s,
            estimated_transfer_s,
            estimated_tok_s: round_1(tok_s),
            memory_gib: round_1(need_mem),
            reason,
        });
    }

    let split_strategy = if nodes_used.len() > 1 {
        "multi-node-split"
    } else if !gpu_slots_used.is_empty() && !cpu_slots_used.is_empty() {
        "gpu-cpu-split"
    } else if gpu_slots_used.len() > 1 {
        "multi-gpu"
    } else {
        "single-slot"
    };

    // Estimate speedup from parallel execution across distinct claimed slots.
    let mut per_slot_time: BTreeMap<&str, f64> = BTreeMap::new();
    let mut serial_time = 0.0f64;
    for a in &assignments {
        let gen_s = 512.0 / a.estimated_tok_s.max(1.0);
        let step_s = a.estimated_swap_s + a.estimated_transfer_s + gen_s;
        serial_time += step_s;
        *per_slot_time.entry(a.slot.as_str()).or_insert(0.0) += step_s;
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
