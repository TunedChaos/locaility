// gateway/src/selector_score.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-node, busy-slot, and pin-aware scoring engine for `crate::selector` (issue #58).

use std::cmp::Ordering;

use super::{
    capability_score, infer_tier, task_target_tier, PickRequest, PickResult, SlotSnapshot, Tier,
};
use crate::config::{Config, ModelSpec};

struct Candidate<'a> {
    name: &'a str,
    tier: Tier,
    cap_score: u8,
    history_score: f64,
    mem_key: f64,
    warm_idle: Option<&'a SlotSnapshot>,
    warm_busy: Option<&'a SlotSnapshot>,
    empty_idle: Option<&'a SlotSnapshot>,
    cpu_warm_idle: Option<&'a SlotSnapshot>,
    cpu_empty_idle: Option<&'a SlotSnapshot>,
    swap_slot: Option<&'a SlotSnapshot>,
}

fn device_rank(device: &str, target_tier: Tier) -> u8 {
    match (target_tier, device.eq_ignore_ascii_case("cpu")) {
        (Tier::Small, true) => 0,
        (Tier::Small, false) => 1,
        (_, false) => 0,
        (_, true) => 1,
    }
}

fn slot_order(a: &SlotSnapshot, b: &SlotSnapshot, target_tier: Tier) -> Ordering {
    a.in_flight
        .cmp(&b.in_flight)
        .then_with(|| device_rank(&a.device, target_tier).cmp(&device_rank(&b.device, target_tier)))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.norm_node().cmp(b.norm_node()))
}

fn pick_order(
    a: &Candidate<'_>,
    sa: Option<&SlotSnapshot>,
    b: &Candidate<'_>,
    sb: Option<&SlotSnapshot>,
    target_tier: Tier,
) -> Ordering {
    b.cap_score
        .cmp(&a.cap_score)
        .then_with(|| {
            sa.map(|s| device_rank(&s.device, target_tier))
                .cmp(&sb.map(|s| device_rank(&s.device, target_tier)))
        })
        .then_with(|| sa.map(|s| s.in_flight).cmp(&sb.map(|s| s.in_flight)))
        .then_with(|| b.history_score.total_cmp(&a.history_score))
        .then_with(|| a.mem_key.total_cmp(&b.mem_key))
        .then_with(|| {
            sa.map(|s| s.name.as_str())
                .cmp(&sb.map(|s| s.name.as_str()))
        })
        .then_with(|| {
            sa.map(SlotSnapshot::norm_node)
                .cmp(&sb.map(SlotSnapshot::norm_node))
        })
        .then_with(|| a.name.cmp(b.name))
}

#[derive(Clone, Copy)]
enum PlacementKind {
    Warm,
    Empty,
    Swap,
    NoSlots,
}

fn finish_pick(
    c: &Candidate<'_>,
    chosen: Option<&SlotSnapshot>,
    kind: PlacementKind,
    reason: String,
    app_note: Option<&str>,
) -> PickResult {
    let loaded_slot = match (kind, chosen) {
        (PlacementKind::Warm, Some(s)) => Some(s.name.clone()),
        _ => None,
    };
    let would_swap = matches!(kind, PlacementKind::Swap);
    let (node, slot, in_flight, max_concurrency, busy, parallel_ready) = match chosen {
        Some(s) => {
            let cap = s.max_concurrency.max(1);
            let is_busy = s.in_flight >= cap;
            let ready_now = !would_swap && !is_busy;
            (
                Some(s.norm_node().to_string()),
                Some(s.name.clone()),
                s.in_flight,
                cap,
                is_busy,
                ready_now,
            )
        }
        None => (None, None, 0, 0, false, false),
    };
    let reason = match app_note {
        Some(note) => format!("{reason}{note}"),
        None => reason,
    };
    PickResult {
        model: c.name.to_string(),
        tier: c.tier,
        loaded_slot,
        would_swap,
        reason,
        node,
        slot,
        in_flight,
        max_concurrency,
        busy,
        parallel_ready,
    }
}

/// The app-guard annotation for a pick (issue #22): shown only when the guard
/// reduced the budget and the picked model still fits within it, so the reason
/// explains a downsize the budget actually caused.
fn app_note_for(picked_mem: f64, app_budget: Option<f64>, app_note: Option<&str>) -> Option<&str> {
    match (app_budget, app_note) {
        (Some(b), Some(note)) if picked_mem <= b => Some(note),
        _ => None,
    }
}

fn slot_fits_model(cfg: &Config, s: &SlotSnapshot, spec: &ModelSpec) -> bool {
    (spec.bypasses_mem_cap(&cfg.runtime) || s.memory_gib >= spec.memory_gib)
        && crate::sched_nodes::pin_matches_slot(
            cfg,
            &s.name,
            s.norm_node(),
            &s.device,
            &s.node_tags,
            Some(spec),
        )
}

/// Select the best configured model for `req` given current slot occupancy.
pub fn select_model(
    cfg: &Config,
    slots: &[SlotSnapshot],
    is_downloaded_fn: &dyn Fn(&ModelSpec) -> bool,
    req: &PickRequest,
) -> Result<PickResult, String> {
    if cfg.models.is_empty() {
        return Err("no models configured in config.json".to_string());
    }
    let has_slots = !slots.is_empty();
    let effective_slots: Vec<&SlotSnapshot> = if !has_slots {
        Vec::new()
    } else {
        let healthy: Vec<&SlotSnapshot> = slots.iter().filter(|s| s.node_healthy).collect();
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

    let max_slot_mem = if !effective_slots.is_empty() {
        effective_slots
            .iter()
            .map(|s| s.memory_gib)
            .fold(0.0_f64, f64::max)
    } else if !cfg.slots.is_empty() {
        cfg.slots
            .iter()
            .map(|s| s.memory_gib)
            .fold(0.0_f64, f64::max)
    } else {
        f64::INFINITY
    };

    // App-aware budget (issue #22): heavy creative/game-dev apps hold VRAM
    // that no config records, so when the guard sees them the selector prefers
    // a model that still fits the reduced budget. An explicit memory_budget_gib
    // overrides the automatic reduction.
    let (app_budget, app_note) = match req.memory_budget_gib {
        Some(v) => (Some(v.max(0.0)), None),
        None => {
            let assessment = crate::app_guard::assess_from_state(&crate::resources::state_dir());
            if assessment.extra_vram_gib > 0.0 {
                let reduced = (max_slot_mem - assessment.extra_vram_gib).max(0.0);
                let note = format!(
                    "; app guard: budget reduced to {reduced:.1} GiB VRAM ({})",
                    assessment.reason.as_deref().unwrap_or("apps hold VRAM")
                );
                (Some(reduced), Some(note))
            } else {
                (None, None)
            }
        }
    };

    let fitting: Vec<(&String, &ModelSpec)> = cfg
        .models
        .iter()
        .filter(|(_, m)| {
            if has_slots {
                effective_slots.iter().any(|s| slot_fits_model(cfg, s, m))
            } else {
                m.bypasses_mem_cap(&cfg.runtime) || m.memory_gib <= max_slot_mem
            }
        })
        .collect();
    if fitting.is_empty() {
        return Err("no configured model fits any compatible slot".to_string());
    }

    let mut budget_excluded = false;
    let fitting: Vec<(&String, &ModelSpec)> = match app_budget {
        Some(b) => {
            let within: Vec<(&String, &ModelSpec)> = fitting
                .iter()
                .copied()
                .filter(|(_, m)| m.bypasses_mem_cap(&cfg.runtime) || m.memory_gib <= b)
                .collect();
            if within.is_empty() {
                fitting
            } else {
                budget_excluded = within.len() < fitting.len();
                within
            }
        }
        None => fitting,
    };
    let app_note = if budget_excluded { app_note } else { None };

    let pool: Vec<(&String, &ModelSpec)> = if req.require_downloaded {
        let dl: Vec<(&String, &ModelSpec)> = fitting
            .iter()
            .copied()
            .filter(|(_, m)| is_downloaded_fn(m))
            .collect();
        if dl.is_empty() {
            fitting
        } else {
            dl
        }
    } else {
        fitting
    };

    // Context-window gating (issue #30): prefer models whose configured context
    // covers `min_context`; if none do, keep the largest-context fallback pool.
    let pool: Vec<(&String, &ModelSpec)> = match req.min_context.filter(|&n| n > 0) {
        Some(min_ctx) => {
            let matching: Vec<(&String, &ModelSpec)> = pool
                .iter()
                .copied()
                .filter(|(_, m)| m.context.is_none_or(|c| c >= min_ctx))
                .collect();
            if matching.is_empty() {
                pool
            } else {
                matching
            }
        }
        None => pool,
    };

    // Exclude disk-offload models from automatic `llm-use pick` unless no
    // RAM/VRAM-resident model qualifies, so slow mmap streaming does not
    // hijack interactive turns.
    let pool: Vec<(&String, &ModelSpec)> = {
        let resident: Vec<(&String, &ModelSpec)> = pool
            .iter()
            .copied()
            .filter(|(_, m)| !m.allow_disk_offload)
            .collect();
        if resident.is_empty() {
            pool
        } else {
            resident
        }
    };

    let (mut target_tier, keywords) = match req.task.as_deref() {
        Some(task) => task_target_tier(task),
        None => (Tier::Medium, Vec::new()),
    };
    if let Some(explicit) = req.tier {
        target_tier = explicit;
    }

    let all_candidates: Vec<Candidate<'_>> = pool
        .into_iter()
        .map(|(name, spec)| {
            let compat: Vec<&SlotSnapshot> = effective_slots
                .iter()
                .copied()
                .filter(|s| slot_fits_model(cfg, s, spec))
                .collect();
            let loaded_count = effective_slots
                .iter()
                .filter(|s| s.model.as_deref() == Some(name.as_str()))
                .count();
            let can_place_empty = loaded_count < spec.max_replicas.max(1);
            let warm_idle = compat
                .iter()
                .copied()
                .filter(|s| s.ready && s.model.as_deref() == Some(name.as_str()) && !s.is_busy())
                .min_by(|a, b| slot_order(a, b, target_tier));
            let warm_busy = compat
                .iter()
                .copied()
                .filter(|s| s.ready && s.model.as_deref() == Some(name.as_str()) && s.is_busy())
                .min_by(|a, b| slot_order(a, b, target_tier));
            let empty_idle = if can_place_empty {
                compat
                    .iter()
                    .copied()
                    .filter(|s| s.model.is_none() && !s.is_busy())
                    .min_by(|a, b| slot_order(a, b, target_tier))
            } else {
                None
            };
            let cpu_warm_idle = compat
                .iter()
                .copied()
                .filter(|s| {
                    s.device.eq_ignore_ascii_case("cpu")
                        && s.ready
                        && s.model.as_deref() == Some(name.as_str())
                        && !s.is_busy()
                })
                .min_by(|a, b| slot_order(a, b, target_tier));
            let cpu_empty_idle = if can_place_empty {
                compat
                    .iter()
                    .copied()
                    .filter(|s| {
                        s.device.eq_ignore_ascii_case("cpu") && s.model.is_none() && !s.is_busy()
                    })
                    .min_by(|a, b| slot_order(a, b, target_tier))
            } else {
                None
            };
            let swap_slot = compat.iter().copied().min_by(|a, b| {
                a.is_busy()
                    .cmp(&b.is_busy())
                    .then_with(|| slot_order(a, b, target_tier))
            });
            let mem_key = if spec.memory_gib > 0.0 {
                spec.memory_gib
            } else {
                spec.size_gib.unwrap_or(999.0)
            };
            let history_score = req
                .history
                .as_ref()
                .and_then(|h| h.get(name.as_str()))
                .map(|s| s.composite_score())
                .unwrap_or(0.0);
            Candidate {
                name: name.as_str(),
                tier: infer_tier(name, spec),
                cap_score: capability_score(spec, &keywords),
                history_score,
                mem_key,
                warm_idle,
                warm_busy,
                empty_idle,
                cpu_warm_idle,
                cpu_empty_idle,
                swap_slot,
            }
        })
        .collect();

    let cap_matched: Vec<&Candidate<'_>> =
        all_candidates.iter().filter(|c| c.cap_score > 0).collect();
    let active: Vec<&Candidate<'_>> = if cap_matched.is_empty() {
        all_candidates.iter().collect()
    } else {
        cap_matched
    };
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
            app_note_for(best.mem_key, app_budget, app_note.as_deref()),
        ));
    }

    // 2a. Issue #27: Small/triage work prefers an idle dedicated CPU slot (warm
    // or empty) over any GPU slot so warm GPU models stay undisturbed.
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
                app_note_for(best.mem_key, app_budget, app_note.as_deref()),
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
            app_note_for(best.mem_key, app_budget, app_note.as_deref()),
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
                app_note_for(best.mem_key, app_budget, app_note.as_deref()),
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
            app_note_for(best.mem_key, app_budget, app_note.as_deref()),
        ));
    }

    // 2e. Issue #58 spillover: when a primary warm slot is saturated, spill to an
    // idle warm or empty compatible slot on another healthy node or CPU slot
    // that still meets `target_tier` (preferring closest tier >= target_tier, then warm before empty).
    // Under-tier idle nodes do not hijack high-tier requests when a warm capable slot exists (step 3).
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
                app_note_for(best.mem_key, app_budget, app_note.as_deref()),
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
                app_note_for(best.mem_key, app_budget, app_note.as_deref()),
            ));
        }
    }

    // 4. Closest tier >= target_tier (warm-idle > empty-idle > warm-busy > swap).
    fn best_slot_for<'a>(
        c: &Candidate<'a>,
        has_slots: bool,
    ) -> (u8, Option<&'a SlotSnapshot>, PlacementKind) {
        if let Some(s) = c.warm_idle {
            (0, Some(s), PlacementKind::Warm)
        } else if let Some(s) = c.empty_idle {
            (1, Some(s), PlacementKind::Empty)
        } else if let Some(s) = c.warm_busy {
            (2, Some(s), PlacementKind::Warm)
        } else if has_slots {
            (3, c.swap_slot, PlacementKind::Swap)
        } else {
            (3, None, PlacementKind::NoSlots)
        }
    }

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
            app_note_for(best.mem_key, app_budget, app_note.as_deref()),
        ));
    }

    // 5. Fallback when only smaller models exist: pick the largest capable model.
    let (best, _, chosen, kind) = active
        .into_iter()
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
        app_note_for(best.mem_key, app_budget, app_note.as_deref()),
    ))
}
