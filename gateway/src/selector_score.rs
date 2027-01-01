// gateway/src/selector_score.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-node, busy-slot, and pin-aware scoring engine for `crate::selector` (issue #58),
//! layered with Tier 2 probabilistic expected-cost routing and Tier 3 benchmark failover.

use super::rank::{
    app_note_for, best_slot_for, finish_pick, pick_order, slot_fits_model, slot_order, Candidate,
    PlacementKind,
};
use super::{
    capability_score_for_model, infer_tier, task_target_tier, BanditContext, PickRequest,
    PickResult, SlotSnapshot, Tier,
};
use crate::config::{Config, ModelSpec};

/// Select the best configured model for `req` given current slot occupancy.
pub fn select_model(
    cfg: &Config,
    slots: &[SlotSnapshot],
    is_downloaded_fn: &dyn Fn(&ModelSpec) -> bool,
    req: &PickRequest,
) -> Result<PickResult, String> {
    select_model_with_bandit(cfg, slots, is_downloaded_fn, req, &BanditContext::default())
}

/// Select the best configured model for `req` with explicit probabilistic bandit context.
pub fn select_model_with_bandit(
    cfg: &Config,
    slots: &[SlotSnapshot],
    is_downloaded_fn: &dyn Fn(&ModelSpec) -> bool,
    req: &PickRequest,
    bandit_ctx: &BanditContext,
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
    // a model that still fits the reduced budget.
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

    // Context-window gating (issue #30).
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

    let (mut target_tier, keywords) = match req.task.as_deref() {
        Some(task) => task_target_tier(task),
        None => (Tier::Medium, Vec::new()),
    };
    let resolved_facet =
        crate::bandit_facets::resolve_target_facet(req.facet.as_deref(), req.task.as_deref());
    let mut eff_modalities = req.required_modalities.clone();
    if let Some(ref fp) = resolved_facet {
        if let Some(seed) = crate::facets::lookup_seed_facet(fp.as_str()) {
            if req.tier.is_none() && (req.task.is_none() || keywords.len() <= 1) {
                target_tier = seed.default_tier;
            }
            for &m in &seed.required_modalities {
                if !eff_modalities.contains(&m) {
                    eff_modalities.push(m);
                }
            }
        }
    }
    if let Some(explicit) = req.tier {
        target_tier = explicit;
    }

    // Tier-1 Modality Gate: filter out models lacking required non-text media inputs/outputs.
    let needs_media_gate = eff_modalities
        .iter()
        .copied()
        .any(|m| m.is_hard_media_gate() || m == crate::facets::Modality::GuiGrounding);
    let pool: Vec<(&String, &ModelSpec)> = if needs_media_gate {
        let mod_matching: Vec<(&String, &ModelSpec)> = pool
            .iter()
            .copied()
            .filter(|(name, spec)| {
                let model_mods = crate::facets::effective_model_modalities(name, spec);
                crate::facets::model_satisfies_modalities(&model_mods, &eff_modalities)
            })
            .collect();
        if mod_matching.is_empty() {
            if req.strict_modality_gate {
                let needed: Vec<&str> = eff_modalities.iter().map(|m| m.as_str()).collect();
                let hint = crate::facets::modality_provisioning_hint(&eff_modalities);
                return Err(format!(
                    "no configured model satisfies required modalities [{}]{hint}",
                    needed.join(", ")
                ));
            }
            pool
        } else {
            mod_matching
        }
    } else {
        let text_pool: Vec<(&String, &ModelSpec)> = pool
            .iter()
            .copied()
            .filter(|(name, spec)| {
                !crate::runtime::engines::is_dedicated_media_runtime(spec.runtime.as_deref())
                    && crate::facets::effective_model_modalities(name, spec)
                        .contains(&crate::facets::Modality::Text)
            })
            .collect();
        if text_pool.is_empty() && !req.strict_modality_gate {
            pool
        } else {
            text_pool
        }
    };

    let stamp_facet_meta = |mut res: PickResult| -> PickResult {
        if let Some(ref fp) = resolved_facet {
            res.facet = Some(fp.as_str().to_string());
        }
        if !eff_modalities.is_empty() {
            res.required_modalities = eff_modalities
                .iter()
                .map(|m| m.as_str().to_string())
                .collect();
        }
        res
    };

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
                    !s.device.eq_ignore_ascii_case("gpu")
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
                        !s.device.eq_ignore_ascii_case("gpu") && s.model.is_none() && !s.is_busy()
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
            let hist_entry = req.history.as_ref().and_then(|h| h.get(name.as_str()));
            let history_score = hist_entry.map(|s| s.composite_score()).unwrap_or(0.0);
            Candidate {
                name: name.as_str(),
                tier: infer_tier(name, spec),
                spec,
                cap_score: capability_score_for_model(
                    name,
                    spec,
                    &keywords,
                    resolved_facet.as_ref(),
                ),
                history_score,
                history_tok_s: hist_entry.map(|s| s.avg_tok_s).filter(|&v| v > 0.0),
                history_ttft_ms: hist_entry.map(|s| s.avg_ttft_ms).filter(|&v| v > 0.0),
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

    // Tier 2: Probabilistic bandit evaluates ALL 4 tiers (GPU, Hybrid, CPU, NVMe)
    // using physics cold-start priors, urgency latency weights, and SLA caps.
    let bandit_cap: Vec<&Candidate<'_>> =
        all_candidates.iter().filter(|c| c.cap_score > 0).collect();
    let bandit_active: Vec<&Candidate<'_>> = if bandit_cap.is_empty() {
        all_candidates.iter().collect()
    } else {
        bandit_cap
    };

    let fallback_source = match crate::bandit::evaluate_candidates(
        cfg,
        slots,
        &bandit_active,
        has_slots,
        target_tier,
        req,
        app_budget,
        app_note.as_deref(),
        bandit_ctx,
    ) {
        Ok(picked) => return Ok(stamp_facet_meta(picked)),
        Err(source) => source,
    };

    // Tier 3 legacy fallback: exclude disk-offload models unless Background urgency
    // was explicitly requested or no RAM/VRAM-resident candidate qualifies.
    let legacy_pool: Vec<&Candidate<'_>> =
        if req.urgency == Some(crate::config::RequestUrgency::Background) {
            all_candidates.iter().collect()
        } else {
            let resident: Vec<&Candidate<'_>> = all_candidates
                .iter()
                .filter(|c| {
                    !c.spec.allow_disk_offload
                        && c.spec.effective_execution_mode() != crate::config::ExecutionMode::Nvme
                })
                .collect();
            if resident.is_empty() {
                all_candidates.iter().collect()
            } else {
                resident
            }
        };
    let cap_matched: Vec<&Candidate<'_>> = legacy_pool
        .iter()
        .copied()
        .filter(|c| c.cap_score > 0)
        .collect();
    let active: Vec<&Candidate<'_>> = if cap_matched.is_empty() {
        legacy_pool
    } else {
        cap_matched
    };

    // Tier 3: Automatic failover to legacy deterministic benchmark/heuristic selector.
    let mut legacy = select_tier3_legacy(
        req,
        &active,
        &effective_slots,
        has_slots,
        target_tier,
        app_budget,
        app_note.as_deref(),
    )?;
    legacy.routing_source = Some(fallback_source);
    Ok(stamp_facet_meta(legacy))
}

fn select_tier3_legacy(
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

    // 2a. Issue #27: Small/triage work prefers an idle dedicated CPU slot.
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
