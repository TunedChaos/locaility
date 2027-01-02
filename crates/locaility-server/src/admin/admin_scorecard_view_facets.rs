// crates/locaility-server/src/admin/admin_scorecard_view_facets.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Specialty facet scorecard rows and per-facet empirical/configured leader
//! aggregation for `/dashboard/models` (`host.scorecards.facet_rows` and
//! `host.scorecards.facet_leaders`).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::config::{Config, ModelSpec};
use crate::facets::harvest::harvest_from_model_spec;
use crate::facets::FacetPath;
use crate::scorecard::facet_coalesce::{coalesce_facet_cards, CoalescedFacetCard};
use crate::scorecard::facet_store::{
    list_for_node_base_fingerprint, FacetScorecard, FacetScorecardKey,
};
use crate::scorecard::FacetScorecardSummary;

fn round4(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 10000.0).round() / 10000.0
}

fn facet_row_json(item: &CoalescedFacetCard) -> Value {
    let row = &item.card;
    let root = FacetPath::parse(&row.key.facet)
        .map(|fp| fp.root_domain().to_string())
        .unwrap_or_else(|| "general".to_string());
    json!({
        "node_id": row.key.node_id,
        "hardware_fingerprint": row.key.hardware_fingerprint,
        "model_id": row.key.model_id,
        "facet": row.key.facet,
        "root_domain": root,
        "task_tier": row.key.task_tier.as_str(),
        "execution_mode": item.execution_mode,
        "runtime": item.runtime,
        "prior_source": item.prior_source,
        "alpha": round4(row.alpha),
        "beta": round4(row.beta),
        "posterior_mean": round4(row.posterior_mean()),
        "ewma_latency_ms": round4(row.ewma_latency_ms),
        "ewma_tok_s": round4(row.ewma_tok_s),
        "ewma_wh": round4(row.ewma_wh),
        "total_runs": row.total_runs,
        "escalations": row.escalations,
        "escalation_rate": round4(row.escalation_rate()),
        "last_used_at": row.last_used_at,
        "updated_at": row.updated_at,
    })
}

fn synthesize_facet_row(
    node_id: &str,
    fp: &str,
    s: &FacetScorecardSummary,
) -> Option<FacetScorecard> {
    if !s.alpha.is_finite() || !s.beta.is_finite() || s.alpha <= 0.0 || s.beta <= 0.0 {
        return None;
    }
    let parsed = FacetPath::parse(&s.facet)?;
    if parsed.as_str() == "general" {
        return None;
    }
    Some(FacetScorecard {
        key: FacetScorecardKey::new(node_id, fp, s.model_id.trim(), parsed.as_str(), s.task_tier),
        alpha: s.alpha,
        beta: s.beta,
        ewma_latency_ms: s.ewma_latency_ms.max(0.0),
        ewma_tok_s: s.ewma_tok_s.max(0.0),
        ewma_wh: s.ewma_wh.max(0.0),
        total_runs: s.total_runs,
        escalations: 0,
        last_used_at: None,
        updated_at: String::new(),
    })
}

fn modalities_for_model(
    known: &BTreeMap<String, Vec<String>>,
    model_id: &str,
    runtime: &str,
) -> Vec<String> {
    if let Some(m) = known.get(model_id) {
        return m.clone();
    }
    match runtime {
        "piper" => vec!["audio_out".to_string(), "text".to_string()],
        "whispercpp" => vec!["audio_in".to_string(), "text".to_string()],
        "sdcpp" => vec!["image_out".to_string(), "text".to_string()],
        _ => harvest_from_model_spec(model_id, &ModelSpec::default()).modalities,
    }
}

/// Build `(facet_rows_json, facet_leaders_json)` for `build_scorecards_snapshot`.
#[allow(dead_code)]
pub fn build_facet_leaderboard_slice(
    conn_opt: Option<&Connection>,
    cfg: &Config,
    node_fingerprints: &BTreeMap<String, String>,
) -> (Vec<Value>, Vec<Value>) {
    build_facet_leaderboard_slice_with_remote(conn_opt, cfg, node_fingerprints, &BTreeMap::new())
}

/// Build `(facet_rows_json, facet_leaders_json)` including optional pre-sync
/// worker `/health` `facet_scorecard_summaries` and coordinator-proxied or
/// unprobed remote worker SQLite rows.
pub fn build_facet_leaderboard_slice_with_remote(
    conn_opt: Option<&Connection>,
    cfg: &Config,
    node_fingerprints: &BTreeMap<String, String>,
    remote_facet_summaries: &BTreeMap<String, Vec<FacetScorecardSummary>>,
) -> (Vec<Value>, Vec<Value>) {
    let mut candidate_nodes: BTreeSet<String> = node_fingerprints.keys().cloned().collect();
    for k in remote_facet_summaries.keys() {
        candidate_nodes.insert(k.clone());
    }
    for (name, ncfg) in &cfg.nodes {
        if name != "local" && ncfg.enabled {
            candidate_nodes.insert(name.clone());
        }
    }
    for slot in &cfg.slots {
        if let Some(n) = slot.node.as_deref().map(str::trim) {
            if !n.is_empty() && n != "local" {
                candidate_nodes.insert(n.to_string());
            }
        }
    }

    let mut raw_cards: Vec<(FacetScorecard, &str)> = Vec::new();
    for node_id in &candidate_nodes {
        let query_fp = if node_id == "local" {
            node_fingerprints.get("local").map(String::as_str)
        } else {
            Some("")
        };
        let loaded = match (conn_opt, query_fp) {
            (Some(conn), Some(fp)) => {
                list_for_node_base_fingerprint(conn, node_id, fp).unwrap_or_default()
            }
            _ => Vec::new(),
        };
        if loaded.is_empty() && node_id != "local" {
            let synth_fp = node_fingerprints
                .get(node_id)
                .map(String::as_str)
                .unwrap_or("fp_remote");
            if let Some(summaries) = remote_facet_summaries.get(node_id) {
                for s in summaries {
                    if let Some(synth) = synthesize_facet_row(node_id, synth_fp, s) {
                        raw_cards.push((synth, "worker_heartbeat"));
                    }
                }
            }
        } else {
            for c in loaded {
                raw_cards.push((c, "sqlite"));
            }
        }
    }

    let mut cards = coalesce_facet_cards(cfg, raw_cards, node_fingerprints);
    cards.sort_by(|a, b| {
        let a_local = a.card.key.node_id != "local";
        let b_local = b.card.key.node_id != "local";
        b.card
            .total_runs
            .cmp(&a.card.total_runs)
            .then_with(|| {
                round4(b.card.posterior_mean())
                    .partial_cmp(&round4(a.card.posterior_mean()))
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| a_local.cmp(&b_local))
            .then_with(|| a.card.key.node_id.cmp(&b.card.key.node_id))
            .then_with(|| a.card.key.facet.cmp(&b.card.key.facet))
            .then_with(|| a.card.key.model_id.cmp(&b.card.key.model_id))
            .then_with(|| a.execution_mode.cmp(&b.execution_mode))
            .then_with(|| a.runtime.cmp(&b.runtime))
            .then_with(|| {
                a.card
                    .key
                    .hardware_fingerprint
                    .cmp(&b.card.key.hardware_fingerprint)
            })
    });

    let facet_rows_json: Vec<Value> = cards.iter().map(facet_row_json).collect();

    let mut configured_coverage: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut model_modalities: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, spec) in &cfg.models {
        let harvested = harvest_from_model_spec(name, spec);
        model_modalities.insert(name.clone(), harvested.modalities);
        for f in harvested.facets {
            if f != "general" {
                configured_coverage
                    .entry(f)
                    .or_default()
                    .insert(name.clone());
            }
        }
    }

    let mut grouped: BTreeMap<String, Vec<&CoalescedFacetCard>> = BTreeMap::new();
    for c in &cards {
        if c.card.key.facet != "general" {
            grouped.entry(c.card.key.facet.clone()).or_default().push(c);
        }
    }

    let mut all_facets: BTreeSet<String> = grouped.keys().cloned().collect();
    for f in configured_coverage.keys() {
        all_facets.insert(f.clone());
    }

    let mut leaders: Vec<Value> = Vec::new();
    for facet in all_facets {
        let root = FacetPath::parse(&facet)
            .map(|fp| fp.root_domain().to_string())
            .unwrap_or_else(|| "general".to_string());
        let mut covered: BTreeSet<String> =
            configured_coverage.get(&facet).cloned().unwrap_or_default();
        if let Some(group) = grouped.get(&facet) {
            let mut active_nodes: Vec<String> = Vec::new();
            for c in group {
                covered.insert(c.card.key.model_id.clone());
                if (c.card.total_runs > 0 || group.iter().all(|g| g.card.total_runs == 0))
                    && !active_nodes.contains(&c.card.key.node_id)
                {
                    active_nodes.push(c.card.key.node_id.clone());
                }
            }
            active_nodes.sort_by(|a, b| (a != "local").cmp(&(b != "local")).then_with(|| a.cmp(b)));
            let best_item = group
                .iter()
                .copied()
                .max_by(|a, b| {
                    let a_emp = a.card.total_runs > 0;
                    let b_emp = b.card.total_runs > 0;
                    a_emp
                        .cmp(&b_emp)
                        .then_with(|| {
                            round4(a.card.posterior_mean())
                                .partial_cmp(&round4(b.card.posterior_mean()))
                                .unwrap_or(Ordering::Equal)
                        })
                        .then_with(|| a.card.total_runs.cmp(&b.card.total_runs))
                        .then_with(|| b.card.key.model_id.cmp(&a.card.key.model_id))
                })
                .expect("non-empty facet group");
            let best = &best_item.card;
            let source = if best_item.prior_source == "worker_heartbeat" {
                "worker_heartbeat"
            } else if best.total_runs >= 5 {
                "empirical"
            } else if best.total_runs > 0 {
                "warming"
            } else {
                "community_prior"
            };
            let esc_rate = best.escalation_rate();
            let high_esc = best.total_runs >= 3 && esc_rate >= 0.35;
            let mods =
                modalities_for_model(&model_modalities, &best.key.model_id, &best_item.runtime);
            leaders.push(json!({
                "facet": facet,
                "root_domain": root,
                "leader_model": best.key.model_id,
                "node_id": best.key.node_id,
                "nodes": active_nodes,
                "task_tier": best.key.task_tier.as_str(),
                "execution_mode": best_item.execution_mode,
                "runtime": best_item.runtime,
                "prior_source": best_item.prior_source,
                "alpha": round4(best.alpha),
                "beta": round4(best.beta),
                "posterior_mean": round4(best.posterior_mean()),
                "ewma_tok_s": round4(best.ewma_tok_s),
                "ewma_latency_ms": round4(best.ewma_latency_ms),
                "ewma_wh": round4(best.ewma_wh),
                "total_runs": best.total_runs,
                "escalations": best.escalations,
                "escalation_rate": round4(esc_rate),
                "high_escalation": high_esc,
                "last_used_at": best.last_used_at,
                "source": source,
                "covered_models": covered.into_iter().collect::<Vec<_>>(),
                "leader_modalities": mods,
            }));
        } else if let Some(first_model) = covered.iter().next().cloned() {
            let tier = cfg
                .models
                .get(&first_model)
                .map(|s| crate::selector::infer_tier(&first_model, s).as_str())
                .unwrap_or("medium");
            let (mode, rt) = crate::mode_display::model_mode_and_runtime(cfg, &first_model, None);
            let mods = modalities_for_model(&model_modalities, &first_model, &rt);
            leaders.push(json!({
                "facet": facet,
                "root_domain": root,
                "leader_model": first_model,
                "node_id": "local",
                "nodes": ["local"],
                "task_tier": tier,
                "execution_mode": mode,
                "runtime": rt,
                "prior_source": "configured_affinity",
                "alpha": 3.25,
                "beta": 1.75,
                "posterior_mean": 0.65,
                "ewma_tok_s": 0.0,
                "ewma_latency_ms": 0.0,
                "ewma_wh": 0.0,
                "total_runs": 0,
                "escalations": 0,
                "escalation_rate": 0.0,
                "high_escalation": false,
                "last_used_at": Value::Null,
                "source": "configured_affinity",
                "covered_models": covered.into_iter().collect::<Vec<_>>(),
                "leader_modalities": mods,
            }));
        }
    }

    leaders.sort_by(|a, b| {
        let ar = a.get("total_runs").and_then(Value::as_u64).unwrap_or(0);
        let br = b.get("total_runs").and_then(Value::as_u64).unwrap_or(0);
        let am = a
            .get("posterior_mean")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let bm = b
            .get("posterior_mean")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let af = a.get("facet").and_then(Value::as_str).unwrap_or("");
        let bf = b.get("facet").and_then(Value::as_str).unwrap_or("");
        (br > 0)
            .cmp(&(ar > 0))
            .then_with(|| br.cmp(&ar))
            .then_with(|| bm.partial_cmp(&am).unwrap_or(Ordering::Equal))
            .then_with(|| af.cmp(bf))
    });

    (facet_rows_json, leaders)
}

#[cfg(test)]
#[path = "admin_scorecard_view_facets_tests.rs"]
mod tests;
