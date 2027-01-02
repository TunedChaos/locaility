// crates/locaility-domain/src/scorecard/facet_store.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! SQLite persistence for `facet_scorecards`: empirical `(node_id,
//! hardware_fingerprint, model_id, facet, task_tier)` Beta posteriors and
//! EWMA telemetry supporting hierarchical parent-to-leaf bandit shrinkage.

use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{update_beta_posterior, update_ewma, MIN_POSTERIOR_PARAM};
use crate::clock;
use crate::config::RouterConfig;
use crate::facets::{resolve_freeform_facet, FacetPath};
use crate::selector::Tier;

pub const FACET_SCORECARDS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS facet_scorecards (
  node_id              TEXT    NOT NULL,
  hardware_fingerprint TEXT    NOT NULL,
  model_id             TEXT    NOT NULL,
  facet                TEXT    NOT NULL,
  task_tier            TEXT    NOT NULL CHECK (task_tier IN ('small', 'medium', 'large')),
  alpha                REAL    NOT NULL DEFAULT 2.5,
  beta                 REAL    NOT NULL DEFAULT 2.5,
  ewma_latency_ms      REAL    NOT NULL DEFAULT 0.0,
  ewma_tok_s           REAL    NOT NULL DEFAULT 0.0,
  ewma_wh              REAL    NOT NULL DEFAULT 0.0,
  total_runs           INTEGER NOT NULL DEFAULT 0,
  escalations          INTEGER NOT NULL DEFAULT 0,
  last_used_at         TEXT,
  updated_at           TEXT    NOT NULL,
  PRIMARY KEY (node_id, hardware_fingerprint, model_id, facet, task_tier)
);
CREATE INDEX IF NOT EXISTS idx_facet_scorecards_lookup
  ON facet_scorecards (facet, task_tier, model_id);
";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FacetScorecardKey {
    pub node_id: String,
    pub hardware_fingerprint: String,
    pub model_id: String,
    pub facet: String,
    pub task_tier: Tier,
}

impl FacetScorecardKey {
    pub fn new(
        node_id: impl Into<String>,
        hardware_fingerprint: impl Into<String>,
        model_id: impl Into<String>,
        facet: impl Into<String>,
        task_tier: Tier,
    ) -> Self {
        let raw_node = node_id.into();
        let norm_node = if raw_node.trim().is_empty() {
            "local".to_string()
        } else {
            raw_node.trim().to_string()
        };
        let raw_facet = facet.into();
        let norm_facet = FacetPath::parse(&raw_facet)
            .map(|fp| fp.as_str().to_string())
            .unwrap_or_else(|| "general".to_string());
        Self {
            node_id: norm_node,
            hardware_fingerprint: hardware_fingerprint.into(),
            model_id: model_id.into(),
            facet: norm_facet,
            task_tier,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacetScorecard {
    pub key: FacetScorecardKey,
    pub alpha: f64,
    pub beta: f64,
    pub ewma_latency_ms: f64,
    pub ewma_tok_s: f64,
    pub ewma_wh: f64,
    pub total_runs: u64,
    pub escalations: u64,
    pub last_used_at: Option<String>,
    pub updated_at: String,
}

impl FacetScorecard {
    pub fn posterior_mean(&self) -> f64 {
        let sum = self.alpha + self.beta;
        if !sum.is_finite() || sum <= 0.0 {
            return 0.5;
        }
        (self.alpha / sum).clamp(0.0, 1.0)
    }

    pub fn escalation_rate(&self) -> f64 {
        if self.total_runs == 0 {
            return 0.0;
        }
        (self.escalations as f64 / self.total_runs as f64).clamp(0.0, 1.0)
    }
}

pub fn migrate(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(FACET_SCORECARDS_SCHEMA)
        .map_err(|e| format!("facet_scorecards migration failed: {e}"))
}

fn row_to_card(row: &rusqlite::Row<'_>) -> rusqlite::Result<FacetScorecard> {
    let tier_raw: String = row.get(4)?;
    Ok(FacetScorecard {
        key: FacetScorecardKey {
            node_id: row.get(0)?,
            hardware_fingerprint: row.get(1)?,
            model_id: row.get(2)?,
            facet: row.get(3)?,
            task_tier: Tier::parse(&tier_raw).unwrap_or(Tier::Medium),
        },
        alpha: row.get::<_, f64>(5)?.max(MIN_POSTERIOR_PARAM),
        beta: row.get::<_, f64>(6)?.max(MIN_POSTERIOR_PARAM),
        ewma_latency_ms: row.get::<_, f64>(7)?.max(0.0),
        ewma_tok_s: row.get::<_, f64>(8)?.max(0.0),
        ewma_wh: row.get::<_, f64>(9)?.max(0.0),
        total_runs: row.get::<_, i64>(10)?.max(0) as u64,
        escalations: row.get::<_, i64>(11)?.max(0) as u64,
        last_used_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

pub(super) fn load_all_facet_scorecards(
    conn: &Connection,
) -> Result<BTreeMap<FacetScorecardKey, FacetScorecard>, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'facet_scorecards'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return Ok(BTreeMap::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, facet, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                    total_runs, escalations, last_used_at, updated_at
             FROM facet_scorecards",
        )
        .map_err(|e| format!("prepare facet_scorecards failed: {e}"))?;
    let rows = stmt
        .query_map([], row_to_card)
        .map_err(|e| format!("query facet_scorecards failed: {e}"))?;
    let mut out = BTreeMap::new();
    for item in rows {
        let card = item.map_err(|e| format!("decode facet_scorecards failed: {e}"))?;
        out.insert(card.key.clone(), card);
    }
    Ok(out)
}

/// Load all `facet_scorecards` for `node_id` matching `base_fingerprint` or any
/// arm-suffixed `<base_fingerprint>:<mode>[:<runtime>]` variant. When
/// `base_fingerprint` is empty, returns all rows for `node_id`.
pub fn list_for_node_base_fingerprint(
    conn: &Connection,
    node_id: &str,
    base_fingerprint: &str,
) -> Result<Vec<FacetScorecard>, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'facet_scorecards'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return Ok(Vec::new());
    }
    let fp = base_fingerprint.trim();
    if fp.is_empty() {
        let mut stmt = conn
            .prepare(
                "SELECT node_id, hardware_fingerprint, model_id, facet, task_tier,
                        alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                        total_runs, escalations, last_used_at, updated_at
                 FROM facet_scorecards
                 WHERE node_id = ?1
                 ORDER BY total_runs DESC, facet ASC, model_id ASC",
            )
            .map_err(|e| format!("prepare facet_scorecards by node failed: {e}"))?;
        let rows = stmt
            .query_map(params![node_id], row_to_card)
            .map_err(|e| format!("query facet_scorecards by node failed: {e}"))?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(|e| format!("decode facet_scorecards failed: {e}"))?);
        }
        return Ok(out);
    }
    let lower = format!("{fp}:");
    let upper = format!("{fp};");
    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, facet, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                    total_runs, escalations, last_used_at, updated_at
             FROM facet_scorecards
             WHERE node_id = ?1
               AND (hardware_fingerprint = ?2
                    OR (hardware_fingerprint >= ?3 AND hardware_fingerprint < ?4))
             ORDER BY total_runs DESC, facet ASC, model_id ASC",
        )
        .map_err(|e| format!("prepare facet_scorecards by base fp failed: {e}"))?;
    let rows = stmt
        .query_map(params![node_id, fp, lower, upper], row_to_card)
        .map_err(|e| format!("query facet_scorecards by base fp failed: {e}"))?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| format!("decode facet_scorecards by base fp failed: {e}"))?);
    }
    Ok(out)
}

#[doc(hidden)]
pub fn list_for_node_fingerprint(
    conn: &Connection,
    node_id: &str,
    hardware_fingerprint: &str,
) -> Result<Vec<FacetScorecard>, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'facet_scorecards'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, facet, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                    total_runs, escalations, last_used_at, updated_at
             FROM facet_scorecards
             WHERE node_id = ?1 AND hardware_fingerprint = ?2
             ORDER BY total_runs DESC, facet ASC, model_id ASC",
        )
        .map_err(|e| format!("prepare facet_scorecards by node failed: {e}"))?;
    let rows = stmt
        .query_map(params![node_id, hardware_fingerprint], row_to_card)
        .map_err(|e| format!("query facet_scorecards by node failed: {e}"))?;
    let mut out = Vec::new();
    for item in rows {
        let card = item.map_err(|e| format!("decode facet_scorecards by node failed: {e}"))?;
        out.push(card);
    }
    Ok(out)
}

pub fn get_facet_scorecard(
    conn: &Connection,
    key: &FacetScorecardKey,
) -> Result<Option<FacetScorecard>, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'facet_scorecards'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return Ok(None);
    }
    conn.query_row(
        "SELECT node_id, hardware_fingerprint, model_id, facet, task_tier,
                alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                total_runs, escalations, last_used_at, updated_at
         FROM facet_scorecards
         WHERE node_id = ?1 AND hardware_fingerprint = ?2 AND model_id = ?3
           AND facet = ?4 AND task_tier = ?5",
        params![
            key.node_id,
            key.hardware_fingerprint,
            key.model_id,
            key.facet,
            key.task_tier.as_str()
        ],
        row_to_card,
    )
    .optional()
    .map_err(|e| format!("get_facet_scorecard failed: {e}"))
}

struct FacetRunSample {
    passed: bool,
    escalated: bool,
    latency_ms: Option<f64>,
    tok_s: Option<f64>,
    wh: Option<f64>,
}

fn upsert_single_facet_outcome(
    conn: &Connection,
    key: &FacetScorecardKey,
    sample: &FacetRunSample,
    router_cfg: &RouterConfig,
) -> Result<(), String> {
    migrate(conn)?;
    let now = clock::utc_now_iso();
    let prev = get_facet_scorecard(conn, key)?;
    let prior_half = (0.5 * router_cfg.prior_strength.clamp(1.0, 50.0)).max(MIN_POSTERIOR_PARAM);
    let (base_a, base_b, prev_lat, prev_tok, prev_wh, prev_runs, prev_esc) = match prev {
        Some(c) => (
            c.alpha,
            c.beta,
            c.ewma_latency_ms,
            c.ewma_tok_s,
            c.ewma_wh,
            c.total_runs,
            c.escalations,
        ),
        None => (prior_half, prior_half, 0.0, 0.0, 0.0, 0, 0),
    };
    let (alpha, beta) = update_beta_posterior(
        base_a,
        base_b,
        sample.passed && !sample.escalated,
        router_cfg.max_effective_samples,
    );
    let has_hist = prev_runs > 0;
    let w = router_cfg.ewma_alpha;
    let ewma_latency_ms = update_ewma(prev_lat, sample.latency_ms, w, has_hist);
    let ewma_tok_s = update_ewma(prev_tok, sample.tok_s, w, has_hist);
    let ewma_wh = update_ewma(prev_wh, sample.wh, w, has_hist);
    let total_runs = prev_runs.saturating_add(1);
    let escalations = prev_esc.saturating_add(u64::from(sample.escalated));

    conn.execute(
        "INSERT INTO facet_scorecards (
           node_id, hardware_fingerprint, model_id, facet, task_tier,
           alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
           total_runs, escalations, last_used_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(node_id, hardware_fingerprint, model_id, facet, task_tier) DO UPDATE SET
           alpha = excluded.alpha,
           beta = excluded.beta,
           ewma_latency_ms = excluded.ewma_latency_ms,
           ewma_tok_s = excluded.ewma_tok_s,
           ewma_wh = excluded.ewma_wh,
           total_runs = excluded.total_runs,
           escalations = excluded.escalations,
           last_used_at = excluded.last_used_at,
           updated_at = excluded.updated_at",
        params![
            key.node_id,
            key.hardware_fingerprint,
            key.model_id,
            key.facet,
            key.task_tier.as_str(),
            alpha,
            beta,
            ewma_latency_ms,
            ewma_tok_s,
            ewma_wh,
            total_runs as i64,
            escalations as i64,
            now,
            now,
        ],
    )
    .map_err(|e| format!("upsert facet_scorecards failed: {e}"))?;
    Ok(())
}

/// Resolve an optional request tag/facet hint into a canonical `FacetPath` and
/// record the outcome across the leaf and its ancestor domains (`leaf -> root`).
/// Skips generic tier-only tags (`"small"`, `"medium"`, `"large"`, `"general"`).
#[allow(clippy::too_many_arguments)]
pub fn record_facet_lineage_outcome(
    conn: &Connection,
    node_id: &str,
    hardware_fingerprint: &str,
    model_id: &str,
    raw_tag_or_facet: Option<&str>,
    tier: Tier,
    passed: bool,
    escalated: bool,
    latency_ms: Option<f64>,
    tok_s: Option<f64>,
    wh: Option<f64>,
    router_cfg: &RouterConfig,
) -> Result<usize, String> {
    let Some(raw) = raw_tag_or_facet.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    if Tier::parse(raw).is_some() {
        return Ok(0);
    }
    let Some((fp, _)) = resolve_freeform_facet(raw) else {
        return Ok(0);
    };
    if fp.as_str() == "general" {
        return Ok(0);
    }
    let sample = FacetRunSample {
        passed,
        escalated,
        latency_ms,
        tok_s,
        wh,
    };
    let mut updated = 0usize;
    for anc in fp.ancestors_leaf_to_root() {
        let key =
            FacetScorecardKey::new(node_id, hardware_fingerprint, model_id, anc.as_str(), tier);
        upsert_single_facet_outcome(conn, &key, &sample, router_cfg)?;
        updated += 1;
    }
    Ok(updated)
}

/// Seed a zero-run weak prior into `facet_scorecards` without ever overwriting
/// empirical runs (`total_runs > 0`).
pub fn seed_facet_prior_if_absent(
    conn: &Connection,
    key: &FacetScorecardKey,
    p_success: f64,
    prior_strength: f64,
    now_iso: &str,
) -> Result<bool, String> {
    migrate(conn)?;
    let strength = prior_strength.clamp(1.0, 50.0);
    let p = p_success.clamp(0.10, 0.90);
    let alpha = (p * strength).max(MIN_POSTERIOR_PARAM);
    let beta = ((1.0 - p) * strength).max(MIN_POSTERIOR_PARAM);
    let changed = conn
        .execute(
            "INSERT INTO facet_scorecards (
               node_id, hardware_fingerprint, model_id, facet, task_tier,
               alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
               total_runs, escalations, last_used_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0.0, 0.0, 0.0, 0, 0, NULL, ?8)
             ON CONFLICT(node_id, hardware_fingerprint, model_id, facet, task_tier) DO UPDATE SET
               alpha = excluded.alpha,
               beta = excluded.beta,
               updated_at = excluded.updated_at
             WHERE facet_scorecards.total_runs = 0",
            params![
                key.node_id,
                key.hardware_fingerprint,
                key.model_id,
                key.facet,
                key.task_tier.as_str(),
                alpha,
                beta,
                now_iso,
            ],
        )
        .map_err(|e| format!("seed_facet_prior_if_absent failed: {e}"))?;
    Ok(changed > 0)
}

/// Retroactively penalize a previously recorded local run across its facet
/// lineage when a subsequent cloud escalation occurs on the same `task_id`.
#[allow(clippy::too_many_arguments)]
pub fn record_retroactive_facet_escalation(
    conn: &Connection,
    node_id: &str,
    hardware_fingerprint: &str,
    model_id: &str,
    raw_tag_or_facet: Option<&str>,
    tier: Tier,
    is_escalation: bool,
    router_cfg: &RouterConfig,
) -> Result<usize, String> {
    if !is_escalation {
        return Ok(0);
    }
    let Some(raw) = raw_tag_or_facet.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    if Tier::parse(raw).is_some() {
        return Ok(0);
    }
    let Some((fp, _)) = resolve_freeform_facet(raw) else {
        return Ok(0);
    };
    if fp.as_str() == "general" {
        return Ok(0);
    }
    migrate(conn)?;
    let now = clock::utc_now_iso();
    let mut updated = 0usize;
    for anc in fp.ancestors_leaf_to_root() {
        let key =
            FacetScorecardKey::new(node_id, hardware_fingerprint, model_id, anc.as_str(), tier);
        let Some(prev) = get_facet_scorecard(conn, &key)? else {
            continue;
        };
        let adj_alpha = (prev.alpha - 1.0).max(MIN_POSTERIOR_PARAM);
        let (alpha, beta) = update_beta_posterior(
            adj_alpha,
            prev.beta,
            false,
            router_cfg.max_effective_samples,
        );
        conn.execute(
            "UPDATE facet_scorecards
             SET alpha = ?1, beta = ?2, escalations = ?3, updated_at = ?4
             WHERE node_id = ?5 AND hardware_fingerprint = ?6 AND model_id = ?7
               AND facet = ?8 AND task_tier = ?9",
            params![
                alpha,
                beta,
                prev.escalations.saturating_add(1) as i64,
                now,
                key.node_id,
                key.hardware_fingerprint,
                key.model_id,
                key.facet,
                key.task_tier.as_str(),
            ],
        )
        .map_err(|e| format!("retroactive facet escalation update failed: {e}"))?;
        updated += 1;
    }
    Ok(updated)
}

/// Merge worker-reported `/health` facet scorecard summaries into the coordinator's
/// `facet_scorecards` table while keeping the coordinator authoritative for `escalations`.
pub fn merge_remote_worker_facet_summaries(
    conn: &Connection,
    node_id: &str,
    hardware_fingerprint: &str,
    summaries: &[crate::scorecard::FacetScorecardSummary],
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
        let Some(fp_path) = FacetPath::parse(&s.facet) else {
            continue;
        };
        if fp_path.as_str() == "general" {
            continue;
        }
        let key = FacetScorecardKey::new(
            node_id,
            hardware_fingerprint,
            s.model_id.trim(),
            fp_path.as_str(),
            s.task_tier,
        );
        let existing = get_facet_scorecard(conn, &key)?;
        let (alpha, beta, escalations, total_runs) = match &existing {
            Some(cur) if cur.escalations > 0 => {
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
                    s.total_runs.max(cur.total_runs),
                )
            }
            Some(cur) => (s.alpha, s.beta, 0, s.total_runs.max(cur.total_runs)),
            None => (s.alpha, s.beta, 0, s.total_runs),
        };
        let lat = if s.ewma_latency_ms.is_finite() && s.ewma_latency_ms >= 0.0 {
            s.ewma_latency_ms
        } else {
            existing.as_ref().map_or(0.0, |c| c.ewma_latency_ms)
        };
        let tok_s = if s.ewma_tok_s.is_finite() && s.ewma_tok_s >= 0.0 {
            s.ewma_tok_s
        } else {
            existing.as_ref().map_or(0.0, |c| c.ewma_tok_s)
        };
        let wh = if s.ewma_wh.is_finite() && s.ewma_wh >= 0.0 {
            s.ewma_wh
        } else {
            existing.as_ref().map_or(0.0, |c| c.ewma_wh)
        };
        let last_used = existing
            .and_then(|c| c.last_used_at)
            .or_else(|| (total_runs > 0).then(|| now.clone()));
        conn.execute(
            "INSERT INTO facet_scorecards (
               node_id, hardware_fingerprint, model_id, facet, task_tier,
               alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
               total_runs, escalations, last_used_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(node_id, hardware_fingerprint, model_id, facet, task_tier) DO UPDATE SET
               alpha = excluded.alpha,
               beta = excluded.beta,
               ewma_latency_ms = excluded.ewma_latency_ms,
               ewma_tok_s = excluded.ewma_tok_s,
               ewma_wh = excluded.ewma_wh,
               total_runs = excluded.total_runs,
               escalations = excluded.escalations,
               last_used_at = COALESCE(excluded.last_used_at, facet_scorecards.last_used_at),
               updated_at = excluded.updated_at",
            params![
                key.node_id,
                key.hardware_fingerprint,
                key.model_id,
                key.facet,
                key.task_tier.as_str(),
                alpha,
                beta,
                lat,
                tok_s,
                wh,
                total_runs as i64,
                escalations as i64,
                last_used,
                now,
            ],
        )
        .map_err(|e| format!("merge_remote_worker_facet_summaries failed: {e}"))?;
        merged += 1;
    }
    Ok(merged)
}
