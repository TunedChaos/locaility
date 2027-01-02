// crates/locaility-domain/src/bandit/bandit_rightsize.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Quality-floored cross-tier right-sizing, MoE active-compute footprint estimation,
//! minimal-sufficient tie-breaking, and dry-run routing decision explanations.

use std::path::Path;

use serde::Serialize;

use crate::config::{Config, ModelSpec, RequestUrgency, RouterConfig};
use crate::scorecard::cache::snapshot_cached;
use crate::scorecard::fingerprint::{build_node_fingerprints, compute_arm_fingerprint};
use crate::scorecard::ModelScorecard;
use crate::selector::{
    capability_score, infer_tier, parse_params_b_from_text, task_target_tier, BanditContext,
    PickRequest, SlotSnapshot, Tier,
};
use crate::strategy::analyze_prompt;

const SENTINEL_MEM_GIB: f64 = 999.0;
const MIN_MEM_GIB: f64 = 0.5;
const MAX_MEM_GIB: f64 = 256.0;
const SIZE_TO_MEM_FACTOR: f64 = 1.18;
const GIB_PER_PARAM_B: f64 = 0.62;
const PARAMS_OVERHEAD_GIB: f64 = 0.8;
const MIN_MOE_ACTIVE_RATIO: f64 = 0.12;
const MAX_ACTIVE_PARAMS_B: f64 = 1000.0;
const DEFAULT_QUALITY_FLOOR: f64 = 0.85;
const ACTIVE_COMPUTE_USD_PER_GIB: f64 = 0.00010;
const TOTAL_MEM_USD_PER_GIB: f64 = 0.00006;

fn positive(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x > 0.0)
}

fn sanitize_mem(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 || v >= SENTINEL_MEM_GIB {
        16.0
    } else {
        v.clamp(MIN_MEM_GIB, MAX_MEM_GIB)
    }
}

fn match_active_token(text: &str, start: usize) -> Option<(f64, usize)> {
    let bytes = text.as_bytes();
    let mut j = start;
    if j >= bytes.len() || (bytes[j] | 0x20) != b'a' {
        return None;
    }
    j += 1;
    let num_start = j;
    while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
        j += 1;
    }
    if j == num_start || j >= bytes.len() || (bytes[j] | 0x20) != b'b' {
        return None;
    }
    let next_ok = j + 1 >= bytes.len() || !bytes[j + 1].is_ascii_alphanumeric();
    if !next_ok {
        return None;
    }
    let value = text.get(num_start..j)?.parse::<f64>().ok()?;
    if !value.is_finite() || value <= 0.0 || value >= MAX_ACTIVE_PARAMS_B {
        return None;
    }
    Some((value, j + 1))
}

/// Extract MoE active parameter billions from tokens such as `-A3B`, `-a3.5b`, or `_A2B`.
pub fn parse_active_params_b(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let mut best: Option<f64> = None;
    let mut idx = 0usize;
    while idx < bytes.len() {
        let at_boundary = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        if at_boundary {
            if let Some((value, next)) = match_active_token(text, idx) {
                best = Some(best.map_or(value, |cur| cur.max(value)));
                idx = next;
                continue;
            }
        }
        idx += 1;
    }
    best
}

/// Resident memory estimate for one arm. Never leaks the `999.0` sort sentinel.
pub fn estimate_arm_memory_gib(
    name: &str,
    spec: &ModelSpec,
    tier: Tier,
    slot: Option<&SlotSnapshot>,
) -> f64 {
    if let Some(declared) = positive(Some(spec.memory_gib)).filter(|v| *v < SENTINEL_MEM_GIB) {
        return sanitize_mem(declared);
    }
    if let Some(sz) = positive(spec.size_gib) {
        return sanitize_mem(sz * SIZE_TO_MEM_FACTOR);
    }
    let params = positive(spec.params_b)
        .or_else(|| spec.source.as_deref().and_then(parse_params_b_from_text))
        .or_else(|| parse_params_b_from_text(name));
    let raw = if let Some(p) = params {
        p * GIB_PER_PARAM_B + PARAMS_OVERHEAD_GIB
    } else {
        match tier {
            Tier::Small => 3.0,
            Tier::Medium => 8.0,
            Tier::Large => 16.0,
        }
    };
    let slot_cap = slot
        .map(|s| s.memory_gib)
        .filter(|m| m.is_finite() && *m > MIN_MEM_GIB);
    match slot_cap {
        Some(cap) if params.is_none() && cap < raw => sanitize_mem(cap),
        _ => sanitize_mem(raw),
    }
}

/// Per-token active compute footprint in GiB, scaling MoE models by active/total ratio.
pub fn estimate_active_compute_gib(
    name: &str,
    spec: &ModelSpec,
    tier: Tier,
    total_mem_gib: f64,
) -> f64 {
    let base_mem =
        if total_mem_gib.is_finite() && total_mem_gib > 0.0 && total_mem_gib < SENTINEL_MEM_GIB {
            total_mem_gib
        } else {
            estimate_arm_memory_gib(name, spec, tier, None)
        };
    let total_b = positive(spec.params_b)
        .or_else(|| spec.source.as_deref().and_then(parse_params_b_from_text))
        .or_else(|| parse_params_b_from_text(name));
    let active_b = positive(spec.active_params_b)
        .or_else(|| spec.source.as_deref().and_then(parse_active_params_b))
        .or_else(|| parse_active_params_b(name));
    match (total_b, active_b) {
        (Some(tot), Some(act)) if act < tot => {
            let ratio = (act / tot).clamp(MIN_MOE_ACTIVE_RATIO, 1.0);
            (base_mem * ratio).max(MIN_MEM_GIB)
        }
        _ => base_mem.max(MIN_MEM_GIB),
    }
}

/// Minimum acceptable posterior LCB/mean for a lower-tier model competing on `target_tier`.
pub fn quality_floor_for_incumbent(best_incumbent_mean: f64, cfg: &RouterConfig) -> f64 {
    if !best_incumbent_mean.is_finite() || best_incumbent_mean <= 0.0 {
        return DEFAULT_QUALITY_FLOOR;
    }
    let drop = if cfg.max_downtier_quality_drop.is_finite() {
        cfg.max_downtier_quality_drop.clamp(0.0, 0.25)
    } else {
        0.02
    };
    (best_incumbent_mean - drop).clamp(0.80, 0.99)
}

/// Verify whether `arm_tier` is permitted to compete on `target_tier` when at least one
/// feasible `>= target_tier` model exists.
pub fn check_tier_qualification(
    arm_tier: Tier,
    target_tier: Tier,
    stored_card: Option<&ModelScorecard>,
    best_incumbent_mean: f64,
    cfg: &RouterConfig,
) -> Result<(), &'static str> {
    if arm_tier >= target_tier {
        return Ok(());
    }
    if !cfg.allow_verified_downtier {
        return Err("downtier_disabled");
    }
    let Some(card) = stored_card else {
        return Err("uncalibrated_for_target_tier");
    };
    if card.total_runs == 0
        || (!card.is_seeded && card.effective_samples() < cfg.min_mature_samples)
    {
        return Err("insufficient_empirical_runs");
    }
    let floor = quality_floor_for_incumbent(best_incumbent_mean, cfg);
    if card.posterior_lcb() < floor || card.posterior_mean() < floor {
        return Err("below_quality_floor");
    }
    Ok(())
}

/// Query latest live or sampled wattage for `node_id` from `locaility.db`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn live_node_watts(
    conn: Option<&rusqlite::Connection>,
    node_id: &str,
    device: &str,
) -> Option<f64> {
    let conn = conn?;
    let w: Option<f64> = if node_id == "local" {
        conn.query_row(
            "SELECT COALESCE(wall_w, total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
             FROM energy_samples ORDER BY ts DESC LIMIT 1",
            [],
            |r| r.get::<_, Option<f64>>(0),
        )
        .ok()
        .flatten()
    } else {
        conn.query_row(
            "SELECT COALESCE(wall_w, total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
             FROM node_energy_samples WHERE node = ?1 ORDER BY ts DESC LIMIT 1",
            rusqlite::params![node_id],
            |r| r.get::<_, Option<f64>>(0),
        )
        .ok()
        .flatten()
    };
    let _ = device;
    w.filter(|v| v.is_finite() && *v > 0.0)
}

/// Small slot/compute conservation cost added to `sampled_cost` among quality-qualified arms
/// so minimal-sufficient models win ties without evicting warm VRAM unnecessarily.
pub fn minimal_sufficient_footprint_usd(
    active_compute_gib: f64,
    total_mem_gib: f64,
    meets_quality_floor: bool,
    cfg: &RouterConfig,
) -> f64 {
    if !cfg.prefer_minimal_sufficient || !meets_quality_floor {
        return 0.0;
    }
    let act = active_compute_gib.clamp(MIN_MEM_GIB, MAX_MEM_GIB);
    let tot = total_mem_gib.clamp(MIN_MEM_GIB, MAX_MEM_GIB);
    (ACTIVE_COMPUTE_USD_PER_GIB * act + TOTAL_MEM_USD_PER_GIB * tot).max(0.0)
}

/// Evaluate cross-tier qualification and minimal-sufficient footprint adjustments for `bandit.rs`.
pub fn evaluate_arm_qualifications(
    arms: &[crate::bandit::FeasibleArm<'_>],
    arm_meta: &[(
        String,
        String,
        crate::config::ExecutionMode,
        String,
        Option<&ModelSpec>,
    )],
    loaded_cards: &std::collections::BTreeMap<(String, String, String), ModelScorecard>,
    target_tier: Tier,
    cfg: &RouterConfig,
) -> (Vec<bool>, Vec<f64>, f64) {
    let arm_tiers: Vec<Tier> = arms
        .iter()
        .enumerate()
        .map(|(i, a)| {
            if crate::runtime::engines::is_dedicated_media_runtime(Some(&arm_meta[i].3)) {
                return target_tier;
            }
            arm_meta[i]
                .4
                .map_or(target_tier, |sp| infer_tier(a.model_name, sp))
        })
        .collect();
    let any_meets_tier = arm_tiers.iter().any(|&t| t >= target_tier);
    let best_inc_mean = arms
        .iter()
        .enumerate()
        .filter(|(i, _)| arm_tiers[*i] >= target_tier)
        .filter_map(|(i, a)| {
            loaded_cards
                .get(&(
                    arm_meta[i].0.clone(),
                    arm_meta[i].1.clone(),
                    a.model_name.to_string(),
                ))
                .map(ModelScorecard::posterior_mean)
        })
        .fold(0.0_f64, f64::max);
    let q_floor = quality_floor_for_incumbent(best_inc_mean, cfg);
    let mut qualifies = Vec::with_capacity(arms.len());
    let mut active_gibs = Vec::with_capacity(arms.len());
    for (i, a) in arms.iter().enumerate() {
        let card = loaded_cards.get(&(
            arm_meta[i].0.clone(),
            arm_meta[i].1.clone(),
            a.model_name.to_string(),
        ));
        let ok = !any_meets_tier
            || check_tier_qualification(arm_tiers[i], target_tier, card, best_inc_mean, cfg)
                .is_ok();
        let act = arm_meta[i].4.map_or(a.mem_gib, |sp| {
            estimate_active_compute_gib(a.model_name, sp, arm_tiers[i], a.mem_gib)
        });
        qualifies.push(ok);
        active_gibs.push(act);
    }
    (qualifies, active_gibs, q_floor)
}

#[derive(Debug, Clone, Serialize)]
pub struct ArmDecisionRow {
    pub model: String,
    pub node: String,
    pub slot: Option<String>,
    pub model_tier: String,
    pub active_compute_gib: f64,
    pub est_memory_gib: f64,
    pub qualifies: bool,
    pub qualify_note: String,
    pub posterior_mean: f64,
    pub posterior_lcb: f64,
    pub total_runs: u64,
    pub is_seeded: bool,
    pub est_tok_s: f64,
    pub t_swap_s: f64,
    pub expected_cost_usd: f64,
    pub selected: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DecisionExplanation {
    pub effective_profile: String,
    pub inferred_task: String,
    pub inferred_tier: String,
    #[serde(default)]
    pub inferred_facet: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_modalities: Vec<String>,
    pub input_tokens: usize,
    pub signals: Vec<String>,
    pub quality_floor: f64,
    pub selected_model: Option<String>,
    pub selected_node: Option<String>,
    pub selected_slot: Option<String>,
    pub routing_source: String,
    pub expected_cost_usd: Option<f64>,
    pub direct_cloud_cost_usd: Option<f64>,
    pub cloud_bypass: bool,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_critic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub critic_independence: Option<String>,
    pub arms: Vec<ArmDecisionRow>,
}

/// Build a deterministic dry-run explanation of how a prompt/task routes across feasible arms.
#[allow(clippy::too_many_arguments)]
pub fn explain_decision(
    cfg: &Config,
    slots: &[SlotSnapshot],
    state_dir: &Path,
    prompt: &str,
    task_hint: Option<&str>,
    tier_override: Option<Tier>,
    urgency: Option<RequestUrgency>,
    optimize: Option<crate::config::OptimizationProfile>,
    allow_swap: bool,
) -> DecisionExplanation {
    let analysis = analyze_prompt(prompt, None, task_hint, None, None, None);
    let eff_task = task_hint
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&analysis.inferred_task)
        .to_string();
    let (task_tier, keywords) = task_target_tier(&eff_task);
    let target_tier = tier_override.unwrap_or_else(|| {
        if prompt.trim().is_empty() && task_hint.is_some() {
            task_tier
        } else {
            analysis.inferred_tier
        }
    });

    let req = PickRequest {
        task: Some(eff_task.clone()),
        tier: Some(target_tier),
        allow_swap,
        require_downloaded: false,
        min_context: (analysis.input_tokens > 32).then_some(analysis.min_context_tokens),
        urgency,
        optimize,
        facet: (analysis.inferred_facet != "general").then(|| analysis.inferred_facet.clone()),
        required_modalities: analysis
            .required_modalities
            .iter()
            .filter_map(|m| crate::facets::Modality::parse(m))
            .collect(),
        strict_modality_gate: analysis.strict_modality_gate,
        ..PickRequest::default()
    };
    let bctx = BanditContext {
        state_dir: Some(state_dir.to_path_buf()),
        input_tokens: (analysis.input_tokens > 32).then_some(analysis.input_tokens),
        rng_seed: Some(42),
        remote_fingerprints: None,
    };
    let pick_res =
        crate::selector::select_model_with_bandit(cfg, slots, &|_| true, &req, &bctx).ok();

    let node_fps = build_node_fingerprints(cfg, slots, None);
    let needs_media_gate = req
        .required_modalities
        .iter()
        .copied()
        .any(|m| m.is_hard_media_gate() || m == crate::facets::Modality::GuiGrounding);
    let arm_matches_modality = |m_name: &str, spec: &ModelSpec| -> bool {
        if needs_media_gate {
            let model_mods = crate::facets::effective_model_modalities(m_name, spec);
            crate::facets::model_satisfies_modalities(&model_mods, &req.required_modalities)
        } else {
            crate::strategy::critic::is_text_generation_model(m_name, spec)
        }
    };
    let any_meets_tier = cfg
        .models
        .iter()
        .filter(|(n, m)| arm_matches_modality(n, m))
        .any(|(n, m)| infer_tier(n, m) >= target_tier);

    let pick_explain_slot = |m_name: &str, spec: &ModelSpec| -> Option<&SlotSnapshot> {
        slots
            .iter()
            .filter(|s| s.node_healthy && crate::selector::rank::slot_fits_model(cfg, s, spec))
            .min_by(|a, b| {
                let key = |s: &SlotSnapshot| {
                    (
                        s.model.as_deref() != Some(m_name),
                        s.model.is_some(),
                        s.is_busy(),
                    )
                };
                key(a)
                    .cmp(&key(b))
                    .then_with(|| crate::selector::rank::slot_order(a, b, target_tier))
            })
    };

    let mut best_inc_mean = 0.0_f64;
    let mut stored_by_model: std::collections::BTreeMap<(String, String), ModelScorecard> =
        std::collections::BTreeMap::new();
    let sc_snap = snapshot_cached(state_dir).ok().flatten();
    if let Some(ref snap) = sc_snap {
        for (m_name, spec) in &cfg.models {
            let slot_opt = pick_explain_slot(m_name, spec);
            let node = slot_opt
                .map_or("local", SlotSnapshot::norm_node)
                .to_string();
            let base_fp = node_fps
                .get(&node)
                .cloned()
                .unwrap_or_else(|| "fp_default".to_string());
            let slot_dev = slot_opt.map_or("gpu", |s| s.device.as_str());
            let mode = crate::device::resolve_arm_mode(spec, slot_dev);
            let slot_cfg = slot_opt.and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name));
            let (eff_rt, _) =
                crate::runtime::engines::resolve_effective_runtime(cfg, slot_cfg, spec);
            let arm_fp = compute_arm_fingerprint(&base_fp, mode, &eff_rt, &cfg.runtime);
            let key = crate::scorecard::ScorecardKey::new(&node, &arm_fp, m_name, target_tier);
            if let Some(card) = snap.get_model(&key) {
                if infer_tier(m_name, spec) >= target_tier {
                    best_inc_mean = best_inc_mean.max(card.posterior_mean());
                }
                stored_by_model.insert((node, m_name.clone()), card.clone());
            }
        }
    }
    let policy = crate::optimization::resolve_optimization_policy(
        cfg,
        Some(&eff_task),
        optimize,
        crate::energy::ups::latest_ups_snapshot().on_battery_active,
    );
    let mut eff_router = cfg.router.clone();
    eff_router.max_downtier_quality_drop = policy.max_downtier_drop;
    let q_floor = quality_floor_for_incumbent(best_inc_mean, &eff_router);
    let selected_name = pick_res.as_ref().map(|p| p.model.as_str());

    let mut arms: Vec<ArmDecisionRow> = Vec::new();
    for (m_name, spec) in &cfg.models {
        if !arm_matches_modality(m_name, spec) {
            continue;
        }
        let slot_opt = pick_explain_slot(m_name, spec);
        if !slots.is_empty() && slot_opt.is_none() {
            continue;
        }
        let node = slot_opt
            .map_or("local", SlotSnapshot::norm_node)
            .to_string();
        let m_tier = infer_tier(m_name, spec);
        let est_mem = estimate_arm_memory_gib(m_name, spec, m_tier, slot_opt);
        let act_gib = estimate_active_compute_gib(m_name, spec, m_tier, est_mem);
        let card = stored_by_model.get(&(node.clone(), m_name.clone()));
        let (qualifies, qualify_note) = if !any_meets_tier {
            (true, "highest_available_tier".to_string())
        } else {
            match check_tier_qualification(m_tier, target_tier, card, best_inc_mean, &eff_router) {
                Ok(()) if m_tier < target_tier => (true, "verified_downtier".to_string()),
                Ok(()) => (true, "meets_target_tier".to_string()),
                Err(code) => (false, code.to_string()),
            }
        };
        let mean = card.map_or(0.5, ModelScorecard::posterior_mean);
        let lcb = card.map_or(0.25, ModelScorecard::posterior_lcb);
        let tok_s = card
            .map(|c| c.ewma_tok_s)
            .filter(|&v| v > 0.5)
            .unwrap_or(25.0);
        let warm = slot_opt.is_some_and(|s| s.ready && s.model.as_deref() == Some(m_name.as_str()));
        let empty = slot_opt.is_some_and(|s| s.model.is_none());
        let t_swap = if warm || slot_opt.is_none() {
            0.0
        } else if empty {
            est_mem * 0.60
        } else {
            est_mem * 0.85
        };
        let _ = capability_score(spec, &keywords);
        let est_cost = ((1.0 - mean) * 0.045 + 0.0008 * (t_swap + 512.0 / tok_s)).max(0.0);
        arms.push(ArmDecisionRow {
            model: m_name.clone(),
            node,
            slot: slot_opt.map(|s| s.name.clone()),
            model_tier: m_tier.as_str().to_string(),
            active_compute_gib: (act_gib * 100.0).round() / 100.0,
            est_memory_gib: (est_mem * 100.0).round() / 100.0,
            qualifies,
            qualify_note,
            posterior_mean: (mean * 10000.0).round() / 10000.0,
            posterior_lcb: (lcb * 10000.0).round() / 10000.0,
            total_runs: card.map_or(0, |c| c.total_runs),
            is_seeded: card.is_some_and(|c| c.is_seeded),
            est_tok_s: (tok_s * 10.0).round() / 10.0,
            t_swap_s: (t_swap * 100.0).round() / 100.0,
            expected_cost_usd: (est_cost * 1_000_000.0).round() / 1_000_000.0,
            selected: selected_name == Some(m_name.as_str()),
        });
    }
    arms.sort_by(|a, b| {
        b.selected
            .cmp(&a.selected)
            .then_with(|| b.qualifies.cmp(&a.qualifies))
            .then_with(|| a.expected_cost_usd.total_cmp(&b.expected_cost_usd))
            .then_with(|| a.active_compute_gib.total_cmp(&b.active_compute_gib))
    });

    let critic_opt = (!needs_media_gate)
        .then(|| {
            crate::strategy::critic::select_distinct_critic(
                cfg,
                slots,
                &|_| true,
                Some(state_dir),
                selected_name,
                pick_res.as_ref().and_then(|p| p.slot.as_deref()),
                target_tier,
                analysis.min_context_tokens,
                false,
                allow_swap,
                analysis.input_tokens.max(1024),
                &std::collections::BTreeMap::new(),
                optimize,
            )
        })
        .flatten();

    DecisionExplanation {
        effective_profile: policy.profile.as_str().to_string(),
        inferred_task: eff_task,
        inferred_tier: target_tier.as_str().to_string(),
        inferred_facet: analysis.inferred_facet,
        required_modalities: analysis.required_modalities,
        input_tokens: analysis.input_tokens,
        signals: analysis.signals,
        quality_floor: (q_floor * 10000.0).round() / 10000.0,
        selected_model: pick_res.as_ref().map(|p| p.model.clone()),
        selected_node: pick_res.as_ref().and_then(|p| p.node.clone()),
        selected_slot: pick_res.as_ref().and_then(|p| p.slot.clone()),
        routing_source: pick_res
            .as_ref()
            .and_then(|p| p.routing_source)
            .map_or_else(|| "fallback_legacy".to_string(), |s| s.as_str().to_string()),
        expected_cost_usd: pick_res.as_ref().and_then(|p| p.expected_cost_usd),
        direct_cloud_cost_usd: pick_res.as_ref().and_then(|p| p.direct_cloud_cost_usd),
        cloud_bypass: pick_res
            .as_ref()
            .and_then(|p| p.cloud_bypass)
            .unwrap_or(false),
        reason: pick_res.as_ref().map_or_else(
            || "no feasible local candidate".to_string(),
            |p| p.reason.clone(),
        ),
        recommended_critic: critic_opt.as_ref().map(|c| c.model.clone()),
        critic_independence: critic_opt
            .as_ref()
            .map(|c| c.independence.as_str().to_string()),
        arms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scorecard::ScorecardKey;

    #[test]
    fn moe_active_compute_is_smaller_than_dense_midsize() {
        let moe = ModelSpec {
            source: Some("unsloth/Qwen4-35B-A3B-GGUF".into()),
            memory_gib: 19.5,
            ..ModelSpec::default()
        };
        let dense = ModelSpec {
            source: Some("bartowski/Qwen2.5-14B-Instruct-GGUF".into()),
            memory_gib: 9.8,
            ..ModelSpec::default()
        };
        assert_eq!(parse_active_params_b("Qwen4-35B-A3B-GGUF"), Some(3.0));
        let moe_act = estimate_active_compute_gib("qwen4", &moe, Tier::Large, 19.5);
        let dense_act = estimate_active_compute_gib("qwen14b", &dense, Tier::Medium, 9.8);
        assert!(moe_act < dense_act, "moe={moe_act} dense={dense_act}");
    }

    #[test]
    fn unknown_memory_never_returns_sentinel_999_or_256() {
        let spec = ModelSpec::default();
        let mem = estimate_arm_memory_gib("qwen4", &spec, Tier::Large, None);
        assert!((mem - 16.0).abs() < 0.01, "got {mem}");
    }

    #[test]
    fn downtier_rejects_uncalibrated_and_accepts_proven_then_steps_up_on_failures() {
        let cfg = RouterConfig::default();
        let key = ScorecardKey::new("local", "fp_1", "coder-7b", Tier::Large);
        assert_eq!(
            check_tier_qualification(Tier::Small, Tier::Large, None, 0.96, &cfg),
            Err("uncalibrated_for_target_tier")
        );
        // 38 passes, 0.5 beta -> mean ~0.987, std ~0.018, LCB ~0.969 >= 0.94 floor
        let proven = ModelScorecard {
            key: key.clone(),
            alpha: 38.0,
            beta: 0.5,
            ewma_latency_ms: 120.0,
            ewma_tok_s: 95.0,
            ewma_wh: 0.05,
            ewma_cloud_reviews: 0.0,
            total_runs: 15,
            escalations: 0,
            is_seeded: true,
            prior_source: "bench_calibrate".into(),
            last_used_at: None,
            updated_at: "2026-12-30T00:00:00Z".into(),
        };
        assert_eq!(
            check_tier_qualification(Tier::Small, Tier::Large, Some(&proven), 0.96, &cfg),
            Ok(())
        );
        // Online failures add to beta -> LCB drops below 0.94 floor -> auto step-up!
        let mut degraded = proven;
        degraded.beta += 4.0;
        assert_eq!(
            check_tier_qualification(Tier::Small, Tier::Large, Some(&degraded), 0.96, &cfg),
            Err("below_quality_floor")
        );
    }

    #[test]
    fn explain_decision_excludes_dedicated_media_runtimes_on_text_tasks() {
        let dir = crate::kit::test_env::unique_temp_dir("explain-no-media");
        let mut cfg = Config::default();
        cfg.models.insert(
            "piper-lessac".into(),
            ModelSpec {
                runtime: Some("piper".into()),
                tier: Some("small".into()),
                memory_gib: 0.5,
                modalities: vec!["audio_out".into()],
                ..ModelSpec::default()
            },
        );
        cfg.models.insert(
            "qwen4".into(),
            ModelSpec {
                tier: Some("large".into()),
                memory_gib: 18.0,
                roles: vec!["code".into(), "review".into()],
                ..ModelSpec::default()
            },
        );
        let slots = vec![SlotSnapshot {
            name: "gpu0".into(),
            memory_gib: 24.0,
            device: "gpu".into(),
            node: "local".into(),
            node_healthy: true,
            ..SlotSnapshot::default()
        }];
        let exp = explain_decision(
            &cfg,
            &slots,
            &dir,
            "Review this Rust patch",
            Some("review"),
            None,
            None,
            None,
            true,
        );
        assert_eq!(exp.arms.len(), 1);
        assert_eq!(exp.arms[0].model, "qwen4");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
