// crates/locaility-domain/src/bandit/bandit_candidates.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bridges Tier-1-filtered `Candidate` entries from `selector_score.rs` into
//! strictly feasible 4-tier `FeasibleArm`s (`gpu`, `hybrid`, `cpu`, `nvme`).

use std::collections::BTreeMap;

use super::{try_select_feasible_with_facets, ArmPlacement, BanditOutcome, FeasibleArm};
use crate::config::Config;
use crate::scorecard::RoutingSource;
use crate::selector::rank::{
    app_note_for, finish_pick_with_telemetry, slot_fits_model, slot_order, Candidate, PlacementKind,
};
use crate::selector::{BanditContext, PickResult, SlotSnapshot, Tier};

/// Bridge Tier-1-filtered `Candidate` entries from `selector_score.rs` into
/// strictly feasible 4-tier `FeasibleArm`s (`gpu`, `hybrid`, `cpu`, `nvme`).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_candidates<'a>(
    cfg: &Config,
    slots: &'a [SlotSnapshot],
    active: &[&'a Candidate<'a>],
    has_slots: bool,
    target_tier: Tier,
    req: &crate::selector::PickRequest,
    app_budget: Option<f64>,
    app_note: Option<&str>,
    bandit_ctx: &BanditContext,
) -> Result<PickResult, RoutingSource> {
    if !cfg.router.enabled {
        return Err(RoutingSource::FallbackDisabled);
    }

    let effective_slots: Vec<&'a SlotSnapshot> = if !has_slots {
        Vec::new()
    } else {
        let healthy: Vec<&'a SlotSnapshot> = slots.iter().filter(|s| s.node_healthy).collect();
        let any_healthy_fit = !healthy.is_empty()
            && cfg
                .models
                .values()
                .any(|m| healthy.iter().any(|s| slot_fits_model(cfg, s, m)));
        if any_healthy_fit {
            healthy
        } else {
            slots.iter().collect()
        }
    };

    let any_meets_tier = active.iter().any(|x| x.tier >= target_tier);
    let any_non_swap = active
        .iter()
        .any(|c| c.warm_idle.is_some() || c.empty_idle.is_some() || c.warm_busy.is_some());
    let mut arms: Vec<FeasibleArm<'a>> = Vec::new();
    let mut arm_slots: Vec<Option<&'a SlotSnapshot>> = Vec::new();

    for (cand_idx, c) in active.iter().enumerate() {
        if let Some(req_ctx) = req.min_context.filter(|&n| n > 0) {
            if c.spec.context.is_some_and(|ctx| ctx < req_ctx) {
                continue;
            }
        }
        if let Some(bud) = app_budget {
            if !c.spec.bypasses_mem_cap(&cfg.runtime) && c.spec.memory_gib > bud {
                continue;
            }
        }
        if (!cfg.router.allow_verified_downtier || req.disable_downtier)
            && any_meets_tier
            && c.tier < target_tier
        {
            continue;
        }

        let mut push_arm = |slot: Option<&'a SlotSnapshot>, placement: ArmPlacement| {
            let mem_gib =
                crate::bandit_rightsize::estimate_arm_memory_gib(c.name, c.spec, c.tier, slot);
            arms.push(FeasibleArm {
                cand_idx,
                model_name: c.name,
                cap_score: c.cap_score,
                history_tok_s: c.history_tok_s,
                history_ttft_ms: c.history_ttft_ms,
                mem_gib,
                slot,
                placement,
            });
            arm_slots.push(slot);
        };

        if !has_slots {
            push_arm(None, ArmPlacement::NoSlots);
            continue;
        }

        let compat: Vec<&'a SlotSnapshot> = effective_slots
            .iter()
            .copied()
            .filter(|s| slot_fits_model(cfg, s, c.spec))
            .collect();
        let loaded_count = effective_slots
            .iter()
            .filter(|s| s.model.as_deref() == Some(c.name))
            .count();
        let can_place_empty = loaded_count < c.spec.max_replicas.max(1);

        // Emit one best arm per distinct `(node, device_tier)` group so GPU, Hybrid,
        // CPU, NVMe, and remote worker slots all compete fairly with their own scorecards.
        let mut by_tier: BTreeMap<(String, String), Vec<&'a SlotSnapshot>> = BTreeMap::new();
        for s in &compat {
            by_tier
                .entry((
                    s.norm_node().to_string(),
                    s.device.trim().to_ascii_lowercase(),
                ))
                .or_default()
                .push(*s);
        }

        let is_nvme_dev = |dev: &str| matches!(dev, "nvme" | "disk");
        let has_own_idle_resident = c.spec.execution_mode != crate::config::ExecutionMode::Nvme
            && !c.spec.device.eq_ignore_ascii_case("nvme")
            && !c.spec.device.eq_ignore_ascii_case("disk")
            && by_tier.iter().any(|((_, dev), group)| {
                !is_nvme_dev(dev)
                    && group.iter().any(|s| {
                        !s.is_busy()
                            && ((s.ready && s.model.as_deref() == Some(c.name))
                                || (can_place_empty && s.model.is_none()))
                    })
            });

        let mut pushed_any = false;
        for ((_, dev), group) in &by_tier {
            if let Some(warm_idle) = group
                .iter()
                .copied()
                .filter(|s| s.ready && s.model.as_deref() == Some(c.name) && !s.is_busy())
                .min_by(|a, b| slot_order(a, b, target_tier))
            {
                push_arm(Some(warm_idle), ArmPlacement::WarmIdle);
                pushed_any = true;
                continue;
            }
            if can_place_empty && (!is_nvme_dev(dev) || !has_own_idle_resident) {
                if let Some(empty_idle) = group
                    .iter()
                    .copied()
                    .filter(|s| s.model.is_none() && !s.is_busy())
                    .min_by(|a, b| slot_order(a, b, target_tier))
                {
                    push_arm(Some(empty_idle), ArmPlacement::EmptyIdle);
                    pushed_any = true;
                    continue;
                }
            }
            if let Some(warm_busy) = group
                .iter()
                .copied()
                .filter(|s| s.ready && s.model.as_deref() == Some(c.name) && s.is_busy())
                .min_by(|a, b| slot_order(a, b, target_tier))
            {
                push_arm(Some(warm_busy), ArmPlacement::WarmBusy);
                pushed_any = true;
            }
        }

        if !pushed_any && (req.allow_swap || !any_non_swap) {
            for group in by_tier.values() {
                if let Some(swap_s) = group.iter().copied().min_by(|a, b| {
                    a.is_busy()
                        .cmp(&b.is_busy())
                        .then_with(|| slot_order(a, b, target_tier))
                }) {
                    push_arm(Some(swap_s), ArmPlacement::Swap);
                }
            }
        }
    }

    match try_select_feasible_with_facets(
        cfg,
        slots,
        &arms,
        target_tier,
        req.urgency,
        req.max_latency_s,
        req.task.as_deref(),
        req.facet.as_deref(),
        &req.required_modalities,
        req.optimize,
        req.disable_downtier,
        bandit_ctx,
    ) {
        BanditOutcome::Fallback(source) => Err(source),
        BanditOutcome::Selected(choice) => {
            let chosen_cand = active[choice.cand_idx];
            let chosen_slot = arm_slots.get(choice.arm_idx).copied().flatten();
            let p_kind = match choice.placement {
                ArmPlacement::WarmIdle | ArmPlacement::WarmBusy => PlacementKind::Warm,
                ArmPlacement::EmptyIdle => PlacementKind::Empty,
                ArmPlacement::Swap => PlacementKind::Swap,
                ArmPlacement::NoSlots => PlacementKind::NoSlots,
            };
            let reason = if choice.cloud_bypass {
                format!(
                    "bandit_cloud_bypass: local expected cost ${:.4} exceeds direct cloud ${:.4} (mean pass {:.0}%)",
                    choice.expected_cost_usd,
                    choice.direct_cloud_cost_usd,
                    choice.mean_p_success * 100.0
                )
            } else {
                let where_s = match chosen_slot {
                    Some(s) => format!(" in {} on {}", s.name, s.norm_node()),
                    None => String::new(),
                };
                format!(
                    "bandit_primary: lowest expected cost ${:.4}{} (sampled pass {:.0}%, mean {:.0}%, profile={})",
                    choice.expected_cost_usd,
                    where_s,
                    choice.sampled_p_success * 100.0,
                    choice.mean_p_success * 100.0,
                    crate::optimization::resolve_optimization_policy(
                        cfg,
                        req.task.as_deref(),
                        req.optimize,
                        crate::energy::ups::latest_ups_snapshot().on_battery_active
                    )
                    .profile
                    .as_str()
                )
            };
            Ok(finish_pick_with_telemetry(
                chosen_cand,
                chosen_slot,
                p_kind,
                reason,
                app_note_for(chosen_cand.mem_key, app_budget, app_note),
                Some(choice.routing_source),
                Some(choice.expected_cost_usd),
                Some(choice.direct_cloud_cost_usd),
                Some(choice.cloud_bypass),
            ))
        }
    }
}
