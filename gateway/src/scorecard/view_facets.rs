// gateway/src/scorecard/view_facets.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Specialty facet scorecard rows and per-facet empirical/configured leader
//! aggregation for `/dashboard/models` (`host.scorecards.facet_rows` and
//! `host.scorecards.facet_leaders`).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::config::Config;
use crate::facets::harvest::harvest_from_model_spec;
use crate::facets::FacetPath;
use crate::scorecard::facet_store::{list_for_node_fingerprint, FacetScorecard};

fn round4(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 10000.0).round() / 10000.0
}

fn facet_row_json(row: &FacetScorecard, execution_mode: &str, runtime: &str) -> Value {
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
        "execution_mode": execution_mode,
        "runtime": runtime,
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

/// Build `(facet_rows_json, facet_leaders_json)` for `build_scorecards_snapshot`.
pub fn build_facet_leaderboard_slice(
    conn_opt: Option<&Connection>,
    cfg: &Config,
    node_fingerprints: &BTreeMap<String, String>,
) -> (Vec<Value>, Vec<Value>) {
    let mut cards: Vec<FacetScorecard> = Vec::new();
    if let Some(conn) = conn_opt {
        for (node_id, fp) in node_fingerprints {
            if let Ok(loaded) = list_for_node_fingerprint(conn, node_id, fp) {
                cards.extend(loaded);
            }
        }
    }

    cards.sort_by(|a, b| {
        b.total_runs
            .cmp(&a.total_runs)
            .then_with(|| {
                round4(b.posterior_mean())
                    .partial_cmp(&round4(a.posterior_mean()))
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.key.facet.cmp(&b.key.facet))
            .then_with(|| a.key.model_id.cmp(&b.key.model_id))
    });

    let hw_profile = cfg.profile.as_deref().unwrap_or("");
    let facet_rows_json: Vec<Value> = cards
        .iter()
        .map(|row| {
            let node_slot_dev = cfg
                .slots
                .iter()
                .find(|s| s.node.as_deref().unwrap_or("local") == row.key.node_id)
                .map(|s| crate::device::effective_device(s, hw_profile));
            let (mode, rt) =
                crate::mode_display::model_mode_and_runtime(cfg, &row.key.model_id, node_slot_dev);
            facet_row_json(row, mode.as_str(), &rt)
        })
        .collect();

    // Map configured models covering each facet via model-card / spec harvest.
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

    // Group empirical / community-seeded facet scorecards by canonical facet path.
    let mut grouped: BTreeMap<String, Vec<&FacetScorecard>> = BTreeMap::new();
    for c in &cards {
        if c.key.facet != "general" {
            grouped.entry(c.key.facet.clone()).or_default().push(c);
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
            for c in group {
                covered.insert(c.key.model_id.clone());
            }
            let best = group
                .iter()
                .copied()
                .max_by(|a, b| {
                    let a_emp = a.total_runs > 0;
                    let b_emp = b.total_runs > 0;
                    a_emp
                        .cmp(&b_emp)
                        .then_with(|| {
                            round4(a.posterior_mean())
                                .partial_cmp(&round4(b.posterior_mean()))
                                .unwrap_or(Ordering::Equal)
                        })
                        .then_with(|| a.total_runs.cmp(&b.total_runs))
                        .then_with(|| b.key.model_id.cmp(&a.key.model_id))
                })
                .expect("non-empty facet group");
            let source = if best.total_runs >= 5 {
                "empirical"
            } else if best.total_runs > 0 {
                "warming"
            } else {
                "community_prior"
            };
            let esc_rate = best.escalation_rate();
            let high_esc = best.total_runs >= 3 && esc_rate >= 0.35;
            let mods = model_modalities
                .get(&best.key.model_id)
                .cloned()
                .unwrap_or_default();
            leaders.push(json!({
                "facet": facet,
                "root_domain": root,
                "leader_model": best.key.model_id,
                "node_id": best.key.node_id,
                "task_tier": best.key.task_tier.as_str(),
                "alpha": round4(best.alpha),
                "beta": round4(best.beta),
                "posterior_mean": round4(best.posterior_mean()),
                "ewma_tok_s": round4(best.ewma_tok_s),
                "ewma_latency_ms": round4(best.ewma_latency_ms),
                "total_runs": best.total_runs,
                "escalations": best.escalations,
                "escalation_rate": round4(esc_rate),
                "high_escalation": high_esc,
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
            let mods = model_modalities
                .get(&first_model)
                .cloned()
                .unwrap_or_default();
            leaders.push(json!({
                "facet": facet,
                "root_domain": root,
                "leader_model": first_model,
                "node_id": "local",
                "task_tier": tier,
                "alpha": 3.25,
                "beta": 1.75,
                "posterior_mean": 0.65,
                "ewma_tok_s": 0.0,
                "ewma_latency_ms": 0.0,
                "total_runs": 0,
                "escalations": 0,
                "escalation_rate": 0.0,
                "high_escalation": false,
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
