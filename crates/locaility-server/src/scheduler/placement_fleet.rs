// crates/locaility-server/src/scheduler/placement_fleet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fleet-scale per-node-per-task candidate scoring, tier-floor enforcement,
//! and ETA water-filling across `1..N` heterogeneous nodes.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::{Config, ModelSpec};
use crate::placement::{ModelInventoryEntry, NodeProfile, SubtaskSpec};
use crate::selector::{capability_score, infer_tier, task_target_tier, SlotSnapshot, Tier};

pub(super) const SWAP_SECONDS_PER_GIB: f64 = 0.6;
pub(super) const LAN_GIB_PER_S: f64 = 0.11;
pub(super) const GEN_TOKENS: f64 = 512.0;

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

#[derive(Clone, Debug, Default)]
pub(super) struct SlotBatchState {
    pub assigned_count: usize,
    pub assigned_model: Option<String>,
    pub accumulated_s: f64,
}

#[derive(Clone, Debug)]
pub(super) struct FleetPick {
    pub model: String,
    pub slot_idx: usize,
    pub min_tier: Tier,
    pub model_tier: Tier,
    pub need_mem: f64,
    pub size_gib: f64,
    pub tok_s: f64,
    pub eta_s: f64,
    pub tier_downgraded: bool,
}

pub(super) fn infer_subtask_tier_and_keywords(
    sub: &SubtaskSpec,
    cfg: &Config,
) -> (Tier, Vec<String>) {
    if let Some(t) = sub.tier.as_deref().and_then(Tier::parse) {
        let kws = sub
            .task
            .as_deref()
            .or((!sub.role.trim().is_empty()).then_some(sub.role.as_str()))
            .map(|s| task_target_tier(s).1)
            .unwrap_or_default();
        return (t, kws);
    }
    if let Some(m) = sub
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(spec) = cfg.models.get(m) {
            return (infer_tier(m, spec), Vec::new());
        }
    }
    if let Some(task) = sub.task.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return task_target_tier(task);
    }
    let role = sub.role.trim().to_ascii_lowercase();
    if HEAVY_ROLES.iter().any(|r| role.contains(r)) {
        (Tier::Large, vec![role, "coding".into(), "reasoning".into()])
    } else if LIGHT_ROLES.iter().any(|r| role.contains(r)) {
        (Tier::Small, vec![role, "triage".into(), "summarize".into()])
    } else if !role.is_empty() {
        task_target_tier(&role)
    } else {
        (Tier::Medium, Vec::new())
    }
}

/// Order parallelizable subtasks most-constrained-first (explicit model/node pin,
/// highest required tier, largest context window, then original order). Sequential
/// subtasks keep their exact input barrier order.
pub(super) fn constrained_order(subs: &[SubtaskSpec], cfg: &Config) -> Vec<usize> {
    if subs.len() <= 1 || subs.iter().any(|s| !s.parallelizable) {
        return (0..subs.len()).collect();
    }
    let mut indexed: Vec<(usize, bool, Tier, usize)> = subs
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let explicit = s.model.as_deref().is_some_and(|m| !m.trim().is_empty())
                || s.preferred_node
                    .as_deref()
                    .is_some_and(|n| !n.trim().is_empty());
            let (tier, _) = infer_subtask_tier_and_keywords(s, cfg);
            let ctx = s.min_context.unwrap_or(0);
            (idx, explicit, tier, ctx)
        })
        .collect();
    indexed.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| a.0.cmp(&b.0))
    });
    indexed.into_iter().map(|(idx, _, _, _)| idx).collect()
}

pub(super) fn model_size_gib(cfg: &Config, profiles: &[NodeProfile], model: &str) -> (f64, f64) {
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

pub(super) fn node_has_model<'a>(
    profile: &'a NodeProfile,
    model: &str,
) -> Option<&'a ModelInventoryEntry> {
    profile
        .installed_models
        .iter()
        .find(|m| m.name == model && m.installed)
}

pub(super) fn find_cluster_source<'a>(
    profiles: &'a [NodeProfile],
    model: &str,
    exclude_node: &str,
) -> Option<(&'a NodeProfile, &'a ModelInventoryEntry)> {
    profiles
        .iter()
        .filter(|p| p.healthy && p.enabled && p.name != exclude_node)
        .find_map(|p| node_has_model(p, model).map(|m| (p, m)))
}

pub(super) fn observed_or_estimated_tok_s(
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
    match (device.to_ascii_lowercase().as_str(), heavy) {
        ("nvme" | "disk", true) => 1.8,
        ("nvme" | "disk", false) => 4.5,
        ("hybrid", true) => 18.0,
        ("hybrid", false) => 36.0,
        ("cpu", true) => 8.0,
        ("cpu", false) => 22.0,
        (_, true) => 45.0,
        (_, false) => 80.0,
    }
}

pub(super) fn slot_compatible(
    cfg: &Config,
    slot: &SlotSnapshot,
    model: &str,
    need_mem: f64,
) -> bool {
    let bypass = cfg
        .models
        .get(model)
        .is_some_and(|m| m.bypasses_mem_cap(&cfg.runtime));
    if !slot.node_healthy || (!bypass && slot.memory_gib + 1e-6 < need_mem) {
        return false;
    }
    let spec = cfg.models.get(model);
    if spec.is_some_and(|m| !crate::device::model_fits_device(&m.device, &slot.device)) {
        return false;
    }
    crate::sched_nodes::pin_matches_slot(
        cfg,
        &slot.name,
        slot.norm_node(),
        &slot.device,
        &slot.node_tags,
        spec,
    )
}

fn candidate_models(cfg: &Config, sub: &SubtaskSpec) -> Result<(Vec<String>, bool), String> {
    if let Some(explicit) = sub
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok((vec![explicit.to_string()], true));
    }
    if cfg.models.is_empty() {
        return Err("no models configured in config.json".to_string());
    }
    let min_ctx = sub.min_context.unwrap_or(0);
    let wants_nvme = sub
        .preferred_device
        .as_deref()
        .is_some_and(|d| d.eq_ignore_ascii_case("nvme") || d.eq_ignore_ascii_case("disk"))
        || sub.role.eq_ignore_ascii_case("background")
        || sub.role.eq_ignore_ascii_case("deep");
    let resident: Vec<String> = cfg
        .models
        .iter()
        .filter(|(_, m)| {
            wants_nvme
                || (!m.allow_disk_offload
                    && m.effective_execution_mode() != crate::config::ExecutionMode::Nvme)
        })
        .map(|(k, _)| k.clone())
        .collect();
    let pool = if resident.is_empty() {
        cfg.models.keys().cloned().collect::<Vec<_>>()
    } else {
        resident
    };
    if min_ctx > 0 {
        let ctx_ok: Vec<String> = pool
            .iter()
            .filter(|name| {
                cfg.models
                    .get(*name)
                    .is_none_or(|s| s.context.is_none_or(|c| c >= min_ctx))
            })
            .cloned()
            .collect();
        if !ctx_ok.is_empty() {
            return Ok((ctx_ok, false));
        }
    }
    Ok((pool, false))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pick_best_for_subtask(
    cfg: &Config,
    slots: &[SlotSnapshot],
    profiles: &[NodeProfile],
    profile_map: &BTreeMap<String, &NodeProfile>,
    active_nodes: &BTreeSet<String>,
    sub: &SubtaskSpec,
    allow_swap: bool,
    allow_lan_stage: bool,
    allow_tier_downgrade: bool,
    can_open_new_slot: bool,
    claimed_slots: &BTreeSet<String>,
    batch_states: &BTreeMap<String, SlotBatchState>,
    preferred_node: Option<&str>,
    preferred_device: Option<&str>,
    warnings: &mut Vec<String>,
) -> Result<Option<FleetPick>, String> {
    let (min_tier, keywords) = infer_subtask_tier_and_keywords(sub, cfg);
    let (models, is_explicit_model) = candidate_models(cfg, sub)?;

    #[derive(Clone)]
    struct RawCand {
        model: String,
        slot_idx: usize,
        model_tier: Tier,
        tier_qualified: bool,
        cap_score: u8,
        need_mem: f64,
        size_gib: f64,
        tok_s: f64,
        eta_s: f64,
        claim_rank: u8,
        inv_rank: u8,
        state_rank: u8,
        dev_rank: u8,
    }

    let build_for_slots = |slot_indices: &[usize]| -> Vec<RawCand> {
        let mut out = Vec::new();
        for model in &models {
            let spec: Option<&ModelSpec> = cfg.models.get(model);
            let model_tier = spec.map(|s| infer_tier(model, s)).unwrap_or(min_tier);
            let tier_qualified = is_explicit_model || model_tier >= min_tier;
            let heavy = matches!(min_tier, Tier::Large) || matches!(model_tier, Tier::Large);
            let cap = spec.map(|s| capability_score(s, &keywords)).unwrap_or(1);
            let (need_mem, size_gib) = model_size_gib(cfg, profiles, model);

            for &s_idx in slot_indices {
                let s = &slots[s_idx];
                if !slot_compatible(cfg, s, model, need_mem) {
                    continue;
                }
                let node = s.norm_node();
                let batch = batch_states.get(&s.name).cloned().unwrap_or_default();
                let conc = s.max_concurrency.max(1);
                let eff_in_flight = s.in_flight + batch.assigned_count;
                let same_batch_model = batch
                    .assigned_model
                    .as_deref()
                    .is_none_or(|m| m == model.as_str());
                let free_now = same_batch_model && eff_in_flight < conc;
                let effective_warm = if let Some(ref bm) = batch.assigned_model {
                    bm == model
                } else {
                    s.ready && s.model.as_deref() == Some(model.as_str())
                };
                let empty_unclaimed =
                    batch.assigned_count == 0 && s.model.is_none() && !s.is_busy();
                let idle_reassign =
                    batch.assigned_count == 0 && !s.is_busy() && allow_swap && !effective_warm;

                let is_claimed = claimed_slots.contains(&s.name);
                let claim_rank: u8 = if !same_batch_model {
                    2
                } else if (can_open_new_slot && (is_claimed || !free_now))
                    || (!can_open_new_slot && !claimed_slots.is_empty() && !is_claimed)
                {
                    1
                } else {
                    0
                };

                let state_rank: u8 = if effective_warm && free_now {
                    0
                } else if empty_unclaimed {
                    1
                } else if idle_reassign {
                    2
                } else if effective_warm {
                    3
                } else {
                    4
                };

                let is_nvme_slot = matches!(
                    s.device.trim().to_ascii_lowercase().as_str(),
                    "nvme" | "disk"
                );
                let dev_rank: u8 = if let Some(pd) = preferred_device {
                    u8::from(!s.device.eq_ignore_ascii_case(pd))
                } else if is_nvme_slot {
                    3
                } else if heavy {
                    crate::device::device_tier_rank(&s.device)
                } else {
                    0
                };

                let has_inventory = profile_map
                    .get(node)
                    .is_some_and(|p| !p.installed_models.is_empty())
                    || profiles.iter().any(|p| !p.installed_models.is_empty());
                let locally_installed = !has_inventory
                    || profile_map
                        .get(node)
                        .and_then(|p| node_has_model(p, model))
                        .is_some();
                let cluster_src = find_cluster_source(profiles, model, node).is_some();
                let inv_rank: u8 = if locally_installed {
                    0
                } else if cluster_src && allow_lan_stage {
                    1
                } else if cluster_src {
                    2
                } else {
                    3
                };

                let tok_s = observed_or_estimated_tok_s(profiles, node, &s.device, model, heavy);
                let gen_s = GEN_TOKENS / tok_s.max(1.0);
                let swap_s = if effective_warm {
                    0.0
                } else {
                    size_gib * SWAP_SECONDS_PER_GIB
                };
                let xfer_s = if locally_installed {
                    0.0
                } else if cluster_src {
                    size_gib / LAN_GIB_PER_S
                } else {
                    size_gib * 2.0
                };
                let existing_wait_s = if s.in_flight >= conc {
                    (s.in_flight as f64 / conc as f64) * gen_s
                } else {
                    0.0
                };
                let batch_wait_s = if free_now {
                    0.0
                } else {
                    batch.accumulated_s / conc as f64
                };
                let eta_s = existing_wait_s + batch_wait_s + swap_s + xfer_s + gen_s;

                out.push(RawCand {
                    model: model.clone(),
                    slot_idx: s_idx,
                    model_tier,
                    tier_qualified,
                    cap_score: cap,
                    need_mem,
                    size_gib,
                    tok_s,
                    eta_s,
                    claim_rank,
                    inv_rank,
                    state_rank,
                    dev_rank,
                });
            }
        }
        out
    };

    let all_active_indices: Vec<usize> = slots
        .iter()
        .enumerate()
        .filter(|(_, s)| active_nodes.contains(s.norm_node()))
        .map(|(i, _)| i)
        .collect();

    let mut scoped_indices = all_active_indices.clone();
    if let Some(ps) = sub
        .preferred_slot
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let matching: Vec<usize> = scoped_indices
            .iter()
            .copied()
            .filter(|&i| slots[i].name == ps)
            .collect();
        let test_cands = build_for_slots(&matching);
        let has_valid = test_cands
            .iter()
            .any(|c| allow_tier_downgrade || c.tier_qualified);
        if matching.is_empty() || !has_valid {
            warnings.push(format!(
                "subtask '{}' cannot fit at required '{}' tier on preferred_slot '{ps}'; falling back to best available slot",
                sub.id,
                min_tier.as_str()
            ));
        } else {
            scoped_indices = matching;
        }
    }
    if let Some(pn) = preferred_node {
        let matching: Vec<usize> = scoped_indices
            .iter()
            .copied()
            .filter(|&i| slots[i].norm_node() == pn)
            .collect();
        let test_cands = build_for_slots(&matching);
        let has_valid = test_cands
            .iter()
            .any(|c| allow_tier_downgrade || c.tier_qualified);
        if matching.is_empty() || !has_valid {
            warnings.push(format!(
                "subtask '{}' cannot fit at required '{}' tier on preferred_node '{pn}'; falling back to best available slot",
                sub.id,
                min_tier.as_str()
            ));
        } else {
            scoped_indices = matching;
        }
    }
    if let Some(pd) = preferred_device {
        let matching: Vec<usize> = scoped_indices
            .iter()
            .copied()
            .filter(|&i| slots[i].device.eq_ignore_ascii_case(pd))
            .collect();
        let test_cands = build_for_slots(&matching);
        let has_valid = test_cands
            .iter()
            .any(|c| allow_tier_downgrade || c.tier_qualified);
        if matching.is_empty() || !has_valid {
            warnings.push(format!(
                "subtask '{}' cannot fit at required '{}' tier on preferred_device '{pd}'; falling back to best available slot",
                sub.id,
                min_tier.as_str()
            ));
        } else {
            scoped_indices = matching;
        }
    }
    if !can_open_new_slot && !claimed_slots.is_empty() {
        let reused: Vec<usize> = scoped_indices
            .iter()
            .copied()
            .filter(|&i| claimed_slots.contains(&slots[i].name))
            .collect();
        let test_cands = build_for_slots(&reused);
        if test_cands
            .iter()
            .any(|c| allow_tier_downgrade || c.tier_qualified)
        {
            scoped_indices = reused;
        }
    }

    let mut cands = build_for_slots(&scoped_indices);
    if cands.is_empty() {
        warnings.push(format!(
            "no compatible healthy slot fits subtask '{}' (min_tier={})",
            sub.id,
            min_tier.as_str()
        ));
        return Ok(None);
    }

    let any_qualified = cands.iter().any(|c| c.tier_qualified);
    if !allow_tier_downgrade && any_qualified {
        cands.retain(|c| c.tier_qualified);
    } else if !any_qualified {
        warnings.push(format!(
            "no active node fits '{}' tier for subtask '{}'; falling back to highest available cluster tier",
            min_tier.as_str(),
            sub.id
        ));
    }

    let tier_excess = |t: Tier| -> u8 { (t as u8).saturating_sub(min_tier as u8) };

    cands.sort_by(|a, b| {
        b.tier_qualified
            .cmp(&a.tier_qualified)
            .then_with(|| {
                if !a.tier_qualified && !b.tier_qualified {
                    b.model_tier.cmp(&a.model_tier)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| a.claim_rank.cmp(&b.claim_rank))
            .then_with(|| a.inv_rank.cmp(&b.inv_rank))
            .then_with(|| a.state_rank.cmp(&b.state_rank))
            .then_with(|| a.dev_rank.cmp(&b.dev_rank))
            .then_with(|| b.cap_score.cmp(&a.cap_score))
            .then_with(|| {
                if !is_explicit_model {
                    tier_excess(a.model_tier).cmp(&tier_excess(b.model_tier))
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| a.eta_s.total_cmp(&b.eta_s))
            .then_with(|| slots[a.slot_idx].name.cmp(&slots[b.slot_idx].name))
            .then_with(|| a.model.cmp(&b.model))
    });

    let best = &cands[0];
    Ok(Some(FleetPick {
        model: best.model.clone(),
        slot_idx: best.slot_idx,
        min_tier,
        model_tier: best.model_tier,
        need_mem: best.need_mem,
        size_gib: best.size_gib,
        tok_s: best.tok_s,
        eta_s: best.eta_s,
        tier_downgraded: !best.tier_qualified,
    }))
}
