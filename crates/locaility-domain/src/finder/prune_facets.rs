// crates/locaility-domain/src/finder/prune_facets.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Specialty `facet_scorecards` protection, media runtime metrics, and leaf-facet
//! domination evaluation for `llm-find prune`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use crate::config::{Config, ModelSpec};
use crate::facets::harvest::harvest_from_model_spec;
use crate::facets::FacetPath;
use crate::finder::prune_scorecard::{
    ModelPruneEval, DOMINATION_PASS_MARGIN, FAIL_POSTERIOR_THRESHOLD, MAX_LEADER_ESCALATION,
    MIN_DOMINATION_RUNS, PARETO_MEM_FOOTPRINT_RATIO, PARETO_MIN_POSTERIOR, PARETO_SPEED_RATIO,
};
use crate::scorecard::facet_coalesce::{coalesce_facet_cards, CoalescedFacetCard};
use crate::scorecard::facet_store::{list_for_node_base_fingerprint, FacetScorecard};
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::open_readonly;

pub const MIN_FACET_LEADER_RUNS: u64 = 3;
pub const MIN_SPECIALIST_FACET_POSTERIOR: f64 = 0.70;
pub const MIN_MEDIA_FACET_POSTERIOR: f64 = 0.50;

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn fmt_facet_metrics(card: &FacetScorecard) -> String {
    let pass_pct = card.posterior_mean() * 100.0;
    let esc_pct = card.escalation_rate() * 100.0;
    if card.ewma_wh > 0.0 {
        format!(
            "pass {pass_pct:.0}%, esc {esc_pct:.0}%, {:.3} Wh",
            card.ewma_wh
        )
    } else {
        format!("pass {pass_pct:.0}%, esc {esc_pct:.0}%, 0.000 Wh")
    }
}

/// Infer a canonical media capability tag for minimally configured dedicated media
/// models (`{"runtime": "piper" | "whispercpp" | "sdcpp"}` or non-text `modalities`)
/// when `capabilities` and `roles` are both omitted in `config.json`.
pub fn inferred_media_capability_tag(m: &Value) -> Option<String> {
    if let Some(rt) = m.get("runtime").and_then(Value::as_str) {
        match rt.trim().to_ascii_lowercase().as_str() {
            "piper" => return Some("audio/speech/tts".to_string()),
            "whispercpp" | "whisper.cpp" | "whisper" => {
                return Some("audio/speech/stt".to_string())
            }
            "sdcpp" | "stable-diffusion.cpp" => {
                return Some("art-2d/raster/illustration".to_string())
            }
            _ => {}
        }
    }
    if let Some(mods) = m.get("modalities").and_then(Value::as_array) {
        for mv in mods.iter().filter_map(Value::as_str) {
            match mv.trim().to_ascii_lowercase().as_str() {
                "audio_out" => return Some("audio/speech/tts".to_string()),
                "audio_in" => return Some("audio/speech/stt".to_string()),
                "image_out" => return Some("art-2d/raster/illustration".to_string()),
                "video_out" => return Some("video/synthesis/generation".to_string()),
                _ => {}
            }
        }
    }
    None
}

/// Normalize CLI/config media capability synonyms (`"tts"`, `"text-to-speech"`,
/// `"stt"`, `"speech-to-text"`, `"image-gen"`, `"image-generation"`) to canonical
/// leaf facet paths, falling back to `inferred_media_capability_tag` when neither
/// `capabilities` nor `roles` was specified.
pub fn normalize_prune_capability_tags(m: &Value, raw_tags: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for tag in raw_tags {
        let canon = match tag.trim().to_ascii_lowercase().as_str() {
            "tts" | "text-to-speech" | "audio-tts" => "audio/speech/tts".to_string(),
            "stt" | "speech-to-text" | "audio-stt" => "audio/speech/stt".to_string(),
            "image-gen" | "image-generation" | "text-to-image" => {
                "art-2d/raster/illustration".to_string()
            }
            _ => tag,
        };
        if !out.contains(&canon) {
            out.push(canon);
        }
    }
    if out.is_empty() {
        if let Some(inferred) = inferred_media_capability_tag(m) {
            out.push(inferred);
        }
    }
    out
}

fn is_dedicated_media_spec(spec: Option<&ModelSpec>) -> bool {
    let Some(rt) = spec.and_then(|s| s.runtime.as_deref()) else {
        return false;
    };
    matches!(
        rt.trim().to_ascii_lowercase().as_str(),
        "piper" | "whispercpp" | "whisper.cpp" | "whisper" | "sdcpp" | "stable-diffusion.cpp"
    )
}

fn model_footprint_gib(spec: Option<&ModelSpec>) -> f64 {
    let Some(s) = spec else {
        return 0.0;
    };
    if s.memory_gib.is_finite() && s.memory_gib > 0.0 {
        return s.memory_gib;
    }
    if let Some(sz) = s.size_gib.filter(|v| v.is_finite() && *v > 0.0) {
        return sz;
    }
    crate::runtime::probe_cached_model_size_gib(s).unwrap_or(0.0)
}

fn non_text_modalities(name: &str, spec: Option<&ModelSpec>) -> BTreeSet<String> {
    let default_spec = ModelSpec::default();
    let harvested = harvest_from_model_spec(name, spec.unwrap_or(&default_spec));
    let mut mods: BTreeSet<String> = harvested
        .modalities
        .into_iter()
        .filter(|m| m != "text" && m != "tool_calling")
        .collect();
    if let Some(rt) = spec.and_then(|s| s.runtime.as_deref()) {
        match rt.trim().to_ascii_lowercase().as_str() {
            "piper" => {
                mods.insert("audio_out".to_string());
            }
            "whispercpp" | "whisper.cpp" | "whisper" => {
                mods.insert("audio_in".to_string());
            }
            "sdcpp" | "stable-diffusion.cpp" => {
                mods.insert("image_out".to_string());
            }
            _ => {}
        }
    }
    mods
}

fn peer_covers_roles_and_modalities(
    peer_roles: &[String],
    target_roles: &[String],
    peer_mods: &BTreeSet<String>,
    target_mods: &BTreeSet<String>,
) -> bool {
    let roles_ok = target_roles.is_empty()
        || target_roles
            .iter()
            .all(|r| peer_roles.iter().any(|p| p.eq_ignore_ascii_case(r)));
    let mods_ok = target_mods.iter().all(|m| peer_mods.contains(m));
    roles_ok && mods_ok
}

/// Load empirical `facet_scorecards` across active local and configured remote nodes
/// (matching both bare `<base_fp>` and arm-suffixed `<base_fp>:<mode>[:<runtime>]` rows).
pub fn load_local_facet_scorecards_for_prune(
    state_dir: &Path,
    cfg_val: &Value,
) -> Vec<FacetScorecard> {
    let Ok(Some(conn)) = open_readonly(state_dir) else {
        return Vec::new();
    };
    let mut parsed = Config::from_value(cfg_val).unwrap_or_default();
    parsed.source_path = Some(state_dir.join("config.json"));
    let local_fp = local_hardware_fingerprint(&parsed, &[]);
    let mut all_cards =
        list_for_node_base_fingerprint(&conn, "local", &local_fp).unwrap_or_default();
    if all_cards.is_empty() {
        all_cards = list_for_node_base_fingerprint(&conn, "local", "").unwrap_or_default();
    }
    let mut remote_nodes: BTreeSet<String> = parsed
        .nodes
        .iter()
        .filter(|(_, n)| n.enabled)
        .map(|(k, _)| k.clone())
        .collect();
    for s in &parsed.slots {
        if let Some(n) = s.node.as_deref().map(str::trim) {
            if !n.is_empty() && n != "local" {
                remote_nodes.insert(n.to_string());
            }
        }
    }
    for rnode in remote_nodes {
        if let Ok(remote_rows) = list_for_node_base_fingerprint(&conn, &rnode, "") {
            all_cards.extend(remote_rows);
        }
    }
    all_cards
}

/// Enrich `evals` (produced from `model_scorecards`) with leaf specialty
/// `facet_scorecards`: protects `depth >= 2` specialty/media leaders, populates
/// empirical metrics for dedicated media & facet-only models, and flags dominated
/// second/third media or specialty challengers.
pub fn merge_facet_prune_evals(
    cfg: Option<&Config>,
    models: &[(String, Vec<String>)],
    facet_scorecards: &[FacetScorecard],
    models_with_base_cards: &BTreeSet<String>,
    models_with_mature_base_tiers: &BTreeSet<String>,
    evals: &mut BTreeMap<String, ModelPruneEval>,
) {
    if facet_scorecards.is_empty() {
        return;
    }
    let default_cfg = Config::default();
    let cfg_ref = cfg.unwrap_or(&default_cfg);
    let configured: BTreeSet<&str> = models.iter().map(|(n, _)| n.as_str()).collect();
    let roles_by_model: BTreeMap<&str, &[String]> = models
        .iter()
        .map(|(n, r)| (n.as_str(), r.as_slice()))
        .collect();
    let mods_by_model: BTreeMap<&str, BTreeSet<String>> = models
        .iter()
        .map(|(n, _)| {
            let spec = cfg.and_then(|c| c.models.get(n));
            (n.as_str(), non_text_modalities(n, spec))
        })
        .collect();

    let raw_tagged: Vec<(FacetScorecard, &str)> = facet_scorecards
        .iter()
        .filter(|c| {
            configured.contains(c.key.model_id.as_str())
                && c.total_runs > 0
                && c.alpha.is_finite()
                && c.beta.is_finite()
                && c.alpha > 0.0
                && c.beta > 0.0
                && FacetPath::parse(&c.key.facet).is_some_and(|fp| fp.as_str() != "general")
        })
        .cloned()
        .map(|c| (c, "empirical"))
        .collect();
    if raw_tagged.is_empty() {
        return;
    }

    let mut base_fps = BTreeMap::new();
    for (c, _) in &raw_tagged {
        let base = c
            .key
            .hardware_fingerprint
            .split(':')
            .next()
            .unwrap_or(&c.key.hardware_fingerprint);
        if !base.is_empty() {
            base_fps
                .entry(c.key.node_id.clone())
                .or_insert_with(|| base.to_string());
        }
    }
    let coalesced = coalesce_facet_cards(cfg_ref, raw_tagged, &base_fps);

    // Filter out lineage ancestor roll-ups per `(node_id, base_fp, model_id, execution_mode, runtime)`.
    let leaf_cards: Vec<&CoalescedFacetCard> = coalesced
        .iter()
        .filter(|c| {
            let Some(fp) = FacetPath::parse(&c.card.key.facet) else {
                return false;
            };
            if fp.depth() < 2 {
                return false;
            }
            let prefix = format!("{}/", c.card.key.facet);
            !coalesced.iter().any(|other| {
                other.card.key.node_id == c.card.key.node_id
                    && other.base_fingerprint == c.base_fingerprint
                    && other.card.key.model_id == c.card.key.model_id
                    && other.execution_mode == c.execution_mode
                    && other.runtime == c.runtime
                    && other.card.total_runs > 0
                    && other.card.key.facet.starts_with(&prefix)
            })
        })
        .collect();
    if leaf_cards.is_empty() {
        return;
    }

    // Group leaf specialty cards by `(node_id, base_fp, execution_mode, runtime, facet)`.
    type ArmFacetKey<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str);
    let mut by_arm_facet: BTreeMap<ArmFacetKey<'_>, Vec<&CoalescedFacetCard>> = BTreeMap::new();
    for c in &leaf_cards {
        by_arm_facet
            .entry((
                c.card.key.node_id.as_str(),
                c.base_fingerprint.as_str(),
                c.execution_mode.as_str(),
                c.runtime.as_str(),
                c.card.key.facet.as_str(),
            ))
            .or_default()
            .push(*c);
    }

    // Step 1: Protect #1 empirical leader per `(node_id, base_fp, mode, runtime, leaf_facet)`.
    let mut facet_leaders: BTreeMap<ArmFacetKey<'_>, &CoalescedFacetCard> = BTreeMap::new();
    for (gkey @ (node, _, _, _, facet), group) in &by_arm_facet {
        let leader_opt = group
            .iter()
            .copied()
            .filter(|c| {
                if c.card.total_runs < MIN_FACET_LEADER_RUNS
                    || c.card.escalation_rate() >= MAX_LEADER_ESCALATION
                {
                    return false;
                }
                let spec = cfg.and_then(|cf| cf.models.get(&c.card.key.model_id));
                let min_post = if is_dedicated_media_spec(spec)
                    || !models_with_base_cards.contains(&c.card.key.model_id)
                {
                    MIN_MEDIA_FACET_POSTERIOR
                } else {
                    MIN_SPECIALIST_FACET_POSTERIOR
                };
                c.card.posterior_mean() >= min_post
            })
            .max_by(|a, b| {
                a.card
                    .posterior_mean()
                    .total_cmp(&b.card.posterior_mean())
                    .then_with(|| a.card.total_runs.cmp(&b.card.total_runs))
                    .then_with(|| b.card.key.model_id.cmp(&a.card.key.model_id))
            });
        if let Some(leader) = leader_opt {
            facet_leaders.insert(*gkey, leader);
            if let Some(entry) = evals.get_mut(&leader.card.key.model_id) {
                entry.dominated = false;
                entry.dominated_reason = None;
                if entry.top_tier_kept.is_none() {
                    let node_suffix = if *node == "local" {
                        String::new()
                    } else {
                        format!(" on {node}")
                    };
                    entry.top_tier_kept = Some(format!(
                        "top empirical performer for facet {facet}{node_suffix} ({})",
                        fmt_facet_metrics(&leader.card)
                    ));
                }
            }
        }
    }

    // Step 2: Populate empirical metrics for media / facet-only models lacking base tier metrics.
    let mut sums: BTreeMap<&str, (f64, f64, f64, usize, usize)> = BTreeMap::new();
    for c in &leaf_cards {
        let acc = sums
            .entry(c.card.key.model_id.as_str())
            .or_insert((0.0, 0.0, 0.0, 0, 0));
        acc.0 += c.card.posterior_mean();
        acc.1 = acc.1.max(c.card.escalation_rate());
        if c.card.ewma_wh > 0.0 {
            acc.2 += c.card.ewma_wh;
            acc.4 += 1;
        }
        acc.3 += 1;
    }
    for (model_id, (pass_sum, esc_max, wh_pos_sum, count, wh_pos_count)) in sums {
        if count == 0 {
            continue;
        }
        if let Some(entry) = evals.get_mut(model_id) {
            if entry.empirical_pass_rate.is_none() {
                let n = count as f64;
                entry.empirical_pass_rate = Some(round3(pass_sum / n));
                entry.escalation_rate = Some(round3(esc_max));
                let wh_avg = if wh_pos_count > 0 {
                    wh_pos_sum / (wh_pos_count as f64)
                } else {
                    0.0
                };
                entry.avg_wh = Some(round3(wh_avg));
            } else if entry.avg_wh.unwrap_or(0.0) <= 0.0 && wh_pos_count > 0 {
                entry.avg_wh = Some(round3(wh_pos_sum / (wh_pos_count as f64)));
            }
        }
    }

    // Step 3: Evaluate leaf-facet domination for media & facet-only challengers.
    for (name, _) in models {
        if models_with_mature_base_tiers.contains(name) {
            continue;
        }
        if evals
            .get(name)
            .is_some_and(|e| e.top_tier_kept.is_some() || e.dominated)
        {
            continue;
        }
        let mature_cards: Vec<&CoalescedFacetCard> = leaf_cards
            .iter()
            .copied()
            .filter(|c| c.card.key.model_id == *name && c.card.total_runs >= MIN_DOMINATION_RUNS)
            .collect();
        if mature_cards.is_empty() {
            continue;
        }
        let my_roles = roles_by_model.get(name.as_str()).copied().unwrap_or(&[]);
        let empty_mods = BTreeSet::new();
        let my_mods = mods_by_model.get(name.as_str()).unwrap_or(&empty_mods);
        let my_mem = model_footprint_gib(cfg.and_then(|c| c.models.get(name)));

        let mut first_reason: Option<String> = None;
        let mut all_dominated = true;
        for c in mature_cards {
            let gkey = (
                c.card.key.node_id.as_str(),
                c.base_fingerprint.as_str(),
                c.execution_mode.as_str(),
                c.runtime.as_str(),
                c.card.key.facet.as_str(),
            );
            if facet_leaders
                .get(&gkey)
                .is_some_and(|l| l.card.key.model_id == c.card.key.model_id)
            {
                all_dominated = false;
                break;
            }
            let esc = c.card.escalation_rate();
            let mean = c.card.posterior_mean();
            let facet = c.card.key.facet.as_str();
            let mut card_reason: Option<String> = if esc >= MAX_LEADER_ESCALATION {
                Some(format!(
                    "high cloud escalation on facet {facet} ({}, {} runs)",
                    fmt_facet_metrics(&c.card),
                    c.card.total_runs
                ))
            } else if mean < FAIL_POSTERIOR_THRESHOLD {
                Some(format!(
                    "low empirical pass posterior on facet {facet} ({}, {} runs)",
                    fmt_facet_metrics(&c.card),
                    c.card.total_runs
                ))
            } else {
                None
            };

            if card_reason.is_none() {
                if let Some(group) = by_arm_facet.get(&gkey) {
                    for peer in group {
                        if peer.card.key.model_id == c.card.key.model_id
                            || peer.card.total_runs < MIN_DOMINATION_RUNS
                        {
                            continue;
                        }
                        if peer.card.posterior_mean() < mean + DOMINATION_PASS_MARGIN
                            || peer.card.escalation_rate() > esc
                        {
                            continue;
                        }
                        if c.card.ewma_wh > 0.0 && peer.card.ewma_wh > c.card.ewma_wh * 1.15 {
                            continue;
                        }
                        if mean >= PARETO_MIN_POSTERIOR {
                            if c.card.ewma_tok_s > 0.0
                                && peer.card.ewma_tok_s > 0.0
                                && c.card.ewma_tok_s >= peer.card.ewma_tok_s * PARETO_SPEED_RATIO
                            {
                                continue;
                            }
                            let peer_mem = model_footprint_gib(
                                cfg.and_then(|cf| cf.models.get(&peer.card.key.model_id)),
                            );
                            if my_mem > 0.0
                                && peer_mem > 0.0
                                && my_mem <= peer_mem * PARETO_MEM_FOOTPRINT_RATIO
                            {
                                continue;
                            }
                        }
                        let peer_roles = roles_by_model
                            .get(peer.card.key.model_id.as_str())
                            .copied()
                            .unwrap_or(&[]);
                        let peer_mods = mods_by_model
                            .get(peer.card.key.model_id.as_str())
                            .unwrap_or(&empty_mods);
                        if !peer_covers_roles_and_modalities(
                            peer_roles, my_roles, peer_mods, my_mods,
                        ) {
                            continue;
                        }
                        card_reason = Some(format!(
                            "dominated by {} on facet {facet} ({}; peer pass {:.0}%, esc {:.0}%)",
                            peer.card.key.model_id,
                            fmt_facet_metrics(&c.card),
                            peer.card.posterior_mean() * 100.0,
                            peer.card.escalation_rate() * 100.0
                        ));
                        break;
                    }
                }
            }

            match card_reason {
                Some(r) => {
                    if first_reason.is_none() {
                        first_reason = Some(r);
                    }
                }
                None => {
                    all_dominated = false;
                    break;
                }
            }
        }

        if all_dominated {
            if let (Some(entry), Some(reason)) = (evals.get_mut(name), first_reason) {
                entry.dominated = true;
                entry.dominated_reason = Some(reason);
            }
        }
    }
}

#[cfg(test)]
#[path = "prune_facets_tests.rs"]
mod tests;
