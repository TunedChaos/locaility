// gateway/src/profiles/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Per-model inference parameter profiles: built-in catalog, five-layer
//! resolution, request-time application (fill_missing, clamp, enforce),
//! per-model cloud pricing, local calibration, CLI, and /admin/profiles.

pub mod admin;
pub mod apply;
pub mod attestation;
pub mod calibrate;
pub mod catalog;
pub mod cli;
pub mod contribute;
pub mod model_intel;
pub mod model_intel_sources;
pub mod resolve;
pub mod sanitize;
mod sanitize_licensing;
mod sanitize_schema;
pub mod sync;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
#[path = "registry_tests.rs"]
mod registry_tests;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use apply::{apply_to_chat_body, DEFAULT_MAX_TOKENS_FLOOR_ABOVE, PROFILE_HEADER};
pub use catalog::Catalog;
pub use resolve::{plan_hint_for_model, resolve_for_config, resolve_pricing};

/// User optimization posture controlling cost vs. quality defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfilePosture {
    Fast,
    Eco,
    #[default]
    Balanced,
    Quality,
}

impl ProfilePosture {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fast" | "speed" | "fastest" => Some(Self::Fast),
            "eco" | "budget" => Some(Self::Eco),
            "balanced" | "default" => Some(Self::Balanced),
            "quality" | "max" | "accuracy" => Some(Self::Quality),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Eco => "eco",
            Self::Balanced => "balanced",
            Self::Quality => "quality",
        }
    }
}

/// How resolved profile parameters interact with client-supplied fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfilePolicy {
    /// Inject parameters only when the client omitted them (default).
    #[default]
    FillMissing,
    /// Inject omitted fields and clamp numeric fields within configured bounds.
    Clamp,
    /// Overwrite client-supplied fields with profile defaults (respecting bounds).
    Enforce,
}

impl ProfilePolicy {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fill_missing" | "fill-missing" | "defaults" => Some(Self::FillMissing),
            "clamp" | "guardrails" => Some(Self::Clamp),
            "enforce" | "force" => Some(Self::Enforce),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::FillMissing => "fill_missing",
            Self::Clamp => "clamp",
            Self::Enforce => "enforce",
        }
    }
}

/// Request-time inference parameter values. `None` means unspecified at this layer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParamValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_body: BTreeMap<String, Value>,
}

impl ParamValues {
    pub fn is_empty(&self) -> bool {
        self.max_tokens.is_none()
            && self.temperature.is_none()
            && self.top_p.is_none()
            && self.reasoning_effort.is_none()
            && self.max_rounds.is_none()
            && self.presence_penalty.is_none()
            && self.frequency_penalty.is_none()
            && self.extra_body.is_empty()
    }

    /// Merge `other` over `self`, recording provenance for each overridden key.
    pub fn merge_from(
        &mut self,
        other: &ParamValues,
        source: &str,
        provenance: &mut BTreeMap<String, String>,
    ) {
        if let Some(v) = other.max_tokens {
            self.max_tokens = Some(v);
            provenance.insert("max_tokens".to_string(), source.to_string());
        }
        if let Some(v) = other.temperature {
            self.temperature = Some(v);
            provenance.insert("temperature".to_string(), source.to_string());
        }
        if let Some(v) = other.top_p {
            self.top_p = Some(v);
            provenance.insert("top_p".to_string(), source.to_string());
        }
        if let Some(ref v) = other.reasoning_effort {
            if !v.trim().is_empty() {
                self.reasoning_effort = Some(v.trim().to_ascii_lowercase());
                provenance.insert("reasoning_effort".to_string(), source.to_string());
            }
        }
        if let Some(v) = other.max_rounds.filter(|&n| n > 0) {
            self.max_rounds = Some(v);
            provenance.insert("max_rounds".to_string(), source.to_string());
        }
        if let Some(v) = other.presence_penalty {
            self.presence_penalty = Some(v);
            provenance.insert("presence_penalty".to_string(), source.to_string());
        }
        if let Some(v) = other.frequency_penalty {
            self.frequency_penalty = Some(v);
            provenance.insert("frequency_penalty".to_string(), source.to_string());
        }
        for (k, v) in &other.extra_body {
            self.extra_body.insert(k.clone(), v.clone());
            provenance.insert(format!("extra_body.{k}"), source.to_string());
        }
    }
}

/// Optional numeric guardrail bounds enforced when policy is `clamp` or `enforce`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParamBounds {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_max: Option<u32>,
    /// Only raise `max_tokens` to `max_tokens_min` when the client requested a
    /// value strictly above this threshold (default 256), leaving intentional
    /// tiny probes and classifiers untouched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_floor_above: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature_max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p_max: Option<f64>,
}

impl ParamBounds {
    pub fn merge_from(&mut self, other: &ParamBounds) {
        if other.max_tokens_min.is_some() {
            self.max_tokens_min = other.max_tokens_min;
        }
        if other.max_tokens_max.is_some() {
            self.max_tokens_max = other.max_tokens_max;
        }
        if other.max_tokens_floor_above.is_some() {
            self.max_tokens_floor_above = other.max_tokens_floor_above;
        }
        if other.temperature_min.is_some() {
            self.temperature_min = other.temperature_min;
        }
        if other.temperature_max.is_some() {
            self.temperature_max = other.temperature_max;
        }
        if other.top_p_min.is_some() {
            self.top_p_min = other.top_p_min;
        }
        if other.top_p_max.is_some() {
            self.top_p_max = other.top_p_max;
        }
    }
}

/// Per-model cloud token pricing (USD per 1M tokens) for ROI accounting.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelPricing {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_usd_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_usd_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_input_usd_per_1m: Option<f64>,
}

impl ModelPricing {
    pub fn merge_from(&mut self, other: &ModelPricing) {
        if other.input_usd_per_1m.is_some() {
            self.input_usd_per_1m = other.input_usd_per_1m;
        }
        if other.output_usd_per_1m.is_some() {
            self.output_usd_per_1m = other.output_usd_per_1m;
        }
        if other.cached_input_usd_per_1m.is_some() {
            self.cached_input_usd_per_1m = other.cached_input_usd_per_1m;
        }
    }

    pub fn resolved_rates(&self, fallback_in: f64, fallback_out: f64) -> (f64, f64, f64) {
        let in_rate = self
            .input_usd_per_1m
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(fallback_in);
        let out_rate = self
            .output_usd_per_1m
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(fallback_out);
        let cached_rate = self
            .cached_input_usd_per_1m
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(in_rate * 0.1);
        (in_rate, out_rate, cached_rate)
    }
}

/// Architecture and tier hints from a model family profile (`execution_hints`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExecutionHints {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_params_b: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_params_b: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recommended_modes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moe_expert_tensor_pattern: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preferred_cpu_quants: Vec<String>,
}

/// One profile entry in `rules/model_profiles.json` or user `config.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProfileSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// "local" or "cloud".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_model: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<ProfilePolicy>,
    #[serde(skip_serializing_if = "ParamValues::is_empty")]
    pub defaults: ParamValues,
    /// Convenience flat fields accepted directly on user overrides.
    #[serde(flatten)]
    pub flat: ParamValues,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<ParamBounds>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_task: BTreeMap<String, ParamValues>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_posture: BTreeMap<String, ParamValues>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub avoid_tasks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_hints: Option<ExecutionHints>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub facets: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modalities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub licensing: Option<crate::licensing::ModelLicensing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_hints: Option<crate::licensing::ModelHarnessHints>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Final resolved profile for one (model, task, posture) query.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResolvedProfile {
    pub model: String,
    pub matched_pattern: Option<String>,
    pub match_kind: Option<String>,
    pub family: Option<String>,
    pub kind: Option<String>,
    pub provider: Option<String>,
    pub thinking_model: bool,
    pub posture: ProfilePosture,
    pub policy: ProfilePolicy,
    pub task: Option<String>,
    pub params: ParamValues,
    pub bounds: ParamBounds,
    pub pricing: ModelPricing,
    pub avoid_tasks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub licensing: Option<crate::licensing::ModelLicensing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_hints: Option<crate::licensing::ModelHarnessHints>,
    pub notes: Option<String>,
    /// Provenance map: field name -> layer label that supplied the winning value.
    pub sources: BTreeMap<String, String>,
}

impl ResolvedProfile {
    pub fn effective_max_rounds(&self, global_cap: i64) -> i64 {
        self.params
            .max_rounds
            .filter(|&n| n > 0)
            .unwrap_or_else(|| global_cap.max(1))
    }
}

/// Compact profile hint attached to `strategy::PlanStep` and `locaility_plan`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfilePlanHint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_pattern: Option<String>,
    pub posture: String,
    pub policy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub max_rounds: i64,
    pub thinking_model: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub avoid_tasks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}
