// gateway/src/bandit_joint.rs
//! Hierarchical 3-layer joint `(model, harness, task_tier)` Thompson Sampling
//! router combining decayed external intelligence priors (`4.0 * exp(-runs / 5.0)`),
//! `model_scorecards` shrinkage, and `harness_scorecards` empirical outcomes.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::bandit_priors::{sample_beta, SeededRng};
use crate::config::{Config, ModelSpec};
use crate::harness::auto_select::{format_harness_cmd_hint, AutoHarnessIntent};
use crate::harness::intel_sync::load_verified_harness_intel;
use crate::harness::{AutonomyTier, HarnessEntry, HookRating, RecoveryTier};
use crate::profiles::model_intel::{
    load_verified_model_intel, lookup_model_intel, ModelIntelBundle, ModelIntelEntry,
};
use crate::scorecard::cache::snapshot_cached;
use crate::scorecard::fingerprint::build_node_fingerprints;
use crate::scorecard::harness_store::HarnessScorecardKey;
use crate::scorecard::{ModelScorecard, ScorecardKey, MIN_POSTERIOR_PARAM};
use crate::selector::rank::slot_fits_model;
use crate::selector::{infer_tier, parse_params_b_from_text, SlotSnapshot, Tier};
use crate::usage::price_local_savings;

#[cfg(test)]
#[path = "bandit_joint_tests.rs"]
mod tests;

pub const MAX_EXTERNAL_PRIOR_WEIGHT: f64 = 4.0;
pub const EXTERNAL_DECAY_TAU: f64 = 5.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JointArmChoice {
    pub model: String,
    pub harness: String,
    pub node: String,
    pub slot: Option<String>,
    pub device: String,
    pub sampled_p_success: f64,
    pub mean_p_success: f64,
    pub expected_cost_usd: f64,
    pub direct_cloud_cost_usd: f64,
    pub cloud_bypass: bool,
    pub recommended_cloud_model: Option<String>,
    pub fallback_reason: Option<String>,
    pub cmd_hint: String,
}

pub fn decayed_external_weight(empirical_runs: u64) -> f64 {
    MAX_EXTERNAL_PRIOR_WEIGHT * (-(empirical_runs as f64) / EXTERNAL_DECAY_TAU).exp()
}

fn project_model_quality_01(entry: &ModelIntelEntry, role_hint: Option<&str>) -> Option<f64> {
    let role = role_hint.unwrap_or("code").trim().to_ascii_lowercase();
    let raw = if role.contains("code") || role.contains("build") || role.contains("edit") {
        entry.quality_coding.or(entry.quality_intelligence)
    } else if role.contains("reason")
        || role.contains("review")
        || role.contains("critique")
        || role.contains("hard")
    {
        entry.quality_reasoning.or(entry.quality_intelligence)
    } else {
        entry.quality_intelligence.or(entry.quality_coding)
    }?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    Some((raw / 100.0).clamp(0.15, 0.92))
}

pub fn fuse_model_external_prior(
    card: &ModelScorecard,
    model_name: &str,
    spec: Option<&ModelSpec>,
    role_hint: Option<&str>,
    intel: Option<&ModelIntelBundle>,
) -> ModelScorecard {
    let Some(bundle) = intel else {
        return card.clone();
    };
    if bundle.models.is_empty() {
        return card.clone();
    }
    let Some(entry) = lookup_model_intel(
        bundle,
        model_name,
        spec.and_then(|s| s.api_model.as_deref()),
        spec.and_then(|s| s.source.as_deref()),
    ) else {
        return card.clone();
    };
    if entry.retracted {
        return card.clone();
    }
    let Some(p_ext) = project_model_quality_01(entry, role_hint) else {
        return card.clone();
    };
    let w = decayed_external_weight(card.total_runs);
    if w <= 1e-3 {
        return card.clone();
    }
    let mut out = card.clone();
    if card.total_runs == 0 && !card.is_seeded {
        // Replace generic 50/50 cold-start symmetry with bounded remote prior + base regularizer.
        let base_reg = 2.0;
        out.alpha = (0.5 * base_reg + w * p_ext).max(MIN_POSTERIOR_PARAM);
        out.beta = (0.5 * base_reg + w * (1.0 - p_ext)).max(MIN_POSTERIOR_PARAM);
    } else {
        out.alpha = (card.alpha + w * p_ext).max(MIN_POSTERIOR_PARAM);
        out.beta = (card.beta + w * (1.0 - p_ext)).max(MIN_POSTERIOR_PARAM);
    }
    out
}

fn estimate_model_params_b(
    name: &str,
    spec: &ModelSpec,
    intel_entry: Option<&ModelIntelEntry>,
) -> f64 {
    spec.params_b
        .filter(|&v| v > 0.0)
        .or_else(|| {
            intel_entry
                .and_then(|e| e.param_count_b)
                .filter(|&v| v > 0.0)
        })
        .or_else(|| spec.source.as_deref().and_then(parse_params_b_from_text))
        .or_else(|| parse_params_b_from_text(name))
        .unwrap_or_else(|| match infer_tier(name, spec) {
            Tier::Small => 7.0,
            Tier::Medium => 14.0,
            Tier::Large => 30.0,
        })
}

fn model_supports_strong_tools(
    name: &str,
    spec: &ModelSpec,
    params_b: f64,
    intel_entry: Option<&ModelIntelEntry>,
) -> bool {
    if let Some(entry) = intel_entry {
        if !entry.supported_parameters.is_empty() {
            return entry.supports_tools() && params_b >= 12.0;
        }
    }
    let lower = format!("{} {}", name, spec.source.as_deref().unwrap_or("")).to_ascii_lowercase();
    params_b >= 14.0 || (params_b >= 7.0 && lower.contains("coder"))
}

fn harness_pairing_prior_01(
    harness: &HarnessEntry,
    intent: AutoHarnessIntent,
    params_b: f64,
    device: &str,
    strong_tools: bool,
    remote_harness_score: Option<f64>,
) -> f64 {
    let mut score = remote_harness_score
        .map(|s| (s / 100.0).clamp(0.35, 0.90))
        .unwrap_or(0.68);
    let edit_fmt = harness.pairing_hints.edit_format.as_str();
    let is_diff = matches!(edit_fmt, "edit_diff" | "hash_anchored");
    let is_pipe = edit_fmt == "chat_pipe";
    let is_cpu_or_small = device.eq_ignore_ascii_case("cpu") || params_b <= 12.0 || !strong_tools;

    if is_cpu_or_small {
        if is_diff || harness.capabilities.weak_tool_call_fallback {
            score += 0.16;
        } else if !is_pipe {
            score -= 0.18;
        }
    } else if matches!(
        intent,
        AutoHarnessIntent::Build | AutoHarnessIntent::Unattended
    ) {
        if edit_fmt == "tool_call" && harness.capabilities.mcp {
            score += 0.12;
        }
        if harness.rubric.lifecycle_hooks == HookRating::Full {
            score += 0.05;
        }
    }

    match intent {
        AutoHarnessIntent::Edit => {
            if is_diff {
                score += 0.12;
            }
        }
        AutoHarnessIntent::Review => {
            if harness.read_only_template.is_some() || harness.capabilities.read_only_agent {
                score += 0.12;
            }
        }
        AutoHarnessIntent::Unattended => {
            if harness.rubric.autonomy >= AutonomyTier::Bounded
                && harness.rubric.recovery >= RecoveryTier::Resumable
            {
                score += 0.10;
            } else {
                score -= 0.15;
            }
        }
        AutoHarnessIntent::Triage => {
            if is_pipe || harness.pairing_hints.low_ram_friendly {
                score += 0.10;
            }
        }
        AutoHarnessIntent::Build | AutoHarnessIntent::General => {}
    }

    score.clamp(0.15, 0.93)
}

fn best_cloud_recommendation(
    intel: Option<&ModelIntelBundle>,
    role_hint: Option<&str>,
) -> Option<String> {
    let bundle = intel?;
    bundle
        .models
        .values()
        .filter(|m| !m.retracted && m.openrouter_id.is_some() && m.prompt_price_per_mtok.is_some())
        .filter_map(|m| {
            let q = project_model_quality_01(m, role_hint)?;
            Some((q, m.openrouter_id.clone()?))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id)
}

fn hash_arm_seed(base_seed: u64, model_name: &str, harness_id: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ base_seed;
    for b in model_name
        .as_bytes()
        .iter()
        .chain(b":")
        .chain(harness_id.as_bytes())
    {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[allow(clippy::too_many_arguments)]
pub fn rank_joint_arms(
    cfg: &Config,
    slots: &[SlotSnapshot],
    pool_harnesses: &[HarnessEntry],
    state_dir: &Path,
    intent: AutoHarnessIntent,
    target_tier: Tier,
    role_hint: Option<&str>,
    read_only: bool,
    rng_seed: Option<u64>,
) -> Vec<JointArmChoice> {
    if cfg.models.is_empty() || pool_harnesses.is_empty() {
        return Vec::new();
    }

    let model_intel = load_verified_model_intel(state_dir);
    let harness_intel = load_verified_harness_intel(state_dir);
    let sc_snap = snapshot_cached(state_dir).ok().flatten();
    let node_fps = build_node_fingerprints(cfg, slots, None);

    let eff_ro = read_only || intent == AutoHarnessIntent::Review;
    let any_ro_harness = pool_harnesses
        .iter()
        .any(|h| h.read_only_template.is_some() || h.capabilities.read_only_agent);
    let any_unattended_harness = pool_harnesses.iter().any(|h| {
        h.capabilities.non_interactive
            && h.rubric.autonomy >= AutonomyTier::Bounded
            && h.rubric.recovery >= RecoveryTier::Resumable
    });

    let candidate_harnesses: Vec<&HarnessEntry> = pool_harnesses
        .iter()
        .filter(|h| h.capabilities.non_interactive)
        .filter(|h| {
            !eff_ro
                || !any_ro_harness
                || h.read_only_template.is_some()
                || h.capabilities.read_only_agent
        })
        .filter(|h| {
            intent != AutoHarnessIntent::Unattended
                || !any_unattended_harness
                || (h.rubric.autonomy >= AutonomyTier::Bounded
                    && h.rubric.recovery >= RecoveryTier::Resumable)
        })
        .collect();
    if candidate_harnesses.is_empty() {
        return Vec::new();
    }

    // Collect feasible `(model_name, spec, Option<&SlotSnapshot>, is_warm)` model placements
    // across BOTH local slots and remote LAN worker slots.
    let healthy_slots: Vec<&SlotSnapshot> = slots.iter().filter(|s| s.node_healthy).collect();
    let mut model_placements: Vec<(&str, &ModelSpec, Option<&SlotSnapshot>, bool)> = Vec::new();
    for (name, spec) in &cfg.models {
        if healthy_slots.is_empty() {
            model_placements.push((name.as_str(), spec, None, false));
            continue;
        }
        let compat: Vec<&SlotSnapshot> = healthy_slots
            .iter()
            .copied()
            .filter(|s| slot_fits_model(cfg, s, spec))
            .collect();
        if compat.is_empty() {
            continue;
        }
        if let Some(warm) = compat
            .iter()
            .copied()
            .find(|s| s.ready && s.model.as_deref() == Some(name.as_str()) && !s.is_busy())
        {
            model_placements.push((name.as_str(), spec, Some(warm), true));
        } else if let Some(best_slot) = compat
            .into_iter()
            .min_by(|a, b| crate::selector::rank::slot_order(a, b, target_tier))
        {
            let is_warm = best_slot.ready && best_slot.model.as_deref() == Some(name.as_str());
            model_placements.push((name.as_str(), spec, Some(best_slot), is_warm));
        }
    }
    if model_placements.is_empty() {
        return Vec::new();
    }

    let any_strong_tool_model = model_placements.iter().any(|(name, spec, _, _)| {
        let m_entry = model_intel.as_ref().and_then(|b| {
            lookup_model_intel(b, name, spec.api_model.as_deref(), spec.source.as_deref())
        });
        let pb = estimate_model_params_b(name, spec, m_entry);
        model_supports_strong_tools(name, spec, pb, m_entry)
    });

    let mut live_rng = rng_seed.is_none().then(SeededRng::from_system_entropy);
    let energy_cfg = crate::energy::load_config(Some(&state_dir.join("config.json")));
    let configured_kwh_rate = energy_cfg
        .cost_per_kwh
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(cfg.router.default_kwh_usd);

    let (prompt_tok, out_tok) = match target_tier {
        Tier::Small => (1024_i64, 256_i64),
        Tier::Medium => (4096_i64, 768_i64),
        Tier::Large => (12288_i64, 1536_i64),
    };
    let (in_rate, out_rate, _) = crate::profiles::resolve_pricing(
        cfg,
        Some(state_dir),
        None,
        cfg.gateway.cloud_input_usd_per_1m,
        cfg.gateway.cloud_output_usd_per_1m,
    );
    let c_cloud_direct = price_local_savings(prompt_tok, 0, out_tok, in_rate, out_rate).max(0.0);
    let rec_cloud = best_cloud_recommendation(model_intel.as_ref(), role_hint);

    let mut out = Vec::new();
    for (m_name, spec, slot_opt, is_warm) in &model_placements {
        let node = slot_opt
            .map(|s| s.norm_node().to_string())
            .unwrap_or_else(|| "local".to_string());
        let device = slot_opt
            .map(|s| s.device.clone())
            .unwrap_or_else(|| "gpu".to_string());
        let hw_fp = node_fps
            .get(&node)
            .cloned()
            .unwrap_or_else(|| "fp_default".to_string());

        let m_entry = model_intel.as_ref().and_then(|b| {
            lookup_model_intel(b, m_name, spec.api_model.as_deref(), spec.source.as_deref())
        });
        let params_b = estimate_model_params_b(m_name, spec, m_entry);
        let strong_tools = model_supports_strong_tools(m_name, spec, params_b, m_entry);
        let resolved_prof =
            crate::profiles::resolve_for_config(cfg, Some(state_dir), m_name, None, None, None);
        let m_hints = resolved_prof.harness_hints.as_ref();

        // Layer 2: model_scorecards posterior (or neutral prior).
        let base_mcard = sc_snap
            .as_ref()
            .and_then(|s| {
                s.get_model(&ScorecardKey::new(&node, &hw_fp, *m_name, target_tier))
                    .cloned()
            })
            .unwrap_or_else(|| {
                ModelScorecard::ephemeral_neutral_prior(
                    ScorecardKey::new(&node, &hw_fp, *m_name, target_tier),
                    cfg.router.prior_strength,
                    "2026-01-01T00:00:00Z",
                )
            });

        for harness in &candidate_harnesses {
            if !matches!(
                harness.protocol.as_str(),
                "openai" | "responses" | "anthropic"
            ) {
                continue;
            }
            if let Some(hints) = m_hints {
                if hints
                    .avoid_harnesses
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&harness.id))
                {
                    continue;
                }
                if hints.open_source_harnesses_only == Some(true)
                    && harness.rubric.license_class != crate::harness::LicenseClass::OpenSource
                {
                    continue;
                }
            }
            let mut fallback_reason: Option<String> = None;
            if !strong_tools && !harness.capabilities.weak_tool_call_fallback {
                if any_strong_tool_model
                    && candidate_harnesses
                        .iter()
                        .any(|h| h.capabilities.weak_tool_call_fallback || strong_tools)
                {
                    // Skip pairing a weak/non-tool model with a strict multi-tool harness
                    // when a tool-capable model exists on the fleet.
                    continue;
                }
                fallback_reason = Some("weak_tool_call_fallback".to_string());
            }

            // Layer 3: empirical harness_scorecards observations.
            let hcard_opt = sc_snap.as_ref().and_then(|s| {
                s.get_harness(&HarnessScorecardKey::new(
                    &node,
                    &hw_fp,
                    *m_name,
                    &harness.id,
                    target_tier,
                ))
            });
            let h_runs = hcard_opt.as_ref().map_or(0, |h| h.total_runs);
            let total_runs = base_mcard.total_runs.saturating_add(h_runs);

            // Layer 1: decayed external prior combining model quality + harness pairing affinity.
            let p_model_ext = m_entry
                .and_then(|e| project_model_quality_01(e, role_hint))
                .unwrap_or_else(|| match infer_tier(m_name, spec) {
                    Tier::Small => 0.58,
                    Tier::Medium => 0.72,
                    Tier::Large => 0.84,
                });
            let remote_h_score = harness_intel
                .as_ref()
                .and_then(|hi| hi.remote_scores.get(&harness.id).copied());
            let mut p_harness_ext = harness_pairing_prior_01(
                harness,
                intent,
                params_b,
                &device,
                strong_tools,
                remote_h_score,
            );
            if let Some(hints) = m_hints {
                if hints
                    .recommended_harnesses
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(&harness.id))
                {
                    p_harness_ext = (p_harness_ext + 0.06).clamp(0.15, 0.94);
                }
                if let Some(ref pref_fmt) = hints.preferred_edit_format {
                    let h_fmt = harness.pairing_hints.edit_format.as_str();
                    let fmt_matches = (pref_fmt == "edit_diff"
                        && matches!(h_fmt, "edit_diff" | "hash_anchored"))
                        || (pref_fmt == "native_tools" && h_fmt == "tool_call");
                    if fmt_matches {
                        p_harness_ext = (p_harness_ext + 0.04).clamp(0.15, 0.94);
                    }
                }
            }
            let p_joint_ext = (0.55 * p_model_ext + 0.45 * p_harness_ext).clamp(0.12, 0.94);
            let w_ext = decayed_external_weight(total_runs);

            let (m_emp_a, m_emp_b) = if base_mcard.total_runs == 0 && !base_mcard.is_seeded {
                (1.0, 1.0)
            } else {
                // Shrink model-level empirical signal moderately when fusing with specific harness.
                (0.5 * base_mcard.alpha, 0.5 * base_mcard.beta)
            };
            let (h_emp_a, h_emp_b) = match hcard_opt {
                Some(hc) => ((hc.alpha - 2.0).max(0.0), (hc.beta - 2.0).max(0.0)),
                None => (0.0, 0.0),
            };

            let alpha = (m_emp_a + h_emp_a + w_ext * p_joint_ext).max(MIN_POSTERIOR_PARAM);
            let beta = (m_emp_b + h_emp_b + w_ext * (1.0 - p_joint_ext)).max(MIN_POSTERIOR_PARAM);
            let mean_p = (alpha / (alpha + beta)).clamp(0.0, 1.0);
            let sampled_p = match rng_seed {
                Some(seed) => {
                    let mut arm_rng = SeededRng::new(hash_arm_seed(seed, m_name, &harness.id));
                    let draw = sample_beta(&mut arm_rng, alpha, beta).unwrap_or(mean_p);
                    0.75 * mean_p + 0.25 * draw
                }
                None => {
                    let rng = live_rng.as_mut().expect("live_rng");
                    sample_beta(rng, alpha, beta).unwrap_or(mean_p)
                }
            };

            let arm_wh = hcard_opt
                .as_ref()
                .map(|hc| hc.ewma_wh)
                .filter(|w| *w > 0.0)
                .or_else(|| (base_mcard.ewma_wh > 0.0).then_some(base_mcard.ewma_wh))
                .or_else(|| {
                    let est_secs = hcard_opt
                        .as_ref()
                        .map(|hc| hc.ewma_latency_ms / 1000.0)
                        .filter(|s| *s > 0.0)
                        .unwrap_or(8.0);
                    sc_snap
                        .as_ref()
                        .and_then(|s| s.live_watts(&node))
                        .map(|w| (w * (est_secs / 3600.0)).max(0.0))
                })
                .unwrap_or(0.0);
            let c_kwh =
                if arm_wh > 0.0 && configured_kwh_rate.is_finite() && configured_kwh_rate > 0.0 {
                    (arm_wh / 1000.0) * configured_kwh_rate
                } else {
                    0.0
                };

            let swap_penalty = if *is_warm {
                0.0
            } else {
                spec.memory_gib.clamp(1.0, 64.0) * 0.0004
            };
            let expected_cost =
                ((1.0 - sampled_p) * c_cloud_direct.max(0.02)) + c_kwh + swap_penalty;
            let mean_cost = ((1.0 - mean_p) * c_cloud_direct.max(0.02)) + c_kwh + swap_penalty;
            let cloud_bypass = cfg.router.cloud_bypass_enabled
                && total_runs >= cfg.router.min_bypass_samples
                && c_cloud_direct > 0.0
                && mean_cost > c_cloud_direct;
            if cloud_bypass && fallback_reason.is_none() {
                fallback_reason = Some("cloud_roi_escalation".to_string());
            }

            out.push(JointArmChoice {
                model: (*m_name).to_string(),
                harness: harness.id.clone(),
                node: node.clone(),
                slot: slot_opt.map(|s| s.name.clone()),
                device: device.clone(),
                sampled_p_success: (sampled_p * 1000.0).round() / 1000.0,
                mean_p_success: (mean_p * 1000.0).round() / 1000.0,
                expected_cost_usd: (expected_cost * 1_000_000.0).round() / 1_000_000.0,
                direct_cloud_cost_usd: (c_cloud_direct * 1_000_000.0).round() / 1_000_000.0,
                cloud_bypass,
                recommended_cloud_model: cloud_bypass.then(|| rec_cloud.clone()).flatten(),
                fallback_reason,
                cmd_hint: format_harness_cmd_hint(harness, m_name, eff_ro),
            });
        }
    }

    out.sort_by(|a, b| {
        a.expected_cost_usd
            .total_cmp(&b.expected_cost_usd)
            .then_with(|| b.mean_p_success.total_cmp(&a.mean_p_success))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.harness.cmp(&b.harness))
    });
    out
}
