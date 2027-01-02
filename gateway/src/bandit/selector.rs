// gateway/src/bandit/selector.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Swap-aware per-step local model selector.
//!
//! Matches subtask complexity and capability keywords against configured
//! models while respecting live slot occupancy so single-slot setups avoid
//! unloading a warm model just for one small triage check.

use serde::{Deserialize, Serialize};

use crate::config::ModelSpec;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Small,
    Medium,
    Large,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Small => "small",
            Tier::Medium => "medium",
            Tier::Large => "large",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "small" | "s" | "fast" | "tiny" | "mini" => Some(Tier::Small),
            "medium" | "m" | "mid" => Some(Tier::Medium),
            "large" | "l" | "big" | "heavy" => Some(Tier::Large),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SlotSnapshot {
    pub name: String,
    pub memory_gib: f64,
    pub model: Option<String>,
    pub ready: bool,
    /// Effective device of the slot (issue #27): "gpu" or "cpu".
    pub device: String,
    /// Node hosting this slot ("local" for implicit local slots; issue #58).
    pub node: String,
    /// Live in-flight request count on this slot (issue #58).
    pub in_flight: usize,
    /// Configured concurrency cap for this slot (issue #58).
    pub max_concurrency: usize,
    /// Whether the hosting node is healthy and enabled (issue #58).
    pub node_healthy: bool,
    /// Node tags for `"tag:<tag>"` pin matching (issue #58).
    pub node_tags: Vec<String>,
}

impl Default for SlotSnapshot {
    fn default() -> Self {
        Self {
            name: String::new(),
            memory_gib: 0.0,
            model: None,
            ready: false,
            device: "gpu".to_string(),
            node: "local".to_string(),
            in_flight: 0,
            max_concurrency: 1,
            node_healthy: true,
            node_tags: Vec::new(),
        }
    }
}

impl SlotSnapshot {
    pub fn is_busy(&self) -> bool {
        self.in_flight >= self.max_concurrency.max(1)
    }

    pub fn norm_node(&self) -> &str {
        if self.node.is_empty() {
            "local"
        } else {
            self.node.as_str()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PickRequest {
    pub task: Option<String>,
    pub tier: Option<Tier>,
    pub allow_swap: bool,
    pub require_downloaded: bool,
    /// Explicit VRAM budget override in GiB. `None` lets the selector derive
    /// the budget from the app-guard assessment (issue #22); `Some(v)` uses v
    /// as the budget unconditionally.
    pub memory_budget_gib: Option<f64>,
    /// Minimum required context window in tokens (issue #30).
    pub min_context: Option<usize>,
    /// Optional historical usage/benchmark performance map for tie-breaking (issue #30).
    pub history:
        Option<std::collections::BTreeMap<String, crate::strategy_history::ModelPerfStats>>,
    /// Optional per-request urgency override ('interactive', 'normal', 'background').
    pub urgency: Option<crate::config::RequestUrgency>,
    /// Optional explicit SLA latency ceiling in seconds.
    pub max_latency_s: Option<f64>,
    /// Optional unified optimization profile ('accuracy', 'speed', 'cost', 'balanced', 'eco').
    pub optimize: Option<crate::config::OptimizationProfile>,
    /// Suppress lower-tier down-tiering on this pick (used by retry step-up).
    pub disable_downtier: bool,
    /// Optional hierarchical capability facet path (e.g. "spatial-3d/scene/openusd").
    pub facet: Option<String>,
    /// Required input/output modalities and protocol capabilities.
    pub required_modalities: Vec<crate::facets::Modality>,
    /// Hard-fail instead of falling back to text-only models when media modalities are absent.
    pub strict_modality_gate: bool,
}

#[derive(Clone, Debug, Default)]
pub struct BanditContext {
    pub state_dir: Option<std::path::PathBuf>,
    pub input_tokens: Option<usize>,
    pub rng_seed: Option<u64>,
    pub remote_fingerprints: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PickResult {
    pub model: String,
    pub tier: Tier,
    pub loaded_slot: Option<String>,
    pub would_swap: bool,
    pub reason: String,
    /// Target node hosting the selected slot (issue #58).
    pub node: Option<String>,
    /// Target slot name (warm, empty, or swap target; issue #58).
    pub slot: Option<String>,
    /// Live in-flight count on the target slot (issue #58).
    pub in_flight: usize,
    /// Concurrency cap of the target slot (issue #58).
    pub max_concurrency: usize,
    /// True when the target slot is at or above its concurrency cap (issue #58).
    pub busy: bool,
    /// True when an idle compatible slot (warm or empty) is ready immediately without waiting or evicting (issue #58).
    pub parallel_ready: bool,
    /// Probabilistic router or failover tier that made this decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_source: Option<crate::scorecard::RoutingSource>,
    /// Expected net USD cost of the chosen local candidate when Tier 2 bandit ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_cost_usd: Option<f64>,
    /// Direct cloud execution reference USD cost for the task tier when Tier 2 bandit ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_cloud_cost_usd: Option<f64>,
    /// True when confidence-gated cloud bypass recommends routing directly to cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_bypass: Option<bool>,
    /// Effective 4-tier execution mode selected ('gpu', 'hybrid', 'cpu', 'nvme').
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<String>,
    /// Selected coding harness ID when dynamic or pinned harness resolution is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Harness selection mode ("auto" or "pinned").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_mode: Option<String>,
    /// Suggested CLI invocation template for the chosen `(model, harness)` pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_cmd_hint: Option<String>,
    /// Recommended cloud model slug when Tier-3 `cloud_bypass` triggers (zero keys stored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_cloud_model: Option<String>,
    /// Structured fallback reason code when primary constraints degrade or escalate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    /// Cloud/third-party-backed prompt when an uninstalled vetted harness clearly outperforms installed ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_harness_install: Option<crate::harness::upgrade_advisor::HarnessInstallPrompt>,
    /// Consent-gated Companion MCP Bridge suggestion when a local DCC/engineering host binary is detected unwired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_bridge_install: Option<crate::harness::bridge_advisor::BridgeInstallPrompt>,
    /// Active 4-mode Companion Bridge execution mode when a domain bridge applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_mode: Option<String>,
    /// Resolved hierarchical capability facet path when inferred or supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facet: Option<String>,
    /// Active modality and protocol requirements enforced during selection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_modalities: Vec<String>,
}

/// Parse `"auto"` or `"auto:<task-or-tier>"`. Returns `None` for explicit model names.
pub fn parse_auto_target(target: &str) -> Option<(Option<String>, Option<Tier>)> {
    let trimmed = target.trim();
    if trimmed.eq_ignore_ascii_case("auto") {
        return Some((None, None));
    }
    let rest = trimmed
        .strip_prefix("auto:")
        .or_else(|| trimmed.strip_prefix("AUTO:"))?;
    let spec = rest.trim();
    if spec.is_empty() {
        return Some((None, None));
    }
    if let Some(tier) = Tier::parse(spec) {
        Some((None, Some(tier)))
    } else {
        Some((Some(spec.to_string()), None))
    }
}

/// Extract total parameter count in billions from model names/repos such as
/// `Qwen4-35B-A3B` (35.0), `Qwen2.5-7B-Instruct` (7.0), or `gemma-3-12b-it` (12.0).
pub fn parse_params_b_from_text(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    for raw in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '.') {
        let tok = raw.trim();
        let Some(num_str) = tok.strip_suffix('b') else {
            continue;
        };
        if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            continue;
        }
        if let Ok(val) = num_str.parse::<f64>() {
            if val > 0.0 && val < 10_000.0 {
                return Some(val);
            }
        }
    }
    None
}

fn tier_from_params(params_b: f64) -> Tier {
    if params_b <= 12.0 {
        Tier::Small
    } else if params_b <= 24.0 {
        Tier::Medium
    } else {
        Tier::Large
    }
}

/// Infer a model's size tier from explicit `tier`, `params_b`, repo/name `<N>B`,
/// `memory_gib`, or `size_gib`.
pub fn infer_tier(name: &str, spec: &ModelSpec) -> Tier {
    if let Some(t) = spec.tier.as_deref().and_then(Tier::parse) {
        return t;
    }
    if let Some(p) = spec.params_b.filter(|&v| v > 0.0) {
        return tier_from_params(p);
    }
    if let Some(src) = spec.source.as_deref() {
        if let Some(p) = parse_params_b_from_text(src) {
            return tier_from_params(p);
        }
    }
    if let Some(p) = parse_params_b_from_text(name) {
        return tier_from_params(p);
    }
    if spec.memory_gib > 0.0 {
        return if spec.memory_gib <= 9.0 {
            Tier::Small
        } else if spec.memory_gib <= 16.0 {
            Tier::Medium
        } else {
            Tier::Large
        };
    }
    if let Some(sz) = spec
        .size_gib
        .filter(|&v| v > 0.0)
        .or_else(|| crate::runtime::probe_cached_model_size_gib(spec).filter(|&v| v > 0.0))
    {
        return if sz <= 7.5 {
            Tier::Small
        } else if sz <= 14.0 {
            Tier::Medium
        } else {
            Tier::Large
        };
    }
    Tier::Medium
}

/// Map a task description/keyword to its target minimum tier and capability tags.
pub fn task_target_tier(task: &str) -> (Tier, Vec<String>) {
    let norm = task.trim().to_ascii_lowercase();
    if let Some(tier) = Tier::parse(&norm) {
        return (tier, Vec::new());
    }
    let words: Vec<&str> = norm
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has = |keys: &[&str]| keys.iter().any(|k| words.contains(k) || norm.contains(k));

    if has(&[
        "triage",
        "log",
        "logs",
        "classify",
        "classification",
        "extract",
        "format",
        "commit",
        "summarize",
        "summary",
        "translate",
        "translation",
        "quick",
    ]) {
        return (
            Tier::Small,
            vec![
                norm,
                "triage".into(),
                "summarize".into(),
                "writing".into(),
                "general".into(),
            ],
        );
    }
    if has(&["code", "coding", "debug", "refactor", "fix", "patch"]) {
        return (Tier::Large, vec![norm, "code".into(), "coding".into()]);
    }
    if has(&[
        "reasoning",
        "critique",
        "review",
        "analysis",
        "analyze",
        "architecture",
        "plan",
        "long-context",
    ]) {
        return (
            Tier::Large,
            vec![
                norm,
                "reasoning".into(),
                "critique".into(),
                "analysis".into(),
            ],
        );
    }
    if has(&["writing", "draft", "edit", "docs", "email", "general"]) {
        return (
            Tier::Medium,
            vec![norm, "writing".into(), "general".into(), "summarize".into()],
        );
    }
    if norm.is_empty() {
        (Tier::Medium, Vec::new())
    } else if let Some((fp, seed)) = crate::facets::resolve_freeform_facet(&norm) {
        let tier = seed.map_or(Tier::Medium, |s| s.default_tier);
        let mut kws = vec![norm, fp.as_str().to_string()];
        let root = fp.root_domain().to_string();
        if !kws.contains(&root) {
            kws.push(root);
        }
        (tier, kws)
    } else {
        (Tier::Medium, vec![norm])
    }
}

pub(crate) fn capability_score(spec: &ModelSpec, keywords: &[String]) -> u8 {
    if keywords.is_empty() {
        return 1;
    }
    for kw in keywords {
        let in_meta = spec
            .roles
            .iter()
            .chain(spec.tags.iter())
            .chain(spec.capabilities.iter())
            .chain(spec.facets.iter())
            .any(|v| v.eq_ignore_ascii_case(kw));
        if in_meta {
            return 2;
        }
    }
    if let Some(pick) = spec.pick.as_deref() {
        let pick_l = pick.to_ascii_lowercase();
        if keywords.iter().any(|kw| pick_l.contains(kw)) {
            return 1;
        }
    }
    0
}

pub(crate) fn capability_score_for_model(
    name: &str,
    spec: &ModelSpec,
    keywords: &[String],
    target_facet: Option<&crate::facets::FacetPath>,
) -> u8 {
    let base = capability_score(spec, keywords);
    let Some(fp) = target_facet.filter(|f| f.as_str() != "general") else {
        return base;
    };
    let model_facets = crate::facets::effective_model_facets(name, spec);
    let aff = crate::facets::facet_affinity_score(fp, &model_facets);
    if aff >= 0.85 {
        3
    } else if aff >= 0.45 {
        base.max(2)
    } else if aff > 0.0 {
        base.max(1)
    } else {
        base
    }
}

#[path = "selector_rank.rs"]
pub(crate) mod rank;
#[path = "selector_score.rs"]
pub(crate) mod score;
pub use score::{select_model, select_model_with_bandit};

#[cfg(test)]
#[path = "selector_tests.rs"]
mod tests;
