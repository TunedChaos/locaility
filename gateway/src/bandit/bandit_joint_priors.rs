// gateway/src/bandit/bandit_joint_priors.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
#![allow(dead_code)]
//! External model/harness prior fusion, parameter estimation, and pairing
//! affinity helpers for `bandit_joint`.

use crate::bandit_facets::MAX_FACET_AFFINITY_WEIGHT;
use crate::config::ModelSpec;
use crate::facets::{effective_model_facets, facet_affinity_score, FacetPath};
use crate::harness::auto_select::AutoHarnessIntent;
use crate::harness::{AutonomyTier, HarnessEntry, HookRating, RecoveryTier};
use crate::profiles::model_intel::{lookup_model_intel, ModelIntelBundle, ModelIntelEntry};
use crate::scorecard::{ModelScorecard, MIN_POSTERIOR_PARAM};
use crate::selector::{infer_tier, parse_params_b_from_text, Tier};

pub const MAX_EXTERNAL_PRIOR_WEIGHT: f64 = 4.0;
pub const EXTERNAL_DECAY_TAU: f64 = 5.0;

pub fn decayed_external_weight(empirical_runs: u64) -> f64 {
    MAX_EXTERNAL_PRIOR_WEIGHT * (-(empirical_runs as f64) / EXTERNAL_DECAY_TAU).exp()
}

pub(crate) fn project_model_quality_01(
    entry: &ModelIntelEntry,
    role_hint: Option<&str>,
) -> Option<f64> {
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
        let base_reg = 2.0;
        out.alpha = (0.5 * base_reg + w * p_ext).max(MIN_POSTERIOR_PARAM);
        out.beta = (0.5 * base_reg + w * (1.0 - p_ext)).max(MIN_POSTERIOR_PARAM);
    } else {
        out.alpha = (card.alpha + w * p_ext).max(MIN_POSTERIOR_PARAM);
        out.beta = (card.beta + w * (1.0 - p_ext)).max(MIN_POSTERIOR_PARAM);
    }
    out
}

pub(crate) fn estimate_model_params_b(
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

pub(crate) fn model_supports_strong_tools(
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

pub(crate) fn harness_pairing_prior_01(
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

pub(crate) fn best_cloud_recommendation(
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

pub(crate) fn apply_cold_facet_affinity(
    card: &mut ModelScorecard,
    model_name: &str,
    spec: &ModelSpec,
    target_facet: Option<&FacetPath>,
) {
    let Some(fp) = target_facet.filter(|f| f.as_str() != "general") else {
        return;
    };
    let model_facets = effective_model_facets(model_name, spec);
    let aff = facet_affinity_score(fp, &model_facets);
    if aff <= 0.0 {
        return;
    }
    let lora_bonus = if spec.adapter_of.is_some() && aff >= 0.65 {
        1.0
    } else {
        0.0
    };
    let w_aff = MAX_FACET_AFFINITY_WEIGHT * aff + lora_bonus;
    let p_spec = (0.58 + 0.30 * aff).clamp(0.55, 0.88);
    card.alpha = (card.alpha + w_aff * p_spec).max(MIN_POSTERIOR_PARAM);
    card.beta = (card.beta + w_aff * (1.0 - p_spec)).max(MIN_POSTERIOR_PARAM);
    card.is_seeded = true;
}
