// crates/locaility-domain/src/scorecard/facet_coalesce.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Arm-suffix resolution and prior-deduplicated Beta pooling across bare
//! `<base_fp>` and arm-suffixed `<base_fp>:<mode>[:<runtime>]` `FacetScorecard` rows.

use std::collections::BTreeMap;

use crate::config::{Config, ExecutionMode};
use crate::runtime::engines::canonical_runtime;
use crate::scorecard::facet_store::{FacetScorecard, FacetScorecardKey};
use crate::scorecard::{DEFAULT_PRIOR_STRENGTH, MIN_POSTERIOR_PARAM};
use crate::selector::Tier;

#[derive(Debug, Clone, PartialEq)]
pub struct CoalescedFacetCard {
    pub card: FacetScorecard,
    pub base_fingerprint: String,
    pub execution_mode: String,
    pub runtime: String,
    pub prior_source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CoalesceGroupKey {
    node_id: String,
    base_fingerprint: String,
    model_id: String,
    facet: String,
    task_tier: Tier,
    execution_mode: String,
    runtime: String,
}

/// Extract the bare `<base_fp>` prefix preceding any `:<mode>[:<runtime>]` arm suffix.
pub fn extract_base_fingerprint(hardware_fingerprint: &str) -> &str {
    hardware_fingerprint
        .split(':')
        .next()
        .unwrap_or(hardware_fingerprint)
        .trim()
}

/// Extract optional `(execution_mode, Option<runtime>)` from `<base_fp>:<mode>[:<runtime>]`.
/// Falls back to splitting on the first `':'` when `base_fp_hint` belongs to a
/// different hardware fingerprint on the same node.
pub fn parse_arm_suffix(
    hardware_fingerprint: &str,
    base_fp_hint: Option<&str>,
) -> Option<(String, Option<String>)> {
    let tail = base_fp_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|bfp| {
            let prefix = format!("{bfp}:");
            hardware_fingerprint.strip_prefix(&prefix)
        })
        .or_else(|| hardware_fingerprint.split_once(':').map(|(_, rest)| rest))?;
    let mut parts = tail.splitn(3, ':');
    let mode_raw = parts.next()?.trim();
    let mode = ExecutionMode::parse(mode_raw)?.as_str().to_string();
    let rt_opt = parts
        .next()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 48
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })
        .map(|rt| {
            canonical_runtime(rt)
                .map(str::to_string)
                .unwrap_or_else(|| rt.to_ascii_lowercase())
        });
    Some((mode, rt_opt))
}

fn looks_like_sd_alias(lower: &str) -> bool {
    if lower.starts_with("sdcpp")
        || lower.starts_with("sdxl")
        || lower.contains("stable-diffusion")
        || lower.starts_with("flux")
    {
        return true;
    }
    matches!(
        lower
            .strip_prefix("sd")
            .and_then(|rest| rest.chars().next()),
        Some('0'..='9' | '-' | '_')
    )
}

/// Infer a specialized media runtime from model alias or facet path when a
/// remote worker reports a model that is not duplicated in coordinator `cfg.models`.
pub fn infer_unconfigured_media_runtime(model_id: &str, facet: &str) -> Option<&'static str> {
    let m = model_id.trim().to_ascii_lowercase();
    let f = facet.trim().to_ascii_lowercase();
    if m.starts_with("piper") || m.starts_with("kokoro") || f == "audio/speech/tts" {
        return Some("piper");
    }
    if m.starts_with("whisper") || f == "audio/speech/stt" {
        return Some("whispercpp");
    }
    if looks_like_sd_alias(&m) || f.starts_with("art-2d/raster") {
        return Some("sdcpp");
    }
    None
}

fn default_node_mode_and_runtime(
    cfg: &Config,
    node_id: &str,
    model_id: &str,
    facet_hint: &str,
    model_media_rt_hint: Option<&str>,
) -> (String, String) {
    let hw_profile = cfg.profile.as_deref().unwrap_or("");
    let spec_opt = cfg.models.get(model_id);
    let explicit_model_dev = spec_opt
        .map(|s| s.device.trim())
        .filter(|d| !d.is_empty() && !d.eq_ignore_ascii_case("any"));
    let node_slot_dev = cfg
        .slots
        .iter()
        .filter(|s| s.node.as_deref().unwrap_or("local") == node_id)
        .map(|s| crate::device::effective_device(s, hw_profile))
        .find(|dev| spec_opt.is_none_or(|sp| crate::device::model_fits_device(&sp.device, dev)))
        .or(explicit_model_dev);
    let (mut cfg_mode, mut cfg_rt) =
        crate::mode_display::model_mode_and_runtime(cfg, model_id, node_slot_dev);
    if !cfg.models.contains_key(model_id) {
        if let Some(inferred_rt) =
            model_media_rt_hint.or_else(|| infer_unconfigured_media_runtime(model_id, facet_hint))
        {
            cfg_rt = inferred_rt.to_string();
        }
    }
    if cfg_rt == "piper"
        && explicit_model_dev.is_none()
        && spec_opt.is_none_or(|sp| sp.execution_mode == ExecutionMode::Auto)
    {
        cfg_mode = "cpu".to_string();
    }
    (cfg_mode, cfg_rt)
}

fn resolve_card_mode_and_runtime_inner(
    cfg: &Config,
    row: &FacetScorecard,
    base_fp_hint: Option<&str>,
    model_media_rt_hint: Option<&str>,
) -> (String, String) {
    let (cfg_mode, cfg_rt) = default_node_mode_and_runtime(
        cfg,
        &row.key.node_id,
        &row.key.model_id,
        &row.key.facet,
        model_media_rt_hint,
    );
    if let Some((arm_mode, arm_rt_opt)) =
        parse_arm_suffix(&row.key.hardware_fingerprint, base_fp_hint)
    {
        return (arm_mode, arm_rt_opt.unwrap_or(cfg_rt));
    }
    (cfg_mode, cfg_rt)
}

fn merge_positive_ewma(v1: f64, r1: u64, v2: f64, r2: u64) -> f64 {
    let p1 = v1.is_finite() && v1 > 0.0;
    let p2 = v2.is_finite() && v2 > 0.0;
    match (p1, p2) {
        (true, true) => {
            let w1 = r1.max(1) as f64;
            let w2 = r2.max(1) as f64;
            (v1 * w1 + v2 * w2) / (w1 + w2)
        }
        (true, false) => v1,
        (false, true) => v2,
        (false, false) => 0.0,
    }
}

fn max_opt_str(a: &Option<String>, b: &Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x >= y { x.clone() } else { y.clone() }),
        (Some(x), None) => Some(x.clone()),
        (None, Some(y)) => Some(y.clone()),
        (None, None) => None,
    }
}

/// Pool rows sharing `(node_id, base_fingerprint, model_id, facet, task_tier, execution_mode, runtime)`
/// without double-counting the shared Beta prior or diluting measured `ewma_wh` with `0.0`.
pub fn coalesce_facet_cards(
    cfg: &Config,
    cards: Vec<(FacetScorecard, &str)>,
    base_fps: &BTreeMap<String, String>,
) -> Vec<CoalescedFacetCard> {
    let strength = if cfg.router.prior_strength.is_finite() && cfg.router.prior_strength >= 1.0 {
        cfg.router.prior_strength.min(50.0)
    } else {
        DEFAULT_PRIOR_STRENGTH
    };
    let prior_half = (0.5 * strength).max(MIN_POSTERIOR_PARAM);
    let max_samples = if cfg.router.max_effective_samples.is_finite()
        && cfg.router.max_effective_samples >= 10.0
    {
        cfg.router.max_effective_samples
    } else {
        100.0
    };

    // Pre-infer a consistent media runtime across all lineage rows of each unconfigured (node, model).
    let mut unconfigured_media_rt: BTreeMap<(String, String), &'static str> = BTreeMap::new();
    for (c, _) in &cards {
        if !cfg.models.contains_key(&c.key.model_id) {
            if let Some(rt) = infer_unconfigured_media_runtime(&c.key.model_id, &c.key.facet) {
                unconfigured_media_rt
                    .entry((c.key.node_id.clone(), c.key.model_id.clone()))
                    .or_insert(rt);
            }
        }
    }

    let mut grouped: BTreeMap<CoalesceGroupKey, CoalescedFacetCard> = BTreeMap::new();
    for (mut card, raw_source) in cards {
        let row_base_fp = extract_base_fingerprint(&card.key.hardware_fingerprint).to_string();
        let base_hint = base_fps
            .get(&card.key.node_id)
            .map(String::as_str)
            .filter(|bfp| *bfp == row_base_fp)
            .or(Some(row_base_fp.as_str()));
        let media_hint = unconfigured_media_rt
            .get(&(card.key.node_id.clone(), card.key.model_id.clone()))
            .copied();
        let (execution_mode, runtime) =
            resolve_card_mode_and_runtime_inner(cfg, &card, base_hint, media_hint);
        let source = if raw_source == "worker_heartbeat" {
            "worker_heartbeat".to_string()
        } else if card.total_runs > 0 {
            "empirical".to_string()
        } else {
            "community_prior".to_string()
        };
        if !row_base_fp.is_empty() {
            let (def_mode, def_rt) = default_node_mode_and_runtime(
                cfg,
                &card.key.node_id,
                &card.key.model_id,
                &card.key.facet,
                media_hint,
            );
            if execution_mode == def_mode && runtime == def_rt {
                card.key = FacetScorecardKey::new(
                    &card.key.node_id,
                    &row_base_fp,
                    &card.key.model_id,
                    &card.key.facet,
                    card.key.task_tier,
                );
            }
        }
        let gkey = CoalesceGroupKey {
            node_id: card.key.node_id.clone(),
            base_fingerprint: row_base_fp.clone(),
            model_id: card.key.model_id.clone(),
            facet: card.key.facet.clone(),
            task_tier: card.key.task_tier,
            execution_mode: execution_mode.clone(),
            runtime: runtime.clone(),
        };

        match grouped.get_mut(&gkey) {
            None => {
                grouped.insert(
                    gkey,
                    CoalescedFacetCard {
                        card,
                        base_fingerprint: row_base_fp,
                        execution_mode,
                        runtime,
                        prior_source: source,
                    },
                );
            }
            Some(existing) => {
                let a = &existing.card;
                let b = &card;
                if a.total_runs > 0 && b.total_runs == 0 {
                    continue;
                }
                if a.total_runs == 0 && b.total_runs > 0 {
                    *existing = CoalescedFacetCard {
                        card,
                        base_fingerprint: row_base_fp,
                        execution_mode,
                        runtime,
                        prior_source: source,
                    };
                    continue;
                }
                if a.total_runs == 0 && b.total_runs == 0 {
                    if (b.alpha + b.beta) > (a.alpha + a.beta) {
                        existing.card = card;
                        existing.prior_source = source;
                    }
                    continue;
                }
                let mut alpha = (a.alpha + b.alpha - prior_half).max(MIN_POSTERIOR_PARAM);
                let mut beta = (a.beta + b.beta - prior_half).max(MIN_POSTERIOR_PARAM);
                if alpha + beta > max_samples {
                    let scale = max_samples / (alpha + beta);
                    alpha = (alpha * scale).max(MIN_POSTERIOR_PARAM);
                    beta = (beta * scale).max(MIN_POSTERIOR_PARAM);
                }
                let lat = merge_positive_ewma(
                    a.ewma_latency_ms,
                    a.total_runs,
                    b.ewma_latency_ms,
                    b.total_runs,
                );
                let tok =
                    merge_positive_ewma(a.ewma_tok_s, a.total_runs, b.ewma_tok_s, b.total_runs);
                let wh = merge_positive_ewma(a.ewma_wh, a.total_runs, b.ewma_wh, b.total_runs);
                let total_runs = a.total_runs.saturating_add(b.total_runs);
                let escalations = a.escalations.saturating_add(b.escalations);
                let last_used_at = max_opt_str(&a.last_used_at, &b.last_used_at);
                let updated_at = if a.updated_at >= b.updated_at {
                    a.updated_at.clone()
                } else {
                    b.updated_at.clone()
                };
                existing.card.alpha = alpha;
                existing.card.beta = beta;
                existing.card.ewma_latency_ms = lat;
                existing.card.ewma_tok_s = tok;
                existing.card.ewma_wh = wh;
                existing.card.total_runs = total_runs;
                existing.card.escalations = escalations;
                existing.card.last_used_at = last_used_at;
                existing.card.updated_at = updated_at;
                if existing.prior_source == "worker_heartbeat" && source != "worker_heartbeat" {
                    existing.prior_source = source;
                }
            }
        }
    }

    grouped.into_values().collect()
}
