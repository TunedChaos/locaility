// gateway/src/strategy_critic.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Qualified cross-model critic selection, model-family independence scoring,
//! realistic device load-cost pricing, and adaptive `balanced`-mode audit
//! triggers for `strategy::select_plan` and `cli_review`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::bandit_facets::fuse_hierarchical_facet_posterior;
use crate::bandit_priors::estimate_tier_load_s;
use crate::bandit_rightsize::{
    check_tier_qualification, estimate_arm_memory_gib, quality_floor_for_incumbent,
};
use crate::config::{Config, ExecutionMode, ModelSpec, OptimizationProfile};
use crate::facets::{effective_model_modalities, FacetPath, Modality};
use crate::optimization::{resolve_optimization_policy, EffectiveBanditPolicy};
use crate::scorecard::cache::snapshot_cached;
use crate::scorecard::fingerprint::{build_node_fingerprints, compute_arm_fingerprint};
use crate::scorecard::{ModelScorecard, ScorecardKey};
use crate::selector::rank::slot_fits_model;
use crate::selector::{self, SlotSnapshot, Tier};
use crate::strategy::AuditRiskAssessment;
use crate::strategy_history::ModelPerfStats;
use crate::usage::price_local_savings;

const REVIEW_OUTPUT_TOKENS: i64 = 512;
const MIN_REVIEW_INPUT_TOKENS: usize = 1_024;
const MAX_REVIEW_INPUT_TOKENS: usize = 8_192;
const GPU_EMPTY_LOAD_S_PER_GIB: f64 = 0.60;
const GPU_SWAP_LOAD_S_PER_GIB: f64 = 0.85;
const SAME_ADAPTER_PENALTY: f64 = -0.08;

/// True when `spec` is a text-capable generative LLM rather than a dedicated
/// binary media runtime (`piper`, `whispercpp`, `sdcpp`, etc.).
pub fn is_text_generation_model(name: &str, spec: &ModelSpec) -> bool {
    !crate::runtime::engines::is_dedicated_media_runtime(spec.runtime.as_deref())
        && effective_model_modalities(name, spec).contains(&Modality::Text)
}

/// Architectural independence of a candidate critic relative to the author model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriticIndependence {
    SameAdapterLineage,
    DistinctCheckpointSameFamily,
    DistinctFamily,
}

impl CriticIndependence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SameAdapterLineage => "same_adapter_lineage",
            Self::DistinctCheckpointSameFamily => "distinct_checkpoint",
            Self::DistinctFamily => "distinct_family",
        }
    }

    pub fn quality_delta(self, cfg: &Config) -> f64 {
        let bonus = cfg.router.critic_diversity_bonus.clamp(0.0, 0.25);
        match self {
            Self::SameAdapterLineage => SAME_ADAPTER_PENALTY,
            Self::DistinctCheckpointSameFamily => 0.5 * bonus,
            Self::DistinctFamily => bonus,
        }
    }
}

fn extract_family_root(name: &str, spec: Option<&ModelSpec>) -> Option<&'static str> {
    let mut buf = String::new();
    if let Some(sp) = spec {
        if let Some(ref b) = sp.base_model {
            buf.push_str(b);
            buf.push(' ');
        }
        if let Some(ref s) = sp.source {
            buf.push_str(s);
            buf.push(' ');
        }
        if let Some(ref a) = sp.api_model {
            buf.push_str(a);
            buf.push(' ');
        }
    }
    buf.push_str(name);
    let lower = buf.to_ascii_lowercase();
    for (needles, root) in [
        (&["deepseek"][..], "deepseek"),
        (&["qwen"][..], "qwen"),
        (&["llama"][..], "llama"),
        (&["gemma"][..], "gemma"),
        (
            &["mistral", "mixtral", "codestral", "devstral", "ministral"][..],
            "mistral",
        ),
        (&["phi-"][..], "phi"),
        (&["glm", "chatglm"][..], "glm"),
        (&["nemotron"][..], "nemotron"),
        (&["starcoder"][..], "starcoder"),
        (&["command-r", "cohere"][..], "cohere"),
        (&["granite"][..], "granite"),
        (&["claude"][..], "claude"),
        (&["gpt-", "o1-", "o3-", "o4-"][..], "openai"),
        (&["gemini"][..], "gemini"),
    ] {
        if needles.iter().any(|n| lower.contains(n)) {
            return Some(root);
        }
    }
    None
}

/// Classify independence between `author` and `candidate` from `adapter_of`,
/// `base_model`, and upstream family roots.
pub fn classify_independence(
    cfg: &Config,
    author: &str,
    candidate: &str,
    cand_spec: &ModelSpec,
) -> CriticIndependence {
    let author_spec = cfg.models.get(author);
    let cand_is_adapter_of_author = cand_spec
        .adapter_of
        .as_deref()
        .is_some_and(|a| a.eq_ignore_ascii_case(author));
    let author_is_adapter_of_cand = author_spec
        .and_then(|s| s.adapter_of.as_deref())
        .is_some_and(|a| a.eq_ignore_ascii_case(candidate));
    let shared_adapter_parent = match (
        author_spec.and_then(|s| s.adapter_of.as_deref()),
        cand_spec.adapter_of.as_deref(),
    ) {
        (Some(a), Some(b)) => !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()),
        _ => false,
    };
    let shared_base_model = match (
        author_spec.and_then(|s| s.base_model.as_deref()),
        cand_spec.base_model.as_deref(),
    ) {
        (Some(a), Some(b)) => !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()),
        _ => false,
    };
    if cand_is_adapter_of_author
        || author_is_adapter_of_cand
        || shared_adapter_parent
        || shared_base_model
    {
        return CriticIndependence::SameAdapterLineage;
    }

    match (
        extract_family_root(author, author_spec),
        extract_family_root(candidate, Some(cand_spec)),
    ) {
        (Some(fa), Some(fb)) if fa != fb => CriticIndependence::DistinctFamily,
        _ => CriticIndependence::DistinctCheckpointSameFamily,
    }
}

/// Qualified distinct critic candidate chosen for a cross-model code audit.
#[derive(Debug, Clone)]
pub struct SelectedCritic {
    pub model: String,
    pub tier: Tier,
    pub node: Option<String>,
    pub slot: Option<String>,
    pub device: Option<String>,
    pub would_swap: bool,
    pub evicts_primary: bool,
    pub est_load_s: f64,
    pub est_gen_s: f64,
    pub effective_review_quality: f64,
    pub expected_audit_cost_usd: f64,
    pub direct_cloud_review_cost_usd: f64,
    pub beats_cloud_roi: bool,
    pub independence: CriticIndependence,
    pub rationale: String,
}

/// Adaptive cross-model audit trigger evaluation result.
#[derive(Debug, Clone)]
pub struct AuditTriggerDecision {
    pub should_chain: bool,
    pub trigger_code: Option<String>,
}

fn device_speed_rank(device: &str) -> u8 {
    match ExecutionMode::parse(device).unwrap_or(ExecutionMode::Gpu) {
        ExecutionMode::Gpu | ExecutionMode::Auto => 0,
        ExecutionMode::Hybrid => 1,
        ExecutionMode::Cpu => 2,
        ExecutionMode::Nvme => 3,
    }
}

fn default_device_tok_s(device: &str) -> f64 {
    match ExecutionMode::parse(device).unwrap_or(ExecutionMode::Gpu) {
        ExecutionMode::Gpu | ExecutionMode::Auto => 45.0,
        ExecutionMode::Hybrid => 22.0,
        ExecutionMode::Cpu => 14.0,
        ExecutionMode::Nvme => 6.0,
    }
}

fn effective_critic_memory_gib(
    cfg: &Config,
    name: &str,
    spec: &ModelSpec,
    cand_tier: Tier,
    slot: Option<&SlotSnapshot>,
) -> f64 {
    let own = estimate_arm_memory_gib(name, spec, cand_tier, slot);
    let Some(base_name) = spec
        .adapter_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return own;
    };
    let Some(base_spec) = cfg.models.get(base_name) else {
        return own;
    };
    let base_tier = selector::infer_tier(base_name, base_spec);
    let base_mem = estimate_arm_memory_gib(base_name, base_spec, base_tier, slot);
    let adapter_mem = spec
        .size_gib
        .filter(|&v| v > 0.0)
        .unwrap_or_else(|| spec.memory_gib.clamp(0.2, 4.0));
    (base_mem + adapter_mem).max(own)
}

fn critic_slot_fits(
    cfg: &Config,
    slot: &SlotSnapshot,
    name: &str,
    spec: &ModelSpec,
    cand_tier: Tier,
) -> bool {
    slot_fits_model(cfg, slot, spec)
        && (spec.bypasses_mem_cap(&cfg.runtime)
            || slot.memory_gib <= 0.0
            || slot.memory_gib
                >= effective_critic_memory_gib(cfg, name, spec, cand_tier, Some(slot)))
}

fn slot_load_seconds(
    cfg: &Config,
    spec: &ModelSpec,
    mem_gib: f64,
    slot: Option<&SlotSnapshot>,
    is_warm: bool,
    evicts_occupied: bool,
) -> f64 {
    if is_warm || slot.is_none() {
        return 0.0;
    }
    if crate::runtime::lora_media::is_hot_lora_sibling_on_slot(
        cfg,
        spec,
        slot.and_then(|s| s.model.as_deref()),
    ) {
        return crate::runtime::lora_media::hot_lora_swap_s(spec);
    }
    let slot_dev = slot.map_or("gpu", |s| s.device.as_str());
    let mode = crate::device::resolve_arm_mode(spec, slot_dev);
    let gib = mem_gib.clamp(0.5, 256.0);
    if matches!(mode, ExecutionMode::Auto | ExecutionMode::Gpu) {
        let rate = if evicts_occupied {
            GPU_SWAP_LOAD_S_PER_GIB
        } else {
            GPU_EMPTY_LOAD_S_PER_GIB
        };
        (gib * rate).max(0.6)
    } else {
        estimate_tier_load_s(
            mode,
            evicts_occupied,
            gib,
            spec.vram_need_gib,
            spec.ram_need_gib,
            3_000.0,
        )
    }
}

/// Look up an empirical or seeded posterior pass-rate confidence for `model_name` on `tier`.
pub fn lookup_author_posterior_confidence(
    cfg: &Config,
    slots: &[SlotSnapshot],
    state_dir: Option<&Path>,
    model_name: &str,
    slot_name: Option<&str>,
    tier: Tier,
) -> Option<f64> {
    let dir = state_dir?;
    let snap = snapshot_cached(dir).ok().flatten()?;
    let spec = cfg.models.get(model_name)?;
    let slot_opt = slot_name
        .and_then(|sn| slots.iter().find(|s| s.name == sn))
        .or_else(|| {
            slots
                .iter()
                .find(|s| s.node_healthy && slot_fits_model(cfg, s, spec))
        });
    let node = slot_opt.map_or("local", SlotSnapshot::norm_node);
    let node_fps = build_node_fingerprints(cfg, slots, None);
    let base_fp = node_fps
        .get(node)
        .cloned()
        .unwrap_or_else(|| "fp_default".to_string());
    let slot_dev = slot_opt.map_or("gpu", |s| s.device.as_str());
    let mode = crate::device::resolve_arm_mode(spec, slot_dev);
    let slot_cfg = slot_opt.and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name));
    let (eff_rt, _) = crate::runtime::engines::resolve_effective_runtime(cfg, slot_cfg, spec);
    let arm_fp = compute_arm_fingerprint(&base_fp, mode, &eff_rt, &cfg.runtime);
    let card = snap.get_model(&ScorecardKey::new(node, &arm_fp, model_name, tier))?;
    (card.total_runs > 0 || card.is_seeded).then(|| card.posterior_mean())
}

fn min_review_tokens_for_tier(tier: Tier) -> usize {
    match tier {
        Tier::Small => MIN_REVIEW_INPUT_TOKENS,
        Tier::Medium => 2_048,
        Tier::Large => 3_072,
    }
}

/// Select the best author-distinct, text-capable, tier-qualified critic model.
#[allow(clippy::too_many_arguments)]
pub fn select_distinct_critic(
    cfg: &Config,
    slots: &[SlotSnapshot],
    is_downloaded: &dyn Fn(&ModelSpec) -> bool,
    state_dir: Option<&Path>,
    author_model: Option<&str>,
    primary_slot: Option<&str>,
    target_tier: Tier,
    min_context: usize,
    require_downloaded: bool,
    allow_swap: bool,
    review_input_tokens: usize,
    history: &BTreeMap<String, ModelPerfStats>,
    optimize: Option<OptimizationProfile>,
) -> Option<SelectedCritic> {
    let eligible: Vec<(&String, &ModelSpec)> = cfg
        .models
        .iter()
        .filter(|(name, spec)| {
            let cand_tier = selector::infer_tier(name, spec);
            author_model.is_none_or(|a| !name.eq_ignore_ascii_case(a))
                && is_text_generation_model(name, spec)
                && (!require_downloaded || is_downloaded(spec))
                && (min_context == 0 || spec.context.is_none_or(|c| c >= min_context))
                && (slots.is_empty()
                    || slots
                        .iter()
                        .any(|s| s.node_healthy && critic_slot_fits(cfg, s, name, spec, cand_tier)))
        })
        .collect();
    if eligible.is_empty() {
        return None;
    }

    let sc_snap = state_dir.and_then(|d| snapshot_cached(d).ok().flatten());
    let node_fps = build_node_fingerprints(cfg, slots, None);
    let review_facet = FacetPath::parse("code/security/audit");
    let review_kws = vec![
        "critique".to_string(),
        "review".to_string(),
        "reasoning".to_string(),
    ];

    let lookup_fused_review_card = |m_name: &str,
                                    spec: &ModelSpec,
                                    slot_opt: Option<&SlotSnapshot>|
     -> Option<ModelScorecard> {
        let snap = sc_snap.as_ref()?;
        let node = slot_opt.map_or("local", SlotSnapshot::norm_node);
        let base_fp = node_fps
            .get(node)
            .cloned()
            .unwrap_or_else(|| "fp_default".to_string());
        let slot_dev = slot_opt.map_or("gpu", |s| s.device.as_str());
        let mode = crate::device::resolve_arm_mode(spec, slot_dev);
        let slot_cfg = slot_opt.and_then(|sn| cfg.slots.iter().find(|s| s.name == sn.name));
        let (eff_rt, _) = crate::runtime::engines::resolve_effective_runtime(cfg, slot_cfg, spec);
        let arm_fp = compute_arm_fingerprint(&base_fp, mode, &eff_rt, &cfg.runtime);
        let base_key = ScorecardKey::new(node, &arm_fp, m_name, target_tier);
        let base = snap.get_model(&base_key).cloned().unwrap_or_else(|| {
            ModelScorecard::ephemeral_neutral_prior(
                base_key,
                cfg.router.prior_strength,
                "2026-01-01T00:00:00Z",
            )
        });
        let fused = fuse_hierarchical_facet_posterior(
            &base,
            snap,
            m_name,
            Some(spec),
            review_facet.as_ref(),
            &[Modality::Text],
            target_tier,
        );
        (fused.total_runs > 0 || fused.is_seeded).then_some(fused)
    };

    let any_meets_tier = eligible
        .iter()
        .any(|(n, sp)| selector::infer_tier(n, sp) >= target_tier);
    let mut best_inc_mean = 0.0_f64;
    for (name, spec) in &eligible {
        if selector::infer_tier(name, spec) >= target_tier {
            let s_opt = slots
                .iter()
                .find(|s| s.node_healthy && slot_fits_model(cfg, s, spec));
            if let Some(card) = lookup_fused_review_card(name, spec, s_opt) {
                best_inc_mean = best_inc_mean.max(card.posterior_mean());
            }
        }
    }
    let _ = quality_floor_for_incumbent(best_inc_mean, &cfg.router);

    let policy: EffectiveBanditPolicy = resolve_optimization_policy(
        cfg,
        Some("review"),
        optimize,
        crate::energy::ups::latest_ups_snapshot().on_battery_active,
    );
    let mut eff_router = cfg.router.clone();
    eff_router.max_downtier_quality_drop = policy.max_downtier_drop;

    let rev_in_tok = review_input_tokens
        .max(min_review_tokens_for_tier(target_tier))
        .clamp(MIN_REVIEW_INPUT_TOKENS, MAX_REVIEW_INPUT_TOKENS);
    let (in_rate, out_rate, _) = crate::profiles::resolve_pricing(
        cfg,
        state_dir,
        None,
        cfg.gateway.cloud_input_usd_per_1m,
        cfg.gateway.cloud_output_usd_per_1m,
    );
    let c_cloud_review = price_local_savings(
        rev_in_tok as i64,
        0,
        REVIEW_OUTPUT_TOKENS,
        in_rate,
        out_rate,
    )
    .max(0.008);

    let mut best: Option<SelectedCritic> = None;
    for (name, spec) in eligible {
        let cand_tier = selector::infer_tier(name, spec);
        let probe_slot = slots
            .iter()
            .find(|s| s.node_healthy && critic_slot_fits(cfg, s, name, spec, cand_tier));
        let fused_card = lookup_fused_review_card(name, spec, probe_slot);
        if any_meets_tier
            && check_tier_qualification(
                cand_tier,
                target_tier,
                fused_card.as_ref(),
                best_inc_mean,
                &eff_router,
            )
            .is_err()
        {
            continue;
        }

        // Choose optimal placement: WarmIdle secondary > Hot-LoRA sibling secondary >
        // EmptyIdle secondary (fastest device) > Swap idle secondary > Swap primary (when allow_swap).
        let (chosen_slot, is_warm, evicts_occupied, evicts_primary) = if slots.is_empty() {
            (None, false, false, false)
        } else {
            let warm_sec = slots
                .iter()
                .filter(|s| {
                    s.node_healthy
                        && s.ready
                        && !s.is_busy()
                        && s.model.as_deref() == Some(name.as_str())
                        && Some(s.name.as_str()) != primary_slot
                        && critic_slot_fits(cfg, s, name, spec, cand_tier)
                })
                .min_by_key(|s| device_speed_rank(&s.device));
            let hot_lora_sec = warm_sec
                .is_none()
                .then(|| {
                    slots
                        .iter()
                        .filter(|s| {
                            s.node_healthy
                                && s.ready
                                && !s.is_busy()
                                && Some(s.name.as_str()) != primary_slot
                                && critic_slot_fits(cfg, s, name, spec, cand_tier)
                                && crate::runtime::lora_media::is_hot_lora_sibling_on_slot(
                                    cfg,
                                    spec,
                                    s.model.as_deref(),
                                )
                        })
                        .min_by_key(|s| device_speed_rank(&s.device))
                })
                .flatten();
            if let Some(ws) = warm_sec {
                (Some(ws), true, false, false)
            } else if let Some(hs) = hot_lora_sec {
                (Some(hs), false, true, false)
            } else {
                let empty_sec = slots
                    .iter()
                    .filter(|s| {
                        s.node_healthy
                            && !s.is_busy()
                            && s.model.is_none()
                            && Some(s.name.as_str()) != primary_slot
                            && critic_slot_fits(cfg, s, name, spec, cand_tier)
                    })
                    .min_by(|a, b| {
                        device_speed_rank(&a.device)
                            .cmp(&device_speed_rank(&b.device))
                            .then_with(|| b.memory_gib.total_cmp(&a.memory_gib))
                    });
                if let Some(es) = empty_sec {
                    (Some(es), false, false, false)
                } else if allow_swap {
                    let swap_sec = slots
                        .iter()
                        .filter(|s| {
                            s.node_healthy
                                && !s.is_busy()
                                && Some(s.name.as_str()) != primary_slot
                                && critic_slot_fits(cfg, s, name, spec, cand_tier)
                        })
                        .min_by_key(|s| device_speed_rank(&s.device));
                    if let Some(ss) = swap_sec {
                        (Some(ss), false, true, false)
                    } else {
                        let swap_pri = slots.iter().find(|s| {
                            s.node_healthy && critic_slot_fits(cfg, s, name, spec, cand_tier)
                        });
                        match swap_pri {
                            Some(sp) => (Some(sp), false, true, true),
                            None => continue,
                        }
                    }
                } else {
                    continue;
                }
            }
        };

        let card = lookup_fused_review_card(name, spec, chosen_slot).or(fused_card);
        let mem_gib = effective_critic_memory_gib(cfg, name, spec, cand_tier, chosen_slot);
        let would_swap = !slots.is_empty() && !is_warm;
        let est_load_s =
            slot_load_seconds(cfg, spec, mem_gib, chosen_slot, is_warm, evicts_occupied);
        let slot_dev = chosen_slot.map_or("gpu", |s| s.device.as_str());
        let tok_s = card
            .as_ref()
            .map(|c| c.ewma_tok_s)
            .filter(|&v| v > 0.5)
            .or_else(|| {
                history
                    .get(name.as_str())
                    .map(|h| h.avg_tok_s)
                    .filter(|&v| v > 1.0)
            })
            .unwrap_or_else(|| default_device_tok_s(slot_dev));
        let est_gen_s = (REVIEW_OUTPUT_TOKENS as f64) / tok_s + 0.5;

        let base_q = if let Some(ref c) = card {
            c.posterior_mean()
        } else if let Some(st) = history
            .get(name.as_str())
            .filter(|h| h.samples > 0 || h.bench_pass_rate.is_some())
        {
            (0.65 + 0.25 * st.composite_score()).clamp(0.55, 0.90)
        } else {
            match cand_tier {
                Tier::Large => 0.80,
                Tier::Medium => 0.72,
                Tier::Small => 0.60,
            }
        };
        let cap_score =
            selector::capability_score_for_model(name, spec, &review_kws, review_facet.as_ref());
        let indep = author_model.map_or(CriticIndependence::DistinctCheckpointSameFamily, |a| {
            classify_independence(cfg, a, name, spec)
        });
        let eff_q = (base_q + 0.02 * f64::from(cap_score.min(3)) + indep.quality_delta(cfg))
            .clamp(0.10, 0.98);

        let expected_cost = ((1.0 - eff_q) * c_cloud_review
            + policy.lambda_usd_per_s * (est_load_s + 0.25 * est_gen_s))
            .max(0.0);
        let beats_roi = !would_swap || expected_cost <= c_cloud_review;
        let rationale = if is_warm {
            format!(
                "distinct {} critic runs warm on idle slot without eviction",
                indep.as_str()
            )
        } else if !evicts_primary {
            format!(
                "distinct {} critic loads on idle secondary {} slot (load {:.1}s)",
                indep.as_str(),
                slot_dev,
                est_load_s
            )
        } else {
            format!(
                "distinct {} critic swaps in (load {:.1}s)",
                indep.as_str(),
                est_load_s
            )
        };

        let cand = SelectedCritic {
            model: name.clone(),
            tier: cand_tier,
            node: chosen_slot.map(|s| s.norm_node().to_string()),
            slot: chosen_slot.map(|s| s.name.clone()),
            device: chosen_slot.map(|s| s.device.clone()),
            would_swap,
            evicts_primary,
            est_load_s,
            est_gen_s,
            effective_review_quality: eff_q,
            expected_audit_cost_usd: expected_cost,
            direct_cloud_review_cost_usd: c_cloud_review,
            beats_cloud_roi: beats_roi,
            independence: indep,
            rationale,
        };

        let replace = match best.as_ref() {
            None => true,
            Some(cur) => (cand.evicts_primary as u8)
                .cmp(&(cur.evicts_primary as u8))
                .then_with(|| {
                    cand.expected_audit_cost_usd
                        .total_cmp(&cur.expected_audit_cost_usd)
                })
                .then_with(|| {
                    cur.effective_review_quality
                        .total_cmp(&cand.effective_review_quality)
                })
                .then_with(|| cand.model.cmp(&cur.model))
                .is_lt(),
        };
        if replace {
            best = Some(cand);
        }
    }
    best
}

/// Decide whether `select_plan` should upgrade a single-model pass to a
/// cross-model `draft -> critique -> revise` chain.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_plan_audit_trigger(
    cfg: &Config,
    policy: &EffectiveBanditPolicy,
    explicit_allow_chain: bool,
    allow_swap: bool,
    is_complex_or_large: bool,
    primary_would_swap: bool,
    prompt_risk: &AuditRiskAssessment,
    author_confidence: Option<f64>,
    primary_cloud_bypass: Option<bool>,
    critic: &SelectedCritic,
) -> AuditTriggerDecision {
    if !is_complex_or_large {
        return AuditTriggerDecision {
            should_chain: false,
            trigger_code: None,
        };
    }

    if explicit_allow_chain {
        let ok = !critic.evicts_primary
            || (allow_swap && critic.effective_review_quality * 40.0 >= critic.est_load_s);
        return AuditTriggerDecision {
            should_chain: ok,
            trigger_code: ok.then(|| "explicit_allow_chain".to_string()),
        };
    }

    if policy.allow_auto_chain {
        let ok = !critic.evicts_primary || allow_swap;
        return AuditTriggerDecision {
            should_chain: ok,
            trigger_code: ok.then(|| "accuracy_profile".to_string()),
        };
    }

    if policy.profile != OptimizationProfile::Balanced || !cfg.router.auto_audit_enabled {
        return AuditTriggerDecision {
            should_chain: false,
            trigger_code: None,
        };
    }

    if !primary_would_swap && !critic.would_swap && !critic.evicts_primary {
        return AuditTriggerDecision {
            should_chain: true,
            trigger_code: Some("warm_zero_eviction_critic".to_string()),
        };
    }

    if !critic.evicts_primary && critic.beats_cloud_roi {
        if prompt_risk.high_risk {
            return AuditTriggerDecision {
                should_chain: true,
                trigger_code: Some("high_risk_signals".to_string()),
            };
        }
        if primary_cloud_bypass != Some(true)
            && author_confidence.is_some_and(|c| c < cfg.router.audit_confidence_threshold)
        {
            return AuditTriggerDecision {
                should_chain: true,
                trigger_code: Some("borderline_author_confidence".to_string()),
            };
        }
    }

    AuditTriggerDecision {
        should_chain: false,
        trigger_code: None,
    }
}
