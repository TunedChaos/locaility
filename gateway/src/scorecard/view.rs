// gateway/src/scorecard/view.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dashboard snapshot builder for the probabilistic bandit router scorecards.
//!
//! Merges SQLite-persisted `model_scorecards` rows for the local host and every
//! configured remote worker into one deterministic, float-stable JSON payload.
//! Remote nodes whose SQLite store is empty but whose `/health` heartbeat
//! carried `scorecard_summaries` fall back to read-only synthesized rows so the
//! dashboard still renders worker evidence before the first sync.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::scorecard::{ModelScorecard, ScorecardKey, TierScorecardSummary};
use crate::selector::Tier;
use crate::state::AppState;

/// Round to 4 decimals so JSON string serialization never churns on float noise.
fn round4(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 10000.0).round() / 10000.0
}

/// Display rank for task tiers: large (0) before medium (1) before small (2).
fn tier_rank(t: Tier) -> u8 {
    match t {
        Tier::Large => 0,
        Tier::Medium => 1,
        Tier::Small => 2,
    }
}

/// Deterministic ordering: local node first, then alphabetical node_id; tier
/// large > medium > small; descending rounded posterior_mean; ascending model_id.
fn sort_rows(rows: &mut [ModelScorecard]) {
    rows.sort_by(|a, b| {
        let an = a.key.node_id.as_str();
        let bn = b.key.node_id.as_str();
        let a_local = an != "local";
        let b_local = bn != "local";
        a_local
            .cmp(&b_local)
            .then_with(|| an.cmp(bn))
            .then_with(|| tier_rank(a.key.task_tier).cmp(&tier_rank(b.key.task_tier)))
            .then_with(|| {
                let am = round4(a.posterior_mean());
                let bm = round4(b.posterior_mean());
                bm.partial_cmp(&am).unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.key.model_id.cmp(&b.key.model_id))
    });
}

/// Serialize one scorecard row with every float rounded to 4 decimals.
fn row_json(row: &ModelScorecard) -> Value {
    json!({
        "node_id": row.key.node_id,
        "hardware_fingerprint": row.key.hardware_fingerprint,
        "model_id": row.key.model_id,
        "task_tier": row.key.task_tier.as_str(),
        "alpha": round4(row.alpha),
        "beta": round4(row.beta),
        "posterior_mean": round4(row.posterior_mean()),
        "posterior_std": round4(row.posterior_std()),
        "effective_samples": round4(row.effective_samples()),
        "ewma_latency_ms": round4(row.ewma_latency_ms),
        "ewma_tok_s": round4(row.ewma_tok_s),
        "ewma_wh": round4(row.ewma_wh),
        "ewma_cloud_reviews": round4(row.ewma_cloud_reviews),
        "total_runs": row.total_runs,
        "escalations": row.escalations,
        "escalation_rate": round4(row.escalation_rate()),
        "is_seeded": row.is_seeded,
        "prior_source": row.prior_source,
        "last_used_at": row.last_used_at,
        "updated_at": row.updated_at,
    })
}

/// Build a read-only ephemeral row from a worker heartbeat summary.
fn synthesize_row(node_id: &str, fp: &str, s: &TierScorecardSummary) -> ModelScorecard {
    ModelScorecard {
        key: ScorecardKey::new(node_id, fp, s.model_id.clone(), s.task_tier),
        alpha: s.alpha,
        beta: s.beta,
        ewma_latency_ms: s.ewma_latency_ms,
        ewma_tok_s: s.ewma_tok_s,
        ewma_wh: s.ewma_wh,
        ewma_cloud_reviews: s.ewma_cloud_reviews,
        total_runs: s.total_runs,
        escalations: 0,
        is_seeded: s.is_seeded,
        prior_source: "worker_heartbeat".to_string(),
        last_used_at: None,
        updated_at: String::new(),
    }
}

/// Build the full scorecards snapshot payload for the dashboard.
pub fn build_scorecards_snapshot(state: &AppState) -> Value {
    let (router, remote_nodes, local_fp) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        let local_fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&cfg, &[]);
        let remote_nodes: Vec<String> = cfg.nodes.keys().cloned().collect();
        (cfg.router.clone(), remote_nodes, local_fp)
    };

    let mut node_fingerprints: BTreeMap<String, String> = BTreeMap::new();
    node_fingerprints.insert("local".to_string(), local_fp.clone());
    let mut remote_summaries: BTreeMap<String, Vec<TierScorecardSummary>> = BTreeMap::new();
    for name in &remote_nodes {
        let (fp, summaries) = state.node_health.scorecards_for(name);
        if let Some(fp) = fp {
            node_fingerprints.insert(name.clone(), fp);
        }
        remote_summaries.insert(name.clone(), summaries);
    }

    let mut rows: Vec<ModelScorecard> = Vec::new();
    if let Ok(conn) = state.usage.conn.lock() {
        for (node_id, fp) in &node_fingerprints {
            let loaded = crate::scorecard::store::list_for_node_fingerprint(&conn, node_id, fp)
                .unwrap_or_default();
            if loaded.is_empty() && node_id != "local" {
                if let Some(summaries) = remote_summaries.get(node_id) {
                    for s in summaries {
                        let synth = synthesize_row(node_id, fp, s);
                        if synth.is_valid() {
                            rows.push(synth);
                        }
                    }
                }
            }
            rows.extend(loaded);
        }
    }

    sort_rows(&mut rows);
    let rows_json: Vec<Value> = rows.iter().map(row_json).collect();

    let bypass_action = match router.proxy_cloud_bypass_action {
        crate::config::ProxyCloudBypassAction::HeadersOnly => "headers_only",
        crate::config::ProxyCloudBypassAction::Reject => "reject",
    };

    json!({
        "router": {
            "enabled": router.enabled,
            "cost_profile": router.cost_profile.as_str(),
            "cloud_bypass_enabled": router.cloud_bypass_enabled,
            "proxy_cloud_bypass_action": bypass_action,
            "min_bypass_samples": router.min_bypass_samples,
            "prior_strength": round4(router.prior_strength),
            "max_effective_samples": round4(router.max_effective_samples),
            "exploration_max_tier": router.exploration_max_tier,
            "exploration_budget_ratio": round4(router.exploration_budget_ratio),
            "default_kwh_usd": round4(router.default_kwh_usd),
        },
        "node_fingerprints": node_fingerprints,
        "rows": rows_json,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(node: &str, model: &str, tier: Tier, alpha: f64, beta: f64) -> ModelScorecard {
        ModelScorecard {
            key: ScorecardKey::new(node, "fp_test", model, tier),
            alpha,
            beta,
            ewma_latency_ms: 0.0,
            ewma_tok_s: 0.0,
            ewma_wh: 0.0,
            ewma_cloud_reviews: 0.0,
            total_runs: 1,
            escalations: 0,
            is_seeded: false,
            prior_source: "none".to_string(),
            last_used_at: None,
            updated_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn round4_is_finite_and_stable() {
        assert_eq!(round4(f64::NAN), 0.0);
        assert_eq!(round4(f64::INFINITY), 0.0);
        assert_eq!(round4(-f64::INFINITY), 0.0);
        assert_eq!(round4(0.123456789), 0.1235);
        assert_eq!(round4(1.0), 1.0);
        assert_eq!(round4(0.0), 0.0);
        // Two values differing only beyond the 4th decimal collapse to the same number.
        assert_eq!(round4(0.5 + 1e-9), round4(0.5));
    }

    #[test]
    fn sort_rows_orders_local_first_then_tier_posterior_model() {
        let mut rows = vec![
            card("zeta", "m", Tier::Small, 3.0, 3.0),
            card("local", "b", Tier::Small, 3.0, 3.0),
            card("local", "a", Tier::Large, 3.0, 3.0),
            card("alpha", "c", Tier::Large, 9.0, 1.0),
            card("local", "z", Tier::Large, 1.0, 9.0),
        ];
        sort_rows(&mut rows);
        let ids: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r.key.node_id.as_str(), r.key.model_id.as_str()))
            .collect();
        // local first; within local: large tier before small; large sorted by
        // descending posterior (a: 0.5 > z: 0.1); then alpha node.
        assert_eq!(
            ids,
            vec![
                ("local", "a"),
                ("local", "z"),
                ("local", "b"),
                ("alpha", "c"),
                ("zeta", "m"),
            ]
        );
    }

    #[test]
    fn row_json_rounds_and_is_deterministic() {
        let row = card("local", "m", Tier::Medium, 2.5, 2.5);
        let j1 = row_json(&row);
        let j2 = row_json(&row);
        assert_eq!(j1, j2);
        assert_eq!(j1["task_tier"], json!("medium"));
        assert_eq!(j1["posterior_mean"], json!(0.5));
        assert!(j1["alpha"].as_f64().unwrap().is_finite());
    }
}
