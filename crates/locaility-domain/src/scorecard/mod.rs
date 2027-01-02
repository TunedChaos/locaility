// crates/locaility-domain/src/scorecard/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Node-local empirical model scorecards persisted in `<state_dir>/locaility.db`.
//!
//! Tracks per-`(node_id, hardware_fingerprint, model_id, task_tier)` Beta
//! posteriors (`alpha`, `beta`) for local completion without cloud escalation,
//! plus EWMA latency, throughput, energy (Wh), and cloud review counts.

pub mod cache;
pub mod community_priors;
pub mod facet_coalesce;
pub mod facet_store;
pub mod feedback;
pub mod fingerprint;
pub mod harness_store;
pub mod joint_arm_store;
pub mod store;

#[cfg(test)]
mod joint_arm_tests;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

use crate::selector::Tier;

/// Minimum strictly positive floor enforced when writing Beta parameters.
pub const MIN_POSTERIOR_PARAM: f64 = 1e-3;

/// Default neutral weak-prior pseudo-count (`alpha + beta = 5.0`).
pub const DEFAULT_PRIOR_STRENGTH: f64 = 5.0;

/// Composite primary key for one empirical scorecard entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScorecardKey {
    pub node_id: String,
    pub hardware_fingerprint: String,
    pub model_id: String,
    pub task_tier: Tier,
}

impl ScorecardKey {
    pub fn new(
        node_id: impl Into<String>,
        hardware_fingerprint: impl Into<String>,
        model_id: impl Into<String>,
        task_tier: Tier,
    ) -> Self {
        let raw_node = node_id.into();
        let norm_node = if raw_node.trim().is_empty() {
            "local".to_string()
        } else {
            raw_node.trim().to_string()
        };
        Self {
            node_id: norm_node,
            hardware_fingerprint: hardware_fingerprint.into(),
            model_id: model_id.into(),
            task_tier,
        }
    }
}

/// Empirical performance posterior and EWMA telemetry for one `(node, hw, model, tier)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelScorecard {
    pub key: ScorecardKey,
    pub alpha: f64,
    pub beta: f64,
    pub ewma_latency_ms: f64,
    pub ewma_tok_s: f64,
    pub ewma_wh: f64,
    pub ewma_cloud_reviews: f64,
    pub total_runs: u64,
    pub escalations: u64,
    pub is_seeded: bool,
    pub prior_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    pub updated_at: String,
}

impl ModelScorecard {
    /// True when all stored floating-point fields are finite and valid for Beta sampling.
    pub fn is_valid(&self) -> bool {
        self.alpha.is_finite()
            && self.beta.is_finite()
            && self.alpha > 0.0
            && self.beta > 0.0
            && self.ewma_latency_ms.is_finite()
            && self.ewma_latency_ms >= 0.0
            && self.ewma_tok_s.is_finite()
            && self.ewma_tok_s >= 0.0
            && self.ewma_wh.is_finite()
            && self.ewma_wh >= 0.0
            && self.ewma_cloud_reviews.is_finite()
            && self.ewma_cloud_reviews >= 0.0
    }

    /// Posterior mean completion probability `alpha / (alpha + beta)` in `[0.0, 1.0]`.
    pub fn posterior_mean(&self) -> f64 {
        let sum = self.alpha + self.beta;
        if !sum.is_finite() || sum <= 0.0 {
            return 0.5;
        }
        (self.alpha / sum).clamp(0.0, 1.0)
    }

    /// Posterior standard deviation of `Beta(alpha, beta)`.
    pub fn posterior_std(&self) -> f64 {
        let sum = self.alpha + self.beta;
        if !sum.is_finite() || sum <= 0.0 {
            return 0.25;
        }
        let denom = sum * sum * (sum + 1.0);
        if !denom.is_finite() || denom <= 0.0 {
            return 0.0;
        }
        let var = (self.alpha * self.beta) / denom;
        if var.is_finite() && var > 0.0 {
            var.sqrt()
        } else {
            0.0
        }
    }

    /// Lower 1-sigma posterior confidence bound `(mean - std)` clamped to `[0.0, 1.0]`.
    pub fn posterior_lcb(&self) -> f64 {
        (self.posterior_mean() - self.posterior_std()).clamp(0.0, 1.0)
    }

    /// Effective sample size `alpha + beta`.
    pub fn effective_samples(&self) -> f64 {
        let sum = self.alpha + self.beta;
        if sum.is_finite() && sum > 0.0 {
            sum
        } else {
            0.0
        }
    }

    /// Empirical cloud escalation rate `escalations / total_runs` in `[0.0, 1.0]`.
    pub fn escalation_rate(&self) -> f64 {
        if self.total_runs == 0 {
            return 0.0;
        }
        (self.escalations as f64 / self.total_runs as f64).clamp(0.0, 1.0)
    }

    /// Construct an ephemeral neutral weak prior (`alpha = beta = 0.5 * prior_strength`)
    /// used when sibling models already have scorecards so unscored models are not starved.
    pub fn ephemeral_neutral_prior(key: ScorecardKey, prior_strength: f64, now_iso: &str) -> Self {
        let strength = if prior_strength.is_finite() && prior_strength >= 1.0 {
            prior_strength.min(50.0)
        } else {
            DEFAULT_PRIOR_STRENGTH
        };
        let half = (0.5 * strength).max(MIN_POSTERIOR_PARAM);
        Self {
            key,
            alpha: half,
            beta: half,
            ewma_latency_ms: 0.0,
            ewma_tok_s: 0.0,
            ewma_wh: 0.0,
            ewma_cloud_reviews: 0.0,
            total_runs: 0,
            escalations: 0,
            is_seeded: false,
            prior_source: "ephemeral_neutral".to_string(),
            last_used_at: None,
            updated_at: now_iso.to_string(),
        }
    }

    /// Construct a weak prior from an external benchmark score normalized to `[0.0, 1.0]`.
    /// Clamps external scores to `[0.10, 0.90]` so 5 to 10 local runs override public bias.
    pub fn weak_prior_from_score(
        key: ScorecardKey,
        normalized_score_01: f64,
        prior_strength: f64,
        source: &str,
        now_iso: &str,
    ) -> Self {
        let strength = if prior_strength.is_finite() && prior_strength >= 1.0 {
            prior_strength.min(50.0)
        } else {
            DEFAULT_PRIOR_STRENGTH
        };
        let s = if normalized_score_01.is_finite() {
            normalized_score_01.clamp(0.10, 0.90)
        } else {
            0.50
        };
        let alpha = (strength * s).max(MIN_POSTERIOR_PARAM);
        let beta = (strength * (1.0 - s)).max(MIN_POSTERIOR_PARAM);
        Self {
            key,
            alpha,
            beta,
            ewma_latency_ms: 0.0,
            ewma_tok_s: 0.0,
            ewma_wh: 0.0,
            ewma_cloud_reviews: 0.0,
            total_runs: 0,
            escalations: 0,
            is_seeded: false,
            prior_source: source.to_string(),
            last_used_at: None,
            updated_at: now_iso.to_string(),
        }
    }
}

/// Explicit routing tier / failover reason code emitted into logs, headers, and usage history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingSource {
    BanditPrimary,
    BanditCloudBypass,
    FallbackDisabled,
    FallbackColdStart,
    FallbackStoreError,
    FallbackStaleHardware,
    FallbackInvalidPosterior,
}

impl RoutingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BanditPrimary => "bandit_primary",
            Self::BanditCloudBypass => "bandit_cloud_bypass",
            Self::FallbackDisabled => "fallback_disabled",
            Self::FallbackColdStart => "fallback_cold_start",
            Self::FallbackStoreError => "fallback_store_error",
            Self::FallbackStaleHardware => "fallback_stale_hardware",
            Self::FallbackInvalidPosterior => "fallback_invalid_posterior",
        }
    }
}

/// Compact per-tier model summary published in node `/health` heartbeats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierScorecardSummary {
    pub task_tier: Tier,
    pub model_id: String,
    pub alpha: f64,
    pub beta: f64,
    pub mean_p_success: f64,
    #[serde(default)]
    pub ewma_latency_ms: f64,
    #[serde(default)]
    pub ewma_tok_s: f64,
    #[serde(default)]
    pub ewma_wh: f64,
    #[serde(default)]
    pub ewma_cloud_reviews: f64,
    #[serde(default)]
    pub total_runs: u64,
    #[serde(default)]
    pub is_seeded: bool,
}

/// Compact per-facet empirical summary emitted additively on worker `/health`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacetScorecardSummary {
    pub facet: String,
    pub task_tier: Tier,
    pub model_id: String,
    pub alpha: f64,
    pub beta: f64,
    pub mean_p_success: f64,
    #[serde(default)]
    pub ewma_latency_ms: f64,
    #[serde(default)]
    pub ewma_tok_s: f64,
    #[serde(default)]
    pub ewma_wh: f64,
    #[serde(default)]
    pub total_runs: u64,
}

/// Observed execution outcome recorded into a node's scorecard.
#[derive(Debug, Clone)]
pub struct TaskOutcome {
    pub key: ScorecardKey,
    pub local_passed: bool,
    pub cloud_reviews: u32,
    pub escalated_to_cloud: bool,
    pub latency_ms: Option<f64>,
    pub tok_s: Option<f64>,
    pub measured_wh: Option<f64>,
    pub is_bootstrap_seed: bool,
    pub prior_source: Option<String>,
}

/// Proportional non-stationarity decay update for `Beta(alpha, beta)`.
pub fn update_beta_posterior(
    alpha: f64,
    beta: f64,
    success: bool,
    max_effective_samples: f64,
) -> (f64, f64) {
    let mut a = if alpha.is_finite() && alpha > 0.0 {
        alpha
    } else {
        0.5 * DEFAULT_PRIOR_STRENGTH
    };
    let mut b = if beta.is_finite() && beta > 0.0 {
        beta
    } else {
        0.5 * DEFAULT_PRIOR_STRENGTH
    };
    if success {
        a += 1.0;
    } else {
        b += 1.0;
    }
    let cap = if max_effective_samples.is_finite() && max_effective_samples >= 2.0 {
        max_effective_samples
    } else {
        100.0
    };
    let total = a + b;
    if total.is_finite() && total > cap {
        let scale = cap / total;
        a = (a * scale).max(MIN_POSTERIOR_PARAM);
        b = (b * scale).max(MIN_POSTERIOR_PARAM);
    }
    (a.max(MIN_POSTERIOR_PARAM), b.max(MIN_POSTERIOR_PARAM))
}

/// Guarded EWMA step ignoring non-finite or negative observations.
pub fn update_ewma(prev: f64, obs: Option<f64>, weight: f64, has_history: bool) -> f64 {
    let base = if prev.is_finite() && prev >= 0.0 {
        prev
    } else {
        0.0
    };
    let Some(val) = obs.filter(|v| v.is_finite() && *v >= 0.0) else {
        return base;
    };
    if !has_history {
        return val;
    }
    let w = if weight.is_finite() {
        weight.clamp(0.01, 1.0)
    } else {
        0.20
    };
    ((1.0 - w) * base + w * val).max(0.0)
}

const MAX_HEALTH_VERSION_LEN: usize = 64;
const MAX_SCORECARD_SUMMARIES: usize = 16;
const MAX_FACET_SCORECARD_SUMMARIES: usize = 32;

/// Additive worker `/health` payload fields parsed by the coordinator.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeHealthReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scorecard_summaries: Vec<TierScorecardSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub facet_scorecard_summaries: Vec<FacetScorecardSummary>,
}

pub fn sanitize_health_fingerprint(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() || raw.len() > MAX_HEALTH_VERSION_LEN {
        return None;
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(raw.to_string())
}

pub fn sanitize_health_version(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_HEALTH_VERSION_LEN {
        return None;
    }
    Some(trimmed.to_string())
}

pub fn sanitize_health_summaries(raw: Vec<TierScorecardSummary>) -> Vec<TierScorecardSummary> {
    raw.into_iter()
        .filter(|s| {
            !s.model_id.trim().is_empty()
                && s.model_id.len() <= 128
                && !s.model_id.chars().any(char::is_control)
                && s.alpha.is_finite()
                && s.beta.is_finite()
                && s.alpha > 0.0
                && s.beta > 0.0
                && s.ewma_latency_ms.is_finite()
                && s.ewma_latency_ms >= 0.0
                && s.ewma_tok_s.is_finite()
                && s.ewma_tok_s >= 0.0
                && s.ewma_wh.is_finite()
                && s.ewma_wh >= 0.0
        })
        .take(MAX_SCORECARD_SUMMARIES)
        .collect()
}

pub fn sanitize_health_facet_summaries(
    raw: Vec<FacetScorecardSummary>,
) -> Vec<FacetScorecardSummary> {
    raw.into_iter()
        .filter(|s| {
            !s.model_id.trim().is_empty()
                && s.model_id.len() <= 128
                && !s.model_id.chars().any(char::is_control)
                && crate::facets::FacetPath::parse(&s.facet)
                    .is_some_and(|fp| fp.as_str() != "general")
                && s.alpha.is_finite()
                && s.beta.is_finite()
                && s.alpha > 0.0
                && s.beta > 0.0
                && s.ewma_latency_ms.is_finite()
                && s.ewma_latency_ms >= 0.0
                && s.ewma_tok_s.is_finite()
                && s.ewma_tok_s >= 0.0
                && s.ewma_wh.is_finite()
                && s.ewma_wh >= 0.0
        })
        .take(MAX_FACET_SCORECARD_SUMMARIES)
        .collect()
}

/// Parse a worker `/health` JSON object into a sanitized [`NodeHealthReport`].
pub fn parse_health_report(body: &serde_json::Value) -> NodeHealthReport {
    let version = sanitize_health_version(body.get("version").and_then(serde_json::Value::as_str));
    let hardware_fingerprint = sanitize_health_fingerprint(
        body.get("hardware_fingerprint")
            .and_then(serde_json::Value::as_str),
    );
    let raw_summaries: Vec<TierScorecardSummary> = body
        .get("scorecard_summaries")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let raw_facet_summaries: Vec<FacetScorecardSummary> = body
        .get("facet_scorecard_summaries")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    NodeHealthReport {
        version,
        hardware_fingerprint,
        scorecard_summaries: sanitize_health_summaries(raw_summaries),
        facet_scorecard_summaries: sanitize_health_facet_summaries(raw_facet_summaries),
    }
}
