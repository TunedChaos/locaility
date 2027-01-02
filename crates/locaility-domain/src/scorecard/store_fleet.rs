// crates/locaility-domain/src/scorecard/store_fleet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Node summary queries, remote worker `/health` scorecard merging, and
//! per-node scorecard enumeration.

use std::collections::BTreeMap;

use rusqlite::{params, Connection};

use super::{get_scorecard, migrate, row_to_scorecard, table_exists, upsert_card};
use crate::clock;
use crate::scorecard::{ModelScorecard, ScorecardKey, TierScorecardSummary, MIN_POSTERIOR_PARAM};
use crate::selector::Tier;

/// Return top `per_tier_limit` scorecards per `task_tier` for `node_id` and `hardware_fingerprint`,
/// ordered by posterior mean descending (used by worker `/health` and `/admin/nodes` summaries).
pub fn top_summaries_for_node(
    conn: &Connection,
    node_id: &str,
    hardware_fingerprint: &str,
    per_tier_limit: usize,
) -> Result<Vec<TierScorecardSummary>, String> {
    if !table_exists(conn)? || per_tier_limit == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh, ewma_cloud_reviews,
                    total_runs, escalations, is_seeded, prior_source, last_used_at, updated_at
             FROM model_scorecards
             WHERE node_id = ?1 AND hardware_fingerprint = ?2",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![node_id, hardware_fingerprint], row_to_scorecard)
        .map_err(|e| e.to_string())?;

    let mut by_tier: BTreeMap<Tier, Vec<ModelScorecard>> = BTreeMap::new();
    for item in rows.flatten() {
        if item.is_valid() && (item.is_seeded || item.total_runs > 0) {
            by_tier.entry(item.key.task_tier).or_default().push(item);
        }
    }

    let mut out = Vec::new();
    for (tier, mut cards) in by_tier {
        cards.sort_by(|a, b| {
            b.posterior_mean()
                .total_cmp(&a.posterior_mean())
                .then_with(|| b.ewma_tok_s.total_cmp(&a.ewma_tok_s))
                .then_with(|| a.key.model_id.cmp(&b.key.model_id))
        });
        for c in cards.into_iter().take(per_tier_limit) {
            out.push(TierScorecardSummary {
                task_tier: tier,
                model_id: c.key.model_id.clone(),
                alpha: (c.alpha * 1000.0).round() / 1000.0,
                beta: (c.beta * 1000.0).round() / 1000.0,
                mean_p_success: (c.posterior_mean() * 1000.0).round() / 1000.0,
                ewma_latency_ms: (c.ewma_latency_ms * 10.0).round() / 10.0,
                ewma_tok_s: (c.ewma_tok_s * 10.0).round() / 10.0,
                ewma_wh: (c.ewma_wh * 10_000.0).round() / 10_000.0,
                ewma_cloud_reviews: (c.ewma_cloud_reviews * 100.0).round() / 100.0,
                total_runs: c.total_runs,
                is_seeded: c.is_seeded,
            });
        }
    }
    Ok(out)
}

/// Merge worker-reported `/health` scorecard summaries into the coordinator's
/// `model_scorecards` table while keeping the coordinator authoritative for
/// `escalations` and `ewma_cloud_reviews`.
pub fn merge_remote_worker_summaries(
    conn: &Connection,
    node_id: &str,
    hardware_fingerprint: &str,
    summaries: &[TierScorecardSummary],
) -> Result<usize, String> {
    if node_id.trim().is_empty() || hardware_fingerprint.trim().is_empty() || summaries.is_empty() {
        return Ok(0);
    }
    migrate(conn)?;
    let now = clock::utc_now_iso();
    let mut merged = 0usize;
    for s in summaries {
        if !s.alpha.is_finite()
            || !s.beta.is_finite()
            || s.alpha <= 0.0
            || s.beta <= 0.0
            || s.model_id.trim().is_empty()
            || s.model_id.chars().any(char::is_control)
        {
            continue;
        }
        let key = ScorecardKey::new(
            node_id,
            hardware_fingerprint,
            s.model_id.trim(),
            s.task_tier,
        );
        let existing = get_scorecard(conn, &key)?;
        // Coordinator stays authoritative for cloud escalations & review counts!
        let (alpha, beta, escalations, ewma_reviews, total_runs) = match &existing {
            Some(cur)
                if cur.is_valid() && (cur.escalations > 0 || cur.ewma_cloud_reviews > 0.0) =>
            {
                let esc_f = cur.escalations as f64;
                let adj_beta = s.beta.max(cur.beta).max(MIN_POSTERIOR_PARAM);
                let adj_alpha = if s.alpha > esc_f {
                    (s.alpha - esc_f).max(MIN_POSTERIOR_PARAM)
                } else {
                    cur.alpha.min(s.alpha).max(MIN_POSTERIOR_PARAM)
                };
                (
                    adj_alpha,
                    adj_beta,
                    cur.escalations,
                    cur.ewma_cloud_reviews,
                    s.total_runs.max(cur.total_runs),
                )
            }
            Some(cur) if cur.is_valid() => (
                s.alpha,
                s.beta,
                cur.escalations,
                cur.ewma_cloud_reviews,
                s.total_runs.max(cur.total_runs),
            ),
            _ => (s.alpha, s.beta, 0, 0.0, s.total_runs),
        };
        let card = ModelScorecard {
            key,
            alpha,
            beta,
            ewma_latency_ms: if s.ewma_latency_ms.is_finite() && s.ewma_latency_ms >= 0.0 {
                s.ewma_latency_ms
            } else {
                existing.as_ref().map_or(0.0, |c| c.ewma_latency_ms)
            },
            ewma_tok_s: if s.ewma_tok_s.is_finite() && s.ewma_tok_s >= 0.0 {
                s.ewma_tok_s
            } else {
                existing.as_ref().map_or(0.0, |c| c.ewma_tok_s)
            },
            ewma_wh: if s.ewma_wh.is_finite() && s.ewma_wh >= 0.0 {
                s.ewma_wh
            } else {
                existing.as_ref().map_or(0.0, |c| c.ewma_wh)
            },
            ewma_cloud_reviews: ewma_reviews,
            total_runs,
            escalations,
            is_seeded: s.is_seeded || existing.as_ref().is_some_and(|c| c.is_seeded),
            prior_source: "worker_sync".to_string(),
            last_used_at: existing
                .and_then(|c| c.last_used_at)
                .or_else(|| (s.total_runs > 0).then(|| now.clone())),
            updated_at: now.clone(),
        };
        upsert_card(conn, &card)?;
        merged += 1;
    }
    Ok(merged)
}

/// Load all valid scorecards for `node_id` and `hardware_fingerprint` (used by `finder/prune.rs`).
/// When `hardware_fingerprint` is empty, matches all valid scorecards for `node_id`.
pub fn list_for_node_fingerprint(
    conn: &Connection,
    node_id: &str,
    hardware_fingerprint: &str,
) -> Result<Vec<ModelScorecard>, String> {
    if !table_exists(conn)? {
        return Ok(Vec::new());
    }
    let fp = hardware_fingerprint.trim();
    if fp.is_empty() {
        let mut stmt = conn
            .prepare(
                "SELECT node_id, hardware_fingerprint, model_id, task_tier,
                        alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh, ewma_cloud_reviews,
                        total_runs, escalations, is_seeded, prior_source, last_used_at, updated_at
                 FROM model_scorecards
                 WHERE node_id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![node_id], row_to_scorecard)
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().filter(ModelScorecard::is_valid).collect())
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT node_id, hardware_fingerprint, model_id, task_tier,
                        alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh, ewma_cloud_reviews,
                        total_runs, escalations, is_seeded, prior_source, last_used_at, updated_at
                 FROM model_scorecards
                 WHERE node_id = ?1 AND hardware_fingerprint = ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![node_id, fp], row_to_scorecard)
            .map_err(|e| e.to_string())?;
        Ok(rows.flatten().filter(ModelScorecard::is_valid).collect())
    }
}
