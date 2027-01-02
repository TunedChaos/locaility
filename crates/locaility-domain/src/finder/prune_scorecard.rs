// crates/locaility-domain/src/finder/prune_scorecard.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Scorecard-aware protection and dominated/high-escalation ranking for `llm-find prune`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use crate::config::{Config, ModelSpec};
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::{list_for_node_fingerprint, open_readonly};
use crate::scorecard::ModelScorecard;
use crate::selector::{infer_tier, Tier};

pub const MIN_LEADER_POSTERIOR: f64 = 0.50;
pub const MAX_LEADER_ESCALATION: f64 = 0.50;
pub const FAIL_POSTERIOR_THRESHOLD: f64 = 0.40;
pub const DOMINATION_PASS_MARGIN: f64 = 0.10;
pub const MIN_DOMINATION_RUNS: u64 = 5;
pub const PARETO_MIN_POSTERIOR: f64 = 0.70;
pub const PARETO_SPEED_RATIO: f64 = 1.20;
pub const PARETO_MEM_FOOTPRINT_RATIO: f64 = 0.75;

/// Empirical scorecard evaluation for one configured model during `llm-find prune`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelPruneEval {
    pub top_tier_kept: Option<String>,
    pub dominated_reason: Option<String>,
    pub empirical_pass_rate: Option<f64>,
    pub escalation_rate: Option<f64>,
    pub avg_wh: Option<f64>,
    pub dominated: bool,
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn fmt_metrics(card: &ModelScorecard) -> String {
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

fn eligible_leader(card: &ModelScorecard) -> bool {
    (card.is_seeded || card.total_runs > 0)
        && card.posterior_mean() >= MIN_LEADER_POSTERIOR
        && card.escalation_rate() < MAX_LEADER_ESCALATION
}

fn pick_tier_leader<'a>(cards: &[&'a ModelScorecard]) -> Option<&'a ModelScorecard> {
    cards
        .iter()
        .copied()
        .filter(|c| eligible_leader(c))
        .max_by(|a, b| {
            a.posterior_mean()
                .total_cmp(&b.posterior_mean())
                .then_with(|| b.total_runs.cmp(&a.total_runs))
                .then_with(|| b.key.model_id.cmp(&a.key.model_id))
        })
}

fn mature_for_domination(card: &ModelScorecard) -> bool {
    card.total_runs >= MIN_DOMINATION_RUNS || (card.is_seeded && card.total_runs >= 3)
}

fn peer_covers_roles(peer_roles: &[String], target_roles: &[String]) -> bool {
    if target_roles.is_empty() {
        return true;
    }
    target_roles
        .iter()
        .all(|r| peer_roles.iter().any(|p| p.eq_ignore_ascii_case(r)))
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

fn role_to_target_tier(role: &str) -> Option<Tier> {
    match role.trim().to_ascii_lowercase().as_str() {
        "triage" | "small" | "fast" => Some(Tier::Small),
        "writing" | "medium" | "prose" | "general" | "summarize" => Some(Tier::Medium),
        "code" | "coding" | "reasoning" | "critique" | "large" | "vision" => Some(Tier::Large),
        _ => None,
    }
}

/// Resolve the set of native task tiers a model is expected to serve.
/// When explicit `roles` or `spec.tier` are present they bound evaluation so
/// out-of-tier cross-benchmarks (such as a `small` triage model tested on `large`
/// code prompts) do not falsely trigger domination or radar alerts.
pub fn target_tiers_for_model(
    name: &str,
    spec: Option<&ModelSpec>,
    fallback_roles: &[String],
) -> BTreeSet<Tier> {
    let mut tiers = BTreeSet::new();
    if let Some(explicit) = spec.and_then(|s| s.tier.as_deref()).and_then(Tier::parse) {
        tiers.insert(explicit);
    }
    let primary_roles: &[String] = match spec {
        Some(s) if !s.roles.is_empty() => &s.roles,
        Some(s) if s.tier.is_none() && !s.capabilities.is_empty() => &s.capabilities,
        _ if spec.and_then(|s| s.tier.as_ref()).is_none() => fallback_roles,
        _ => &[],
    };
    for r in primary_roles {
        if let Some(t) = role_to_target_tier(r) {
            tiers.insert(t);
        }
    }
    if tiers.is_empty() {
        let foot = model_footprint_gib(spec);
        if foot >= 15.0 {
            tiers.insert(Tier::Large);
        } else if let Some(s) = spec {
            tiers.insert(infer_tier(name, s));
        } else {
            tiers.extend([Tier::Small, Tier::Medium, Tier::Large]);
        }
    }
    tiers
}

fn check_domination(
    card: &ModelScorecard,
    leader: Option<&ModelScorecard>,
    tier_cards: &[&ModelScorecard],
    roles_by_model: &BTreeMap<String, Vec<String>>,
    cfg: Option<&Config>,
) -> Option<String> {
    if leader.is_some_and(|l| l.key.model_id == card.key.model_id) {
        return None;
    }
    if !mature_for_domination(card) {
        return None;
    }
    let esc = card.escalation_rate();
    let mean = card.posterior_mean();
    if esc >= MAX_LEADER_ESCALATION {
        return Some(format!(
            "high cloud escalation on {} tier ({}, {} runs)",
            card.key.task_tier.as_str(),
            fmt_metrics(card),
            card.total_runs
        ));
    }
    if mean < FAIL_POSTERIOR_THRESHOLD {
        return Some(format!(
            "low empirical pass posterior on {} tier ({}, {} runs)",
            card.key.task_tier.as_str(),
            fmt_metrics(card),
            card.total_runs
        ));
    }
    let my_roles = roles_by_model
        .get(&card.key.model_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let my_mem = model_footprint_gib(cfg.and_then(|c| c.models.get(&card.key.model_id)));

    for peer in tier_cards {
        if peer.key.model_id == card.key.model_id || !mature_for_domination(peer) {
            continue;
        }
        // Compare within the same node/arm unless only one node is represented.
        if peer.key.node_id != card.key.node_id {
            continue;
        }
        if peer.posterior_mean() < mean + DOMINATION_PASS_MARGIN {
            continue;
        }
        if peer.escalation_rate() > esc {
            continue;
        }
        // Do not call a low-energy helper dominated by a high-wattage model.
        if card.ewma_wh > 0.0 && peer.ewma_wh > card.ewma_wh * 1.15 {
            continue;
        }
        // Pareto guard: preserve competent (>= 70%) specialists that are >= 1.20x
        // faster in throughput or <= 0.75x the memory footprint of the peer.
        if mean >= PARETO_MIN_POSTERIOR {
            if card.ewma_tok_s > 0.0
                && peer.ewma_tok_s > 0.0
                && card.ewma_tok_s >= peer.ewma_tok_s * PARETO_SPEED_RATIO
            {
                continue;
            }
            let peer_mem = model_footprint_gib(cfg.and_then(|c| c.models.get(&peer.key.model_id)));
            if my_mem > 0.0 && peer_mem > 0.0 && my_mem <= peer_mem * PARETO_MEM_FOOTPRINT_RATIO {
                continue;
            }
        }
        let peer_roles = roles_by_model
            .get(&peer.key.model_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if !peer_covers_roles(peer_roles, my_roles) {
            continue;
        }
        return Some(format!(
            "dominated by {} on {} tier ({}; peer pass {:.0}%, esc {:.0}%)",
            peer.key.model_id,
            card.key.task_tier.as_str(),
            fmt_metrics(card),
            peer.posterior_mean() * 100.0,
            peer.escalation_rate() * 100.0
        ));
    }
    None
}

/// Evaluate configured `models` (`(name, roles)`) against empirical `scorecards`.
#[cfg(test)]
pub fn evaluate_prune_scorecards(
    models: &[(String, Vec<String>)],
    scorecards: &[ModelScorecard],
) -> BTreeMap<String, ModelPruneEval> {
    evaluate_prune_scorecards_with_specs(None, models, scorecards)
}

/// Evaluate configured `models` against local and remote empirical `scorecards`
/// using optional `Config` model specs for native-tier and Pareto footprint awareness.
#[cfg(test)]
pub fn evaluate_prune_scorecards_with_specs(
    cfg: Option<&Config>,
    models: &[(String, Vec<String>)],
    scorecards: &[ModelScorecard],
) -> BTreeMap<String, ModelPruneEval> {
    evaluate_prune_scorecards_and_facets(cfg, models, scorecards, &[])
}

/// Evaluate configured `models` against both tier `model_scorecards` and leaf
/// specialty `facet_scorecards`.
pub fn evaluate_prune_scorecards_and_facets(
    cfg: Option<&Config>,
    models: &[(String, Vec<String>)],
    scorecards: &[ModelScorecard],
    facet_scorecards: &[crate::scorecard::facet_store::FacetScorecard],
) -> BTreeMap<String, ModelPruneEval> {
    let mut out: BTreeMap<String, ModelPruneEval> = BTreeMap::new();
    let mut roles_by_model: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut targets_by_model: BTreeMap<String, BTreeSet<Tier>> = BTreeMap::new();
    let mut configured: BTreeSet<&str> = BTreeSet::new();
    for (name, roles) in models {
        out.insert(name.clone(), ModelPruneEval::default());
        roles_by_model.insert(name.clone(), roles.clone());
        let spec = cfg.and_then(|c| c.models.get(name));
        targets_by_model.insert(name.clone(), target_tiers_for_model(name, spec, roles));
        configured.insert(name.as_str());
    }

    let active_cards: Vec<&ModelScorecard> = scorecards
        .iter()
        .filter(|c| configured.contains(c.key.model_id.as_str()) && c.is_valid())
        .collect();
    let models_with_base_cards: BTreeSet<String> = active_cards
        .iter()
        .filter(|c| c.is_seeded || c.total_runs > 0)
        .map(|c| c.key.model_id.clone())
        .collect();
    let models_with_mature_base_tiers: BTreeSet<String> = active_cards
        .iter()
        .filter(|c| {
            mature_for_domination(c)
                && targets_by_model
                    .get(&c.key.model_id)
                    .is_some_and(|ts| ts.contains(&c.key.task_tier))
        })
        .map(|c| c.key.model_id.clone())
        .collect();
    if active_cards.is_empty() {
        crate::finder::prune_facets::merge_facet_prune_evals(
            cfg,
            models,
            facet_scorecards,
            &models_with_base_cards,
            &models_with_mature_base_tiers,
            &mut out,
        );
        return out;
    }

    // Protect #1 empirical leader per `(node_id, arm_fingerprint, task_tier)` when
    // the tier belongs to that model's native target tiers (or when no spec is given).
    let mut by_arm_tier: BTreeMap<(&str, &str, Tier), Vec<&ModelScorecard>> = BTreeMap::new();
    for card in &active_cards {
        by_arm_tier
            .entry((
                card.key.node_id.as_str(),
                card.key.hardware_fingerprint.as_str(),
                card.key.task_tier,
            ))
            .or_default()
            .push(*card);
    }

    let mut arm_leaders: BTreeMap<(&str, &str, Tier), &ModelScorecard> = BTreeMap::new();
    for (group_key @ (node, _, tier), arm_cards) in &by_arm_tier {
        let native_cards: Vec<&ModelScorecard> = arm_cards
            .iter()
            .copied()
            .filter(|c| {
                cfg.is_none()
                    || targets_by_model
                        .get(&c.key.model_id)
                        .is_some_and(|ts| ts.contains(tier))
            })
            .collect();
        let pool = if native_cards.is_empty() {
            if cfg.is_some() {
                continue;
            }
            arm_cards.as_slice()
        } else {
            native_cards.as_slice()
        };
        if let Some(leader) = pick_tier_leader(pool) {
            arm_leaders.insert(*group_key, leader);
            if let Some(entry) = out.get_mut(&leader.key.model_id) {
                if entry.top_tier_kept.is_none() {
                    let node_suffix = if *node == "local" {
                        String::new()
                    } else {
                        format!(" on {node}")
                    };
                    entry.top_tier_kept = Some(format!(
                        "top empirical performer for {} tier{} ({})",
                        tier.as_str(),
                        node_suffix,
                        fmt_metrics(leader)
                    ));
                }
            }
        }
    }

    let mut sums: BTreeMap<&str, (f64, f64, f64, usize)> = BTreeMap::new();
    for card in &active_cards {
        if !card.is_seeded && card.total_runs == 0 {
            continue;
        }
        if cfg.is_some()
            && !targets_by_model
                .get(&card.key.model_id)
                .is_some_and(|ts| ts.contains(&card.key.task_tier))
        {
            continue;
        }
        let acc = sums
            .entry(card.key.model_id.as_str())
            .or_insert((0.0, 0.0, 0.0, 0));
        acc.0 += card.posterior_mean();
        acc.1 = acc.1.max(card.escalation_rate());
        acc.2 += card.ewma_wh;
        acc.3 += 1;
    }
    for (model, (pass_sum, esc_max, wh_sum, count)) in sums {
        if count == 0 {
            continue;
        }
        if let Some(entry) = out.get_mut(model) {
            let n = count as f64;
            entry.empirical_pass_rate = Some(round3(pass_sum / n));
            entry.escalation_rate = Some(round3(esc_max));
            entry.avg_wh = Some(round3(wh_sum / n));
        }
    }

    // Evaluate domination only on each model's native target tiers; a model is
    // marked dominated only when every mature target-tier scorecard is dominated.
    for (name, _) in models {
        if out.get(name).is_some_and(|e| e.top_tier_kept.is_some()) {
            continue;
        }
        let Some(targets) = targets_by_model.get(name) else {
            continue;
        };
        let model_target_cards: Vec<&ModelScorecard> = active_cards
            .iter()
            .copied()
            .filter(|c| {
                c.key.model_id == *name
                    && targets.contains(&c.key.task_tier)
                    && mature_for_domination(c)
            })
            .collect();
        if model_target_cards.is_empty() {
            continue;
        }
        let mut first_reason: Option<String> = None;
        let mut all_dominated = true;
        for card in model_target_cards {
            let group_key = (
                card.key.node_id.as_str(),
                card.key.hardware_fingerprint.as_str(),
                card.key.task_tier,
            );
            let arm_cards = by_arm_tier
                .get(&group_key)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let leader = arm_leaders.get(&group_key).copied();
            match check_domination(card, leader, arm_cards, &roles_by_model, cfg) {
                Some(reason) => {
                    if first_reason.is_none() {
                        first_reason = Some(reason);
                    }
                }
                None => {
                    all_dominated = false;
                    break;
                }
            }
        }
        if all_dominated {
            if let (Some(entry), Some(reason)) = (out.get_mut(name), first_reason) {
                entry.dominated = true;
                entry.dominated_reason = Some(reason);
            }
        }
    }

    crate::finder::prune_facets::merge_facet_prune_evals(
        cfg,
        models,
        facet_scorecards,
        &models_with_base_cards,
        &models_with_mature_base_tiers,
        &mut out,
    );

    out
}

/// Load empirical `model_scorecards` across all active local and remote node arms
/// (including `:cpu`, `:nvme`, and `:hybrid` mode-stamped fingerprints).
pub fn load_local_scorecards_for_prune(state_dir: &Path, cfg_val: &Value) -> Vec<ModelScorecard> {
    let Ok(Some(conn)) = open_readonly(state_dir) else {
        return Vec::new();
    };
    let mut parsed = Config::from_value(cfg_val).unwrap_or_default();
    parsed.source_path = Some(state_dir.join("config.json"));
    let local_fp = local_hardware_fingerprint(&parsed, &[]);
    let local_prefix = format!("{local_fp}:");
    let mut all_cards = Vec::new();
    if let Ok(local_rows) = list_for_node_fingerprint(&conn, "local", "") {
        for c in local_rows {
            if c.key.hardware_fingerprint == local_fp
                || c.key.hardware_fingerprint.starts_with(&local_prefix)
            {
                all_cards.push(c);
            }
        }
    }
    if all_cards.is_empty() {
        all_cards.extend(list_for_node_fingerprint(&conn, "local", "").unwrap_or_default());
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
        if let Ok(remote_rows) = list_for_node_fingerprint(&conn, &rnode, "") {
            all_cards.extend(remote_rows);
        }
    }
    all_cards
}

#[cfg(test)]
#[path = "prune_scorecard_tests.rs"]
mod tests;
