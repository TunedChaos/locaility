// gateway/src/bandit/bandit.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust Thompson Sampling + expected-cost 4-tier probabilistic model router
//! (`gpu`, `hybrid`, `cpu`, `nvme`) with physics priors, urgency SLA filtering,
//! and strict failover to legacy benchmark selection.

use std::collections::BTreeMap;
use std::path::Path;

use crate::bandit_priors::{
    estimate_physics_prior_tok_s, estimate_sharded_prior_tok_s_and_swap, estimate_tier_load_s,
    exceeds_urgency_sla,
};
pub use crate::bandit_priors::{sample_beta, RngSource, SeededRng};
use crate::clock;
use crate::config::{Config, ExecutionMode, ModelSpec, OptimizationProfile, RequestUrgency};
use crate::energy;
use crate::hardware::HardwareInfo;
use crate::scorecard::cache::snapshot_cached;
use crate::scorecard::fingerprint::{
    build_node_fingerprints, compute_arm_fingerprint, derive_config_sharded_fingerprint,
};
use crate::scorecard::store::LoadScorecardsError;
use crate::scorecard::{ModelScorecard, RoutingSource, ScorecardKey};
use crate::selector::{BanditContext, SlotSnapshot, Tier};
use crate::usage::price_local_savings;

#[path = "bandit_candidates.rs"]
mod candidates;
pub(crate) use candidates::evaluate_candidates;

const DEFAULT_TOK_S: f64 = 25.0;
const DEFAULT_TTFT_S: f64 = 0.60;
const CLOUD_REF_TOK_S: f64 = 80.0;
const CLOUD_REF_TTFT_S: f64 = 0.80;
const EMPTY_LOAD_S_PER_GIB: f64 = 0.60;
const SWAP_EVICT_S_PER_GIB: f64 = 0.85;
const CLOUD_REVIEW_COST_RATIO: f64 = 0.30;

/// Slot placement disposition for a feasible `(model, slot)` pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmPlacement {
    WarmIdle,
    WarmBusy,
    EmptyIdle,
    Swap,
    NoSlots,
}

/// One Tier-1-verified feasible local routing arm passed into `try_select_feasible`.
pub struct FeasibleArm<'a> {
    pub cand_idx: usize,
    pub model_name: &'a str,
    pub cap_score: u8,
    pub history_tok_s: Option<f64>,
    pub history_ttft_ms: Option<f64>,
    pub mem_gib: f64,
    pub slot: Option<&'a SlotSnapshot>,
    pub placement: ArmPlacement,
}

/// Selected arm + probabilistic telemetry returned when Tier 2 succeeds.
#[derive(Debug, Clone)]
pub struct BanditChoice {
    pub arm_idx: usize,
    pub cand_idx: usize,
    pub placement: ArmPlacement,
    pub routing_source: RoutingSource,
    pub expected_cost_usd: f64,
    pub direct_cloud_cost_usd: f64,
    pub cloud_bypass: bool,
    pub sampled_p_success: f64,
    pub mean_p_success: f64,
}

/// Outcome of Tier 2 evaluation: either a chosen arm (including cloud-bypass flag)
/// or an explicit Tier 3 failover reason code.
#[derive(Debug, Clone)]
pub enum BanditOutcome {
    Selected(BanditChoice),
    Fallback(RoutingSource),
}

fn tier_token_estimates(tier: Tier, explicit_input: Option<usize>) -> (i64, i64) {
    let (def_in, def_out) = match tier {
        Tier::Small => (1_024_i64, 256_i64),
        Tier::Medium => (4_096_i64, 768_i64),
        Tier::Large => (12_288_i64, 1_536_i64),
    };
    let in_tok = explicit_input
        .filter(|&n| n > 0)
        .map(|n| n as i64)
        .unwrap_or(def_in);
    (in_tok, def_out)
}

fn resolve_arm_mode_and_runtime<'a>(
    cfg: &'a Config,
    arm: &FeasibleArm<'_>,
) -> (ExecutionMode, String, Option<&'a ModelSpec>) {
    let spec = cfg.models.get(arm.model_name);
    let slot_dev = arm.slot.map_or("gpu", |s| s.device.as_str());
    let slot_cfg = arm
        .slot
        .and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name));
    match spec {
        Some(m) => {
            let mode = crate::device::resolve_arm_mode(m, slot_dev);
            let (rt, _) = crate::runtime::engines::resolve_effective_runtime(cfg, slot_cfg, m);
            (mode, rt, Some(m))
        }
        None => (
            ExecutionMode::parse(slot_dev).unwrap_or(ExecutionMode::Gpu),
            cfg.runtime.clone(),
            None,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn estimate_swap_and_run_s(
    cfg: &Config,
    arm: &FeasibleArm<'_>,
    card: &ModelScorecard,
    output_tokens: i64,
    mode: ExecutionMode,
    runtime: &str,
    spec: Option<&ModelSpec>,
    hw: Option<&HardwareInfo>,
) -> (f64, f64) {
    let slot_cfg = arm
        .slot
        .and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name));
    let shard_count = slot_cfg
        .filter(|s| s.is_sharded())
        .map(|s| crate::sharding::split::normalize_shard_nodes(&s.shard_nodes).len())
        .unwrap_or(0);
    let non_gpu_mode = !matches!(mode, ExecutionMode::Auto | ExecutionMode::Gpu)
        || runtime != "static"
            && matches!(
                runtime,
                "bitnet" | "ktransformers" | "airllm" | "ik_llamacpp"
            );
    let sharded_prior = (shard_count > 1)
        .then(|| {
            spec.map(|m| {
                estimate_sharded_prior_tok_s_and_swap(
                    m,
                    hw,
                    runtime,
                    shard_count,
                    1_000,
                    false,
                    matches!(arm.placement, ArmPlacement::Swap),
                )
            })
        })
        .flatten();
    let physics = if let Some((st, sttft, _)) = sharded_prior {
        Some((st, sttft))
    } else if non_gpu_mode {
        spec.map(|m| estimate_physics_prior_tok_s(mode, m, hw, runtime))
    } else {
        None
    };

    let tok_s = if card.ewma_tok_s > 0.5 {
        card.ewma_tok_s
    } else {
        arm.history_tok_s
            .filter(|v| v.is_finite() && *v > 0.5)
            .or_else(|| physics.map(|(t, _)| t))
            .unwrap_or(DEFAULT_TOK_S)
    };
    let ttft_s = if card.ewma_latency_ms > 0.0 && card.ewma_tok_s <= 0.5 {
        (card.ewma_latency_ms / 1000.0).min(30.0)
    } else {
        arm.history_ttft_ms
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|ms| (ms / 1000.0).min(15.0))
            .or_else(|| physics.map(|(_, ttft)| ttft))
            .unwrap_or(DEFAULT_TTFT_S)
    };
    let t_run = ((output_tokens.max(1) as f64) / tok_s + ttft_s).max(0.05);

    let gib = arm.mem_gib.clamp(0.5, 256.0);
    let read_mb_s = hw
        .and_then(|h| h.storage.first())
        .map_or(3000.0, |s| s.est_read_mb_s.max(100.0));
    let t_swap = match arm.placement {
        ArmPlacement::WarmIdle | ArmPlacement::NoSlots => 0.0,
        ArmPlacement::WarmBusy => {
            let inflight = arm.slot.map_or(1, |s| s.in_flight.max(1)) as f64;
            let cap = arm.slot.map_or(1, |s| s.max_concurrency.max(1)) as f64;
            ((inflight / cap) * t_run * 0.5).max(0.25)
        }
        ArmPlacement::EmptyIdle => {
            if let Some((_, _, s_swap)) = sharded_prior {
                s_swap
            } else if non_gpu_mode {
                estimate_tier_load_s(
                    mode,
                    false,
                    gib,
                    spec.and_then(|m| m.vram_need_gib),
                    spec.and_then(|m| m.ram_need_gib),
                    read_mb_s,
                )
            } else {
                gib * EMPTY_LOAD_S_PER_GIB
            }
        }
        ArmPlacement::Swap => {
            if let Some((_, _, s_swap)) = sharded_prior {
                s_swap
            } else if let Some(sp) = spec.filter(|sp| {
                crate::runtime::lora_media::is_hot_lora_sibling_on_slot(
                    cfg,
                    sp,
                    arm.slot.and_then(|s| s.model.as_deref()),
                )
            }) {
                crate::runtime::lora_media::hot_lora_swap_s(sp)
            } else if non_gpu_mode {
                estimate_tier_load_s(
                    mode,
                    true,
                    gib,
                    spec.and_then(|m| m.vram_need_gib),
                    spec.and_then(|m| m.ram_need_gib),
                    read_mb_s,
                )
            } else {
                gib * SWAP_EVICT_S_PER_GIB
            }
        }
    };
    (t_swap, t_run)
}

#[allow(clippy::too_many_arguments)]
fn compute_expected_cost_usd(
    p_success: f64,
    card: &ModelScorecard,
    c_cloud_full: f64,
    c_cloud_review: f64,
    c_kwh: f64,
    t_swap_s: f64,
    t_run_s: f64,
    base_lambda: f64,
    power_w: f64,
    urgency_mult: f64,
) -> f64 {
    let p = if p_success.is_finite() {
        p_success.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let expected_retries = if card.total_runs > 0 && card.ewma_cloud_reviews.is_finite() {
        card.ewma_cloud_reviews.max(0.0)
    } else {
        (1.0 - p).max(0.0)
    };
    let lambda = base_lambda * urgency_mult;
    let cost = (1.0 - p) * c_cloud_full.max(0.0)
        + expected_retries * c_cloud_review.max(0.0)
        + power_w * c_kwh.max(0.0)
        + lambda * (t_swap_s.max(0.0) + t_run_s.max(0.0));
    if cost.is_finite() && cost >= 0.0 {
        cost
    } else {
        c_cloud_full.max(0.0)
    }
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

/// Evaluate Tier 2 probabilistic expected-cost routing across Tier-1-verified `arms`.
#[cfg(test)]
pub fn try_select_feasible(
    cfg: &Config,
    slots: &[SlotSnapshot],
    arms: &[FeasibleArm<'_>],
    target_tier: Tier,
    bandit_ctx: &BanditContext,
) -> BanditOutcome {
    try_select_feasible_with_facets(
        cfg,
        slots,
        arms,
        target_tier,
        None,
        None,
        None,
        None,
        &[],
        None,
        false,
        bandit_ctx,
    )
}

/// Evaluate Tier 2 probabilistic routing with hierarchical capability facet shrinkage and modality awareness.
#[allow(clippy::too_many_arguments)]
pub fn try_select_feasible_with_facets(
    cfg: &Config,
    slots: &[SlotSnapshot],
    arms: &[FeasibleArm<'_>],
    target_tier: Tier,
    urgency_override: Option<RequestUrgency>,
    max_latency_s: Option<f64>,
    role_hint: Option<&str>,
    facet_hint: Option<&str>,
    required_modalities: &[crate::facets::Modality],
    optimize_override: Option<OptimizationProfile>,
    disable_downtier: bool,
    bandit_ctx: &BanditContext,
) -> BanditOutcome {
    if !cfg.router.enabled {
        return BanditOutcome::Fallback(RoutingSource::FallbackDisabled);
    }
    if arms.is_empty() {
        return BanditOutcome::Fallback(RoutingSource::FallbackColdStart);
    }

    let effective_state_dir = bandit_ctx
        .state_dir
        .as_deref()
        .map(Path::to_path_buf)
        .or_else(|| {
            cfg.source_path
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(crate::resources::state_dir);

    let node_fps = build_node_fingerprints(cfg, slots, bandit_ctx.remote_fingerprints.as_ref());
    let mut arm_triples: Vec<(String, String, String)> = Vec::new();
    let mut arm_meta: Vec<(String, String, ExecutionMode, String, Option<&ModelSpec>)> =
        Vec::with_capacity(arms.len());
    for arm in arms {
        let node = arm
            .slot
            .map_or("local", SlotSnapshot::norm_node)
            .to_string();
        let base_fp = node_fps
            .get(&node)
            .cloned()
            .unwrap_or_else(|| "fp_default".to_string());
        let slot_cfg = arm
            .slot
            .and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name));
        let (mode, eff_rt, spec) = resolve_arm_mode_and_runtime(cfg, arm);
        let arm_fp = if let Some(sc) = slot_cfg.filter(|s| s.is_sharded()) {
            derive_config_sharded_fingerprint(cfg, sc, &eff_rt, &node_fps)
        } else {
            compute_arm_fingerprint(&base_fp, mode, &eff_rt, &cfg.runtime)
        };
        let triple = (node.clone(), arm_fp.clone(), arm.model_name.to_string());
        if !arm_triples.contains(&triple) {
            arm_triples.push(triple);
        }
        arm_meta.push((node, arm_fp, mode, eff_rt, spec));
    }

    let snap = match snapshot_cached(&effective_state_dir) {
        Ok(Some(s)) => s,
        Ok(None) => return BanditOutcome::Fallback(RoutingSource::FallbackColdStart),
        Err(LoadScorecardsError::StoreError(msg)) => {
            eprintln!("locaility-gateway: bandit scorecard lookup failed ({msg}); falling back");
            return BanditOutcome::Fallback(RoutingSource::FallbackStoreError);
        }
        Err(LoadScorecardsError::InvalidPosterior(msg)) => {
            eprintln!("locaility-gateway: {msg}; falling back to legacy selector");
            return BanditOutcome::Fallback(RoutingSource::FallbackInvalidPosterior);
        }
        Err(LoadScorecardsError::StaleHardware) => {
            return BanditOutcome::Fallback(RoutingSource::FallbackStaleHardware);
        }
    };
    let loaded_cards = match snap.match_arms(&node_fps, target_tier, &arm_triples) {
        Ok(m) => m,
        Err(LoadScorecardsError::StaleHardware) => {
            return BanditOutcome::Fallback(RoutingSource::FallbackStaleHardware);
        }
        Err(LoadScorecardsError::InvalidPosterior(msg)) => {
            eprintln!("locaility-gateway: {msg}; falling back to legacy selector");
            return BanditOutcome::Fallback(RoutingSource::FallbackInvalidPosterior);
        }
        Err(LoadScorecardsError::StoreError(msg)) => {
            eprintln!("locaility-gateway: bandit scorecard lookup failed ({msg}); falling back");
            return BanditOutcome::Fallback(RoutingSource::FallbackStoreError);
        }
    };

    let target_facet = crate::bandit_facets::resolve_target_facet(facet_hint, role_hint);
    let model_intel = crate::profiles::model_intel::load_verified_model_intel(&effective_state_dir);
    let has_facet_evidence = crate::bandit_facets::has_any_empirical_facet_card(
        &snap,
        &arm_triples,
        target_facet.as_ref(),
        target_tier,
    );
    if loaded_cards.is_empty() && model_intel.is_none() && !has_facet_evidence {
        return BanditOutcome::Fallback(RoutingSource::FallbackColdStart);
    }

    let mut rng = match bandit_ctx.rng_seed {
        Some(seed) => SeededRng::new(seed),
        None => SeededRng::from_system_entropy(),
    };

    let urgency = urgency_override.unwrap_or(cfg.router.default_urgency);
    let urgency_mult = urgency.lambda_multiplier();
    let (prompt_tok, output_tok) = tier_token_estimates(target_tier, bandit_ctx.input_tokens);
    let in_rate = if cfg.gateway.cloud_input_usd_per_1m.is_finite()
        && cfg.gateway.cloud_input_usd_per_1m >= 0.0
    {
        cfg.gateway.cloud_input_usd_per_1m
    } else {
        3.0
    };
    let out_rate = if cfg.gateway.cloud_output_usd_per_1m.is_finite()
        && cfg.gateway.cloud_output_usd_per_1m >= 0.0
    {
        cfg.gateway.cloud_output_usd_per_1m
    } else {
        15.0
    };
    let ups_ob = crate::energy::ups::latest_ups_snapshot().on_battery_active;
    let policy =
        crate::optimization::resolve_optimization_policy(cfg, role_hint, optimize_override, ups_ob);
    let c_cloud_full = price_local_savings(prompt_tok, 0, output_tok, in_rate, out_rate).max(0.0);
    let c_cloud_review = (CLOUD_REVIEW_COST_RATIO * c_cloud_full).max(0.0);
    let lambda = policy.lambda_usd_per_s * urgency_mult;
    let t_cloud_est = (output_tok.max(1) as f64) / CLOUD_REF_TOK_S + CLOUD_REF_TTFT_S;
    let c_cloud_direct = (c_cloud_full + lambda * t_cloud_est).max(0.0);

    let energy_cfg = energy::load_config(Some(&effective_state_dir.join("config.json")));
    let configured_kwh_rate = energy_cfg
        .cost_per_kwh
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(cfg.router.default_kwh_usd);

    let max_explore_tier = Tier::parse(&cfg.router.exploration_max_tier).unwrap_or(Tier::Medium);
    let has_mature_candidate = loaded_cards
        .values()
        .any(|c| c.is_seeded || c.effective_samples() >= cfg.router.min_mature_samples);
    let restrict_exploration = policy.suppress_exploration
        || (target_tier > max_explore_tier
            && has_mature_candidate
            && (cfg.router.exploration_budget_ratio <= 0.0
                || rng.next_f64_open01() >= cfg.router.exploration_budget_ratio));

    let now_iso = clock::utc_now_iso();
    let mut sampled_probs: BTreeMap<(String, String, String), (f64, ModelScorecard)> =
        BTreeMap::new();
    for (node, arm_fp, model) in &arm_triples {
        let base_card = loaded_cards
            .get(&(node.clone(), arm_fp.clone(), model.clone()))
            .cloned()
            .unwrap_or_else(|| {
                ModelScorecard::ephemeral_neutral_prior(
                    ScorecardKey::new(node.clone(), arm_fp.clone(), model.clone(), target_tier),
                    cfg.router.prior_strength,
                    &now_iso,
                )
            });
        let model_spec = cfg.models.get(model);
        let ext_card = crate::bandit_joint::fuse_model_external_prior(
            &base_card,
            model,
            model_spec,
            role_hint,
            model_intel.as_ref(),
        );
        let card = crate::bandit_facets::fuse_hierarchical_facet_posterior(
            &ext_card,
            &snap,
            model,
            model_spec,
            target_facet.as_ref(),
            required_modalities,
            target_tier,
        );
        let is_mature = card.is_seeded || card.effective_samples() >= cfg.router.min_mature_samples;
        let p_draw = if policy.rank_by_lcb || (restrict_exploration && !is_mature) {
            card.posterior_lcb().clamp(0.05, 0.99)
        } else {
            match sample_beta(&mut rng, card.alpha, card.beta) {
                Some(p) => p,
                None => return BanditOutcome::Fallback(RoutingSource::FallbackInvalidPosterior),
            }
        };
        sampled_probs.insert(
            (node.clone(), arm_fp.clone(), model.clone()),
            (p_draw, card),
        );
    }

    let local_hw =
        if cfg.runtime != "static" || std::env::var_os("LOCAILITY_HARDWARE_JSON").is_some() {
            crate::hardware::cached_detect_info().ok()
        } else {
            None
        };

    let mut eff_router = cfg.router.clone();
    eff_router.max_downtier_quality_drop = policy.max_downtier_drop;
    if disable_downtier {
        eff_router.allow_verified_downtier = false;
    }
    let (qualifies, active_gibs, q_floor) = crate::bandit_rightsize::evaluate_arm_qualifications(
        arms,
        &arm_meta,
        &loaded_cards,
        target_tier,
        &eff_router,
    );

    // Evaluate SLA compliance first; only enforce SLA filtering when at least one arm passes.
    let eff_sla = cfg.router.interactive_max_latency_s * policy.interactive_sla_scale;
    let timings: Vec<(f64, f64, bool)> = arms
        .iter()
        .enumerate()
        .map(|(idx, arm)| {
            let (ref node, ref arm_fp, mode, ref eff_rt, spec) = arm_meta[idx];
            let (_, card) =
                &sampled_probs[&(node.clone(), arm_fp.clone(), arm.model_name.to_string())];
            let hw_ref = (node == "local").then_some(local_hw.as_ref()).flatten();
            let (t_swap, t_run) =
                estimate_swap_and_run_s(cfg, arm, card, output_tok, mode, eff_rt, spec, hw_ref);
            let breaches = exceeds_urgency_sla(urgency, eff_sla, max_latency_s, t_swap, t_run);
            (t_swap, t_run, breaches)
        })
        .collect();
    let any_passes_sla = timings
        .iter()
        .enumerate()
        .any(|(i, (_, _, breaches))| qualifies[i] && !*breaches);

    type ArmPick<'b> = (
        f64,
        usize,
        usize,
        &'b FeasibleArm<'b>,
        &'b ModelScorecard,
        f64,
        f64,
    );
    let arm_tie_cmp = |a: &FeasibleArm<'_>, b: &FeasibleArm<'_>| {
        let dev_a = a.slot.map_or("gpu", |s| s.device.as_str());
        let dev_b = b.slot.map_or("gpu", |s| s.device.as_str());
        b.cap_score
            .cmp(&a.cap_score)
            .then_with(|| {
                crate::selector::rank::device_rank(dev_a, target_tier)
                    .cmp(&crate::selector::rank::device_rank(dev_b, target_tier))
            })
            .then_with(|| a.mem_gib.total_cmp(&b.mem_gib))
            .then_with(|| a.model_name.cmp(b.model_name))
    };

    let mut best: Option<ArmPick<'_>> = None;
    let mut best_local_viable: Option<ArmPick<'_>> = None;
    for (idx, arm) in arms.iter().enumerate() {
        let (t_swap, t_run, breaches_sla) = timings[idx];
        if !qualifies[idx] || (any_passes_sla && breaches_sla) {
            continue;
        }
        let (ref node, ref arm_fp, _, _, _) = arm_meta[idx];
        let Some((p_draw, card)) =
            sampled_probs.get(&(node.clone(), arm_fp.clone(), arm.model_name.to_string()))
        else {
            continue;
        };
        let wh = if card.ewma_wh > 0.0 {
            card.ewma_wh
        } else if let Some(sc) = arm
            .slot
            .and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name))
            .filter(|s| s.is_sharded())
        {
            let total_w: f64 = crate::sharding::split::normalize_shard_nodes(&sc.shard_nodes)
                .iter()
                .filter_map(|n| snap.live_watts(n))
                .sum();
            (total_w * (t_run / 3600.0)).max(0.0)
        } else {
            snap.live_watts(node)
                .map(|w| (w * (t_run / 3600.0)).max(0.0))
                .unwrap_or(0.0)
        };
        let c_kwh = if wh > 0.0 && configured_kwh_rate.is_finite() && configured_kwh_rate > 0.0 {
            (wh / 1000.0) * configured_kwh_rate
        } else {
            0.0
        };
        let mut sampled_cost = compute_expected_cost_usd(
            *p_draw,
            card,
            c_cloud_full,
            c_cloud_review,
            c_kwh,
            t_swap,
            t_run,
            policy.lambda_usd_per_s,
            policy.power_weight,
            urgency_mult,
        );
        if arm.cap_score >= 2 {
            sampled_cost = (sampled_cost - 1e-7).max(0.0);
        }
        sampled_cost += crate::bandit_rightsize::minimal_sufficient_footprint_usd(
            active_gibs[idx],
            arm.mem_gib,
            card.posterior_mean() >= q_floor,
            &eff_router,
        );

        let mean_cost = compute_expected_cost_usd(
            card.posterior_mean(),
            card,
            c_cloud_full,
            c_cloud_review,
            c_kwh,
            t_swap,
            t_run,
            policy.lambda_usd_per_s,
            policy.power_weight,
            urgency_mult,
        );

        let replace = match best {
            None => true,
            Some((best_cost, _, _, best_arm, _, _, _)) => sampled_cost
                .total_cmp(&best_cost)
                .then_with(|| arm_tie_cmp(arm, best_arm))
                .is_lt(),
        };
        if replace {
            best = Some((
                sampled_cost,
                idx,
                arm.cand_idx,
                arm,
                card,
                *p_draw,
                mean_cost,
            ));
        }

        let arm_would_bypass = cfg.router.cloud_bypass_enabled
            && card.total_runs >= cfg.router.min_bypass_samples
            && c_cloud_direct > 0.0
            && mean_cost > c_cloud_direct;
        if !arm_would_bypass {
            let replace_viable = match best_local_viable {
                None => true,
                Some((best_mcost, _, _, best_arm, _, _, _)) => mean_cost
                    .total_cmp(&best_mcost)
                    .then_with(|| arm_tie_cmp(arm, best_arm))
                    .is_lt(),
            };
            if replace_viable {
                best_local_viable =
                    Some((mean_cost, idx, arm.cand_idx, arm, card, *p_draw, mean_cost));
            }
        }
    }

    let Some((
        _,
        mut arm_idx,
        mut cand_idx,
        mut chosen_arm,
        mut chosen_card,
        mut sampled_p,
        mut mean_cost,
    )) = best
    else {
        return BanditOutcome::Fallback(RoutingSource::FallbackColdStart);
    };

    let mut cloud_bypass = cfg.router.cloud_bypass_enabled
        && chosen_card.total_runs >= cfg.router.min_bypass_samples
        && c_cloud_direct > 0.0
        && mean_cost > c_cloud_direct;

    // Never escalate to cloud solely because an exploratory high-variance Thompson
    // draw beat a proven local incumbent whose posterior-mean expected cost beats cloud.
    if cloud_bypass {
        if let Some((_, v_aidx, v_cidx, v_arm, v_card, v_p, v_mcost)) = best_local_viable {
            arm_idx = v_aidx;
            cand_idx = v_cidx;
            chosen_arm = v_arm;
            chosen_card = v_card;
            sampled_p = v_p;
            mean_cost = v_mcost;
            cloud_bypass = false;
        }
    }

    let routing_source = if cloud_bypass {
        RoutingSource::BanditCloudBypass
    } else {
        RoutingSource::BanditPrimary
    };

    BanditOutcome::Selected(BanditChoice {
        arm_idx,
        cand_idx,
        placement: chosen_arm.placement,
        routing_source,
        expected_cost_usd: round6(mean_cost),
        direct_cloud_cost_usd: round6(c_cloud_direct),
        cloud_bypass,
        sampled_p_success: (sampled_p * 1000.0).round() / 1000.0,
        mean_p_success: (chosen_card.posterior_mean() * 1000.0).round() / 1000.0,
    })
}

#[cfg(test)]
#[path = "bandit_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "bandit_4tier_tests.rs"]
mod four_tier_tests;
