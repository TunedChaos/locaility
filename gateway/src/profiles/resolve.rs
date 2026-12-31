// gateway/src/profiles/resolve.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Five-layer profile resolution:
//!   1. Built-in catalog (`rules/model_profiles.json`)
//!   2. User posture (`eco`, `balanced`, `quality`)
//!   3. User top-level `config.model_profiles` (exact/glob)
//!   4. Per-model inline `models.<name>.profile`
//!   5. Task variant (`by_task.<task>`) collected across matched layers

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::{Config, ModelSpec};

use super::catalog::{lookup_in_map, Catalog, MatchKind};
use super::{
    ModelPricing, ModelProfileSpec, ParamBounds, ParamValues, ProfilePlanHint, ProfilePolicy,
    ProfilePosture, ResolvedProfile,
};

/// Inputs to pure profile resolution.
pub struct ResolveInput<'a> {
    pub model: &'a str,
    pub api_model: Option<&'a str>,
    pub source: Option<&'a str>,
    pub task: Option<&'a str>,
    pub posture: ProfilePosture,
    pub policy_override: Option<ProfilePolicy>,
    pub user_profiles: &'a BTreeMap<String, ModelProfileSpec>,
    pub model_inline: Option<&'a ModelProfileSpec>,
}

/// Normalize task identifiers so synonyms (`routine`/`triage`, `security`/`security_audit`)
/// resolve cleanly against `by_task` maps.
pub(crate) fn normalize_task_key(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "security" | "audit" | "sec" => "security_audit".to_string(),
        "summarize" | "summary" | "classify" => "triage".to_string(),
        "refactor" | "debug" | "algorithm" | "complex" => "hard".to_string(),
        other => other.to_string(),
    }
}

fn apply_spec_base(
    out: &mut ResolvedProfile,
    spec: &ModelProfileSpec,
    layer: &str,
    by_task_merged: &mut BTreeMap<String, (ParamValues, String)>,
    by_posture_merged: &mut BTreeMap<String, (ParamValues, String)>,
) {
    if spec.family.is_some() {
        out.family = spec.family.clone();
    }
    if spec.kind.is_some() {
        out.kind = spec.kind.clone();
    }
    if spec.provider.is_some() {
        out.provider = spec.provider.clone();
    }
    if let Some(thinking) = spec.thinking_model {
        out.thinking_model = thinking;
    }
    if let Some(policy) = spec.policy {
        out.policy = policy;
        out.sources.insert("policy".to_string(), layer.to_string());
    }
    out.params
        .merge_from(&spec.defaults, layer, &mut out.sources);
    out.params.merge_from(&spec.flat, layer, &mut out.sources);
    if let Some(ref bounds) = spec.bounds {
        out.bounds.merge_from(bounds);
    }
    if let Some(ref pricing) = spec.pricing {
        out.pricing.merge_from(pricing);
    }
    if !spec.avoid_tasks.is_empty() {
        out.avoid_tasks = spec.avoid_tasks.clone();
    }
    if spec.licensing.is_some() {
        out.licensing = spec.licensing.clone();
    }
    if spec
        .harness_hints
        .as_ref()
        .is_some_and(|h| !h.is_empty())
    {
        out.harness_hints = spec.harness_hints.clone();
    }
    if spec.notes.is_some() {
        out.notes = spec.notes.clone();
    }
    for (task_k, vals) in &spec.by_task {
        let key = normalize_task_key(task_k);
        let entry = by_task_merged
            .entry(key)
            .or_insert_with(|| (ParamValues::default(), format!("{layer}.by_task")));
        let mut ignored = BTreeMap::new();
        entry.0.merge_from(vals, layer, &mut ignored);
        entry.1 = format!("{layer}.by_task.{task_k}");
    }
    for (posture_k, vals) in &spec.by_posture {
        let key = posture_k.trim().to_ascii_lowercase();
        let entry = by_posture_merged
            .entry(key)
            .or_insert_with(|| (ParamValues::default(), format!("{layer}.by_posture")));
        let mut ignored = BTreeMap::new();
        entry.0.merge_from(vals, layer, &mut ignored);
        entry.1 = format!("{layer}.by_posture.{posture_k}");
    }
}

/// Generic posture fallback adjustments when a profile omits explicit
/// `by_posture.<eco|quality>` entries.
fn apply_generic_posture_fallback(out: &mut ResolvedProfile, posture: ProfilePosture) {
    let label = format!("posture:{}", posture.as_str());
    match posture {
        ProfilePosture::Balanced => {}
        ProfilePosture::Fast => {
            if out.thinking_model {
                out.params.reasoning_effort = Some("low".to_string());
                out.sources
                    .insert("reasoning_effort".to_string(), label.clone());
            }
            if let Some(rounds) = out.params.max_rounds {
                if rounds > 2 {
                    out.params.max_rounds = Some(2);
                    out.sources.insert("max_rounds".to_string(), label);
                }
            }
        }
        ProfilePosture::Eco => {
            if (out.thinking_model && out.params.reasoning_effort.is_none())
                || out.params.reasoning_effort.as_deref() == Some("medium")
            {
                out.params.reasoning_effort = Some("low".to_string());
                out.sources
                    .insert("reasoning_effort".to_string(), label.clone());
            }
            if let Some(rounds) = out.params.max_rounds {
                if rounds > 2 {
                    out.params.max_rounds = Some((rounds - 1).max(2));
                    out.sources.insert("max_rounds".to_string(), label);
                }
            }
        }
        ProfilePosture::Quality => {
            if out.thinking_model && out.params.reasoning_effort.as_deref() == Some("low") {
                out.params.reasoning_effort = Some("medium".to_string());
                out.sources
                    .insert("reasoning_effort".to_string(), label.clone());
            }
            if let Some(max_tok) = out.params.max_tokens {
                if out.thinking_model && max_tok < 12288 {
                    out.params.max_tokens = Some(12288);
                    out.sources.insert("max_tokens".to_string(), label);
                }
            }
        }
    }
}

/// Pure five-layer resolution of a model profile.
pub fn resolve_profile(catalog: &Catalog, input: ResolveInput<'_>) -> ResolvedProfile {
    let mut out = ResolvedProfile {
        model: input.model.to_string(),
        posture: input.posture,
        policy: ProfilePolicy::FillMissing,
        task: input.task.map(normalize_task_key),
        bounds: ParamBounds::default(),
        pricing: ModelPricing::default(),
        ..ResolvedProfile::default()
    };

    let mut by_task_merged: BTreeMap<String, (ParamValues, String)> = BTreeMap::new();
    let mut by_posture_merged: BTreeMap<String, (ParamValues, String)> = BTreeMap::new();

    // Layer 1: Built-in catalog.
    if let Some((pat, spec, kind)) = catalog.lookup(input.model, input.api_model, input.source) {
        out.matched_pattern = Some(pat.to_string());
        out.match_kind = Some(kind.as_str().to_string());
        apply_spec_base(
            &mut out,
            spec,
            &format!("catalog:{pat}"),
            &mut by_task_merged,
            &mut by_posture_merged,
        );
    }

    // Layer 2: User posture (applied before user explicit overrides so explicit
    // user overrides in config.model_profiles and models.<name>.profile win).
    let posture_key = input.posture.as_str();
    if let Some((vals, src)) = by_posture_merged.get(posture_key) {
        out.params.merge_from(vals, src, &mut out.sources);
    } else if input.posture != ProfilePosture::Balanced {
        apply_generic_posture_fallback(&mut out, input.posture);
    }

    // Layer 3: User top-level `config.model_profiles`.
    if let Some((pat, spec, kind)) = lookup_in_map(
        input.user_profiles,
        input.model,
        input.api_model,
        input.source,
    ) {
        if out.matched_pattern.is_none() || kind == MatchKind::Exact {
            out.matched_pattern = Some(pat.to_string());
            out.match_kind = Some(format!("user:{}", kind.as_str()));
        }
        let mut user_postures = BTreeMap::new();
        apply_spec_base(
            &mut out,
            spec,
            &format!("config.model_profiles:{pat}"),
            &mut by_task_merged,
            &mut user_postures,
        );
        if let Some((vals, src)) = user_postures.get(posture_key) {
            out.params.merge_from(vals, src, &mut out.sources);
        }
    }

    // Layer 4: Inline `models.<name>.profile`.
    if let Some(inline) = input.model_inline {
        if out.matched_pattern.is_none() {
            out.matched_pattern = Some(input.model.to_string());
            out.match_kind = Some("model_inline".to_string());
        }
        let mut inline_postures = BTreeMap::new();
        apply_spec_base(
            &mut out,
            inline,
            &format!("models.{}.profile", input.model),
            &mut by_task_merged,
            &mut inline_postures,
        );
        if let Some((vals, src)) = inline_postures.get(posture_key) {
            out.params.merge_from(vals, src, &mut out.sources);
        }
    }

    // Layer 5: Task variant (`by_task.<task>`).
    if let Some(ref task_key) = out.task {
        if let Some((vals, src)) = by_task_merged.get(task_key) {
            out.params.merge_from(vals, src, &mut out.sources);
        }
    }

    // Explicit per-request policy override wins last.
    if let Some(policy) = input.policy_override {
        out.policy = policy;
        out.sources
            .insert("policy".to_string(), "request_header".to_string());
    }

    out
}

/// Resolve a profile using a live `Config` and optional `state_dir`.
pub fn resolve_for_config(
    cfg: &Config,
    state_dir: Option<&Path>,
    model: &str,
    task: Option<&str>,
    posture_override: Option<ProfilePosture>,
    policy_override: Option<ProfilePolicy>,
) -> ResolvedProfile {
    let catalog = Catalog::load(state_dir);
    let spec: Option<&ModelSpec> = cfg.models.get(model);
    let configured_posture = cfg
        .profile_posture
        .as_deref()
        .and_then(ProfilePosture::parse)
        .unwrap_or_default();
    resolve_profile(
        &catalog,
        ResolveInput {
            model,
            api_model: spec.and_then(|s| s.api_model.as_deref()),
            source: spec.and_then(|s| s.source.as_deref()),
            task,
            posture: posture_override.unwrap_or(configured_posture),
            policy_override,
            user_profiles: &cfg.model_profiles,
            model_inline: spec.and_then(|s| s.profile.as_ref()),
        },
    )
}

/// Resolve effective `(input_usd_per_1m, output_usd_per_1m, cached_input_usd_per_1m)`
/// for a cloud model name, falling back to the global gateway baseline rates.
pub fn resolve_pricing(
    cfg: &Config,
    state_dir: Option<&Path>,
    model: Option<&str>,
    fallback_in: f64,
    fallback_out: f64,
) -> (f64, f64, f64) {
    let Some(name) = model.map(str::trim).filter(|s| !s.is_empty()) else {
        return (fallback_in, fallback_out, fallback_in * 0.1);
    };
    let mut resolved = resolve_for_config(cfg, state_dir, name, None, None, None);
    if resolved.pricing.input_usd_per_1m.is_none() || resolved.pricing.output_usd_per_1m.is_none() {
        if let Some(bundle) = state_dir.and_then(super::model_intel::load_verified_model_intel) {
            let spec = cfg.models.get(name);
            if let Some(intel) = super::model_intel::lookup_model_intel(
                &bundle,
                name,
                spec.and_then(|s| s.api_model.as_deref()),
                spec.and_then(|s| s.source.as_deref()),
            ) {
                if resolved.pricing.input_usd_per_1m.is_none() {
                    resolved.pricing.input_usd_per_1m = intel
                        .prompt_price_per_mtok
                        .filter(|v| v.is_finite() && *v > 0.0);
                }
                if resolved.pricing.output_usd_per_1m.is_none() {
                    resolved.pricing.output_usd_per_1m = intel
                        .completion_price_per_mtok
                        .filter(|v| v.is_finite() && *v > 0.0);
                }
            }
        }
    }
    resolved.pricing.resolved_rates(fallback_in, fallback_out)
}

/// Build a compact advisory hint for `strategy::PlanStep` and `locaility_plan`.
pub fn plan_hint_for_model(
    cfg: &Config,
    state_dir: Option<&Path>,
    model: &str,
    task: Option<&str>,
) -> ProfilePlanHint {
    let resolved = resolve_for_config(cfg, state_dir, model, task, None, None);
    ProfilePlanHint {
        matched_pattern: resolved.matched_pattern.clone(),
        posture: resolved.posture.as_str().to_string(),
        policy: resolved.policy.as_str().to_string(),
        max_tokens: resolved.params.max_tokens,
        temperature: resolved.params.temperature,
        reasoning_effort: resolved.params.reasoning_effort.clone(),
        max_rounds: resolved.effective_max_rounds(cfg.gateway.task_fix_round_cap),
        thinking_model: resolved.thinking_model,
        avoid_tasks: resolved.avoid_tasks,
        notes: resolved.notes,
    }
}
