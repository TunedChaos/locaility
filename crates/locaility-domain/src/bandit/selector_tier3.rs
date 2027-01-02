// crates/locaility-domain/src/bandit/selector_tier3.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tier 3 deterministic benchmark/heuristic failover selector for `crate::selector`.

use crate::selector::rank::{
    app_note_for, best_slot_for, finish_pick, pick_order, Candidate, PlacementKind,
};
use crate::selector::{PickRequest, PickResult, SlotSnapshot, Tier};

pub(super) fn select_tier3_legacy(
    req: &PickRequest,
    active: &[&Candidate<'_>],
    effective_slots: &[&SlotSnapshot],
    has_slots: bool,
    target_tier: Tier,
    app_budget: Option<f64>,
    app_note: Option<&str>,
) -> Result<PickResult, String> {
    let has_saturated_primary = effective_slots
        .iter()
        .any(|s| s.ready && s.model.is_some() && s.is_busy());

    // 1. Warm + idle healthy slot at the ideal tier.
    if let Some((best, slot)) = active
        .iter()
        .filter_map(|c| {
            (c.tier == target_tier)
                .then_some(c.warm_idle.map(|s| (*c, s)))
                .flatten()
        })
        .min_by(|(a, sa), (b, sb)| pick_order(a, Some(sa), b, Some(sb), target_tier))
    {
        return Ok(finish_pick(
            best,
            Some(slot),
            PlacementKind::Warm,
            format!(
                "already loaded and idle in {} on {} at ideal {} tier",
                slot.name,
                slot.norm_node(),
                best.tier.as_str()
            ),
            app_note_for(best.mem_key, app_budget, app_note),
        ));
    }

    // 2a. Small/triage work prefers an idle dedicated CPU slot.
    if target_tier == Tier::Small {
        if let Some((best, slot, is_warm)) = active
            .iter()
            .filter_map(|c| {
                if c.tier != target_tier {
                    return None;
                }
                if let Some(s) = c.cpu_warm_idle {
                    Some((*c, s, true))
                } else {
                    c.cpu_empty_idle.map(|s| (*c, s, false))
                }
            })
            .min_by(|(a, sa, wa), (b, sb, wb)| {
                wb.cmp(wa)
                    .then_with(|| pick_order(a, Some(sa), b, Some(sb), target_tier))
            })
        {
            let (kind, reason) = if is_warm {
                (
                    PlacementKind::Warm,
                    format!(
                        "already loaded in a CPU slot ({} on {}) at {} tier",
                        slot.name,
                        slot.norm_node(),
                        best.tier.as_str()
                    ),
                )
            } else {
                (
                    PlacementKind::Empty,
                    format!(
                        "CPU slot ({} on {}) available for {} tier model, keeping the GPU slot warm",
                        slot.name,
                        slot.norm_node(),
                        best.tier.as_str()
                    ),
                )
            };
            return Ok(finish_pick(
                best,
                Some(slot),
                kind,
                reason,
                app_note_for(best.mem_key, app_budget, app_note),
            ));
        }
    }

    // 2b. Idle empty compatible slot can load the ideal tier without waiting or evicting.
    if let Some((best, slot)) = active
        .iter()
        .filter_map(|c| {
            (c.tier == target_tier)
                .then_some(c.empty_idle.map(|s| (*c, s)))
                .flatten()
        })
        .min_by(|(a, sa), (b, sb)| pick_order(a, Some(sa), b, Some(sb), target_tier))
    {
        return Ok(finish_pick(
            best,
            Some(slot),
            PlacementKind::Empty,
            format!(
                "empty slot {} on {} available for {} tier model",
                slot.name,
                slot.norm_node(),
                best.tier.as_str()
            ),
            app_note_for(best.mem_key, app_budget, app_note),
        ));
    }

    // 2c. Reuse a warm idle larger model when !allow_swap so single-slot setups avoid thrashing.
    if !req.allow_swap {
        if let Some((best, slot)) = active
            .iter()
            .filter_map(|c| {
                (c.tier >= target_tier)
                    .then_some(c.warm_idle.map(|s| (*c, s)))
                    .flatten()
            })
            .min_by(|(a, sa), (b, sb)| {
                a.tier
                    .cmp(&b.tier)
                    .then_with(|| pick_order(a, Some(sa), b, Some(sb), target_tier))
            })
        {
            return Ok(finish_pick(
                best,
                Some(slot),
                PlacementKind::Warm,
                format!(
                    "reusing warm idle {} model in {} on {} to avoid slot swap",
                    best.tier.as_str(),
                    slot.name,
                    slot.norm_node()
                ),
                app_note_for(best.mem_key, app_budget, app_note),
            ));
        }
    }

    // 2d. Idle empty compatible slot with tier >= target_tier (closest tier first).
    if let Some((best, slot)) = active
        .iter()
        .filter_map(|c| {
            (c.tier >= target_tier)
                .then_some(c.empty_idle.map(|s| (*c, s)))
                .flatten()
        })
        .min_by(|(a, sa), (b, sb)| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| pick_order(a, Some(sa), b, Some(sb), target_tier))
        })
    {
        return Ok(finish_pick(
            best,
            Some(slot),
            PlacementKind::Empty,
            format!(
                "empty slot {} on {} available for {} tier model",
                slot.name,
                slot.norm_node(),
                best.tier.as_str()
            ),
            app_note_for(best.mem_key, app_budget, app_note),
        ));
    }

    // 2e. Spillover when a primary warm slot is saturated.
    if has_saturated_primary {
        if let Some((best, slot, is_warm)) = active
            .iter()
            .filter(|c| c.tier >= target_tier)
            .filter_map(|c| {
                if let Some(s) = c.warm_idle {
                    Some((*c, s, true))
                } else {
                    c.empty_idle.map(|s| (*c, s, false))
                }
            })
            .min_by(|(a, sa, wa), (b, sb, wb)| {
                a.tier
                    .cmp(&b.tier)
                    .then_with(|| wb.cmp(wa))
                    .then_with(|| pick_order(a, Some(sa), b, Some(sb), target_tier))
            })
        {
            let kind = if is_warm {
                PlacementKind::Warm
            } else {
                PlacementKind::Empty
            };
            return Ok(finish_pick(
                best,
                Some(slot),
                kind,
                format!(
                    "spilling to idle {} slot {} on {} while primary warm slot is busy",
                    if is_warm { "warm" } else { "empty" },
                    slot.name,
                    slot.norm_node()
                ),
                app_note_for(best.mem_key, app_budget, app_note),
            ));
        }
    }

    // 3. Warm + busy reuse when no idle compatible alternative exists (!allow_swap).
    if !req.allow_swap {
        if let Some((best, slot)) = active
            .iter()
            .filter_map(|c| {
                (c.tier >= target_tier)
                    .then_some(c.warm_busy.map(|s| (*c, s)))
                    .flatten()
            })
            .min_by(|(a, sa), (b, sb)| {
                a.tier
                    .cmp(&b.tier)
                    .then_with(|| pick_order(a, Some(sa), b, Some(sb), target_tier))
            })
        {
            return Ok(finish_pick(
                best,
                Some(slot),
                PlacementKind::Warm,
                format!(
                    "reusing warm {} model in {} on {} (busy {}/{}) to avoid slot swap",
                    best.tier.as_str(),
                    slot.name,
                    slot.norm_node(),
                    slot.in_flight,
                    slot.max_concurrency.max(1)
                ),
                app_note_for(best.mem_key, app_budget, app_note),
            ));
        }
    }

    // 4. Closest tier >= target_tier (warm-idle > empty-idle > warm-busy > swap).
    if let Some((best, _, chosen, kind)) = active
        .iter()
        .filter(|c| c.tier >= target_tier)
        .map(|c| {
            let (rank, s, k) = best_slot_for(c, has_slots);
            (*c, rank, s, k)
        })
        .min_by(|(a, ra, sa, _), (b, rb, sb, _)| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| ra.cmp(rb))
                .then_with(|| pick_order(a, *sa, b, *sb, target_tier))
        })
    {
        let reason = match (kind, chosen) {
            (PlacementKind::Warm, Some(s)) => format!(
                "already loaded in {} on {} ({} tier)",
                s.name,
                s.norm_node(),
                best.tier.as_str()
            ),
            (PlacementKind::Empty, Some(s)) => format!(
                "best {} tier match for empty slot {} on {}",
                best.tier.as_str(),
                s.name,
                s.norm_node()
            ),
            (PlacementKind::NoSlots, _) => {
                format!("best {} tier match for task", best.tier.as_str())
            }
            _ => format!(
                "best {} tier match (swaps into occupied slot)",
                best.tier.as_str()
            ),
        };
        return Ok(finish_pick(
            best,
            chosen,
            kind,
            reason,
            app_note_for(best.mem_key, app_budget, app_note),
        ));
    }

    // 5. Fallback when only smaller models exist: pick the largest capable model.
    let (best, _, chosen, kind) = active
        .iter()
        .copied()
        .map(|c| {
            let (rank, s, k) = best_slot_for(c, has_slots);
            (c, rank, s, k)
        })
        .min_by(|(a, ra, sa, _), (b, rb, sb, _)| {
            b.tier
                .cmp(&a.tier)
                .then_with(|| ra.cmp(rb))
                .then_with(|| pick_order(a, *sa, b, *sb, target_tier))
        })
        .ok_or_else(|| "no eligible model found".to_string())?;
    Ok(finish_pick(
        best,
        chosen,
        kind,
        format!("largest available {} tier fallback", best.tier.as_str()),
        app_note_for(best.mem_key, app_budget, app_note),
    ))
}
