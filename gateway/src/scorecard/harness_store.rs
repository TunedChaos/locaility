// gateway/src/scorecard/harness_store.rs
//! SQLite v4 persistence for `harness_scorecards`: empirical `(node_id,
//! hardware_fingerprint, model_id, harness_id, task_tier)` Beta posteriors
//! and EWMA telemetry across local and remote LAN worker nodes.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::MIN_POSTERIOR_PARAM;
use crate::clock;
use crate::selector::Tier;

pub const HARNESS_SCORECARDS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS harness_scorecards (
  node_id              TEXT    NOT NULL,
  hardware_fingerprint TEXT    NOT NULL,
  model_id             TEXT    NOT NULL,
  harness_id           TEXT    NOT NULL,
  task_tier            TEXT    NOT NULL CHECK (task_tier IN ('small', 'medium', 'large')),
  alpha                REAL    NOT NULL DEFAULT 2.0,
  beta                 REAL    NOT NULL DEFAULT 2.0,
  ewma_latency_ms      REAL    NOT NULL DEFAULT 0.0,
  ewma_tok_s           REAL    NOT NULL DEFAULT 0.0,
  ewma_wh              REAL    NOT NULL DEFAULT 0.0,
  total_runs           INTEGER NOT NULL DEFAULT 0,
  escalations          INTEGER NOT NULL DEFAULT 0,
  last_used_at         TEXT,
  updated_at           TEXT    NOT NULL,
  PRIMARY KEY (node_id, hardware_fingerprint, model_id, harness_id, task_tier)
);
CREATE INDEX IF NOT EXISTS idx_harness_scorecards_model_harness
  ON harness_scorecards (model_id, harness_id, task_tier);
";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HarnessScorecardKey {
    pub node_id: String,
    pub hardware_fingerprint: String,
    pub model_id: String,
    pub harness_id: String,
    pub task_tier: Tier,
}

impl HarnessScorecardKey {
    pub fn new(
        node_id: impl Into<String>,
        hardware_fingerprint: impl Into<String>,
        model_id: impl Into<String>,
        harness_id: impl Into<String>,
        task_tier: Tier,
    ) -> Self {
        let raw_node = node_id.into();
        let norm_node = if raw_node.trim().is_empty() {
            "local".to_string()
        } else {
            raw_node.trim().to_string()
        };
        Self {
            node_id: norm_node,
            hardware_fingerprint: hardware_fingerprint.into(),
            model_id: model_id.into(),
            harness_id: harness_id.into(),
            task_tier,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessScorecard {
    pub key: HarnessScorecardKey,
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

impl HarnessScorecard {
    pub fn posterior_mean(&self) -> f64 {
        let sum = self.alpha + self.beta;
        if !sum.is_finite() || sum <= 0.0 {
            0.5
        } else {
            (self.alpha / sum).clamp(0.0, 1.0)
        }
    }
}

pub fn migrate(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(HARNESS_SCORECARDS_SCHEMA)
        .map_err(|e| format!("harness_scorecards migration failed: {e}"))
}

fn row_to_card(row: &rusqlite::Row<'_>) -> rusqlite::Result<HarnessScorecard> {
    let tier_raw: String = row.get(4)?;
    Ok(HarnessScorecard {
        key: HarnessScorecardKey {
            node_id: row.get(0)?,
            hardware_fingerprint: row.get(1)?,
            model_id: row.get(2)?,
            harness_id: row.get(3)?,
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

pub fn get_harness_scorecard(
    conn: &Connection,
    key: &HarnessScorecardKey,
) -> Result<Option<HarnessScorecard>, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'harness_scorecards'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return Ok(None);
    }
    conn.query_row(
        "SELECT node_id, hardware_fingerprint, model_id, harness_id, task_tier,
                alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                total_runs, escalations, last_used_at, updated_at
         FROM harness_scorecards
         WHERE node_id = ?1 AND hardware_fingerprint = ?2 AND model_id = ?3
           AND harness_id = ?4 AND task_tier = ?5",
        params![
            key.node_id,
            key.hardware_fingerprint,
            key.model_id,
            key.harness_id,
            key.task_tier.as_str()
        ],
        row_to_card,
    )
    .optional()
    .map_err(|e| format!("get_harness_scorecard failed: {e}"))
}

pub fn load_harness_scorecards_for_tier(
    conn: &Connection,
    task_tier: Tier,
) -> Result<Vec<HarnessScorecard>, String> {
    let has_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'harness_scorecards'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_table == 0 {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, harness_id, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
                    total_runs, escalations, last_used_at, updated_at
             FROM harness_scorecards
             WHERE task_tier = ?1",
        )
        .map_err(|e| format!("prepare load_harness_scorecards_for_tier: {e}"))?;
    let rows = stmt
        .query_map(params![task_tier.as_str()], row_to_card)
        .map_err(|e| format!("query harness_scorecards: {e}"))?;
    Ok(rows.filter_map(Result::ok).collect())
}

fn blend_ewma(prev: f64, sample: Option<f64>, w: f64) -> f64 {
    let Some(v) = sample.filter(|x| x.is_finite() && *x >= 0.0) else {
        return prev.max(0.0);
    };
    if prev <= 0.0 || !prev.is_finite() {
        v
    } else {
        let a = w.clamp(0.05, 0.90);
        prev * (1.0 - a) + v * a
    }
}

#[allow(clippy::too_many_arguments)]
pub fn record_harness_outcome(
    conn: &Connection,
    key: &HarnessScorecardKey,
    passed: bool,
    escalated: bool,
    latency_ms: Option<f64>,
    tok_s: Option<f64>,
    wh: Option<f64>,
    ewma_alpha: f64,
) -> Result<HarnessScorecard, String> {
    migrate(conn)?;
    let now = clock::utc_now_iso();
    let prev = get_harness_scorecard(conn, key)?;
    let (mut alpha, mut beta, prev_lat, prev_tps, prev_wh, runs, esc) = match prev {
        Some(c) => (
            c.alpha,
            c.beta,
            c.ewma_latency_ms,
            c.ewma_tok_s,
            c.ewma_wh,
            c.total_runs,
            c.escalations,
        ),
        None => (2.0, 2.0, 0.0, 0.0, 0.0, 0, 0),
    };
    if passed && !escalated {
        alpha = (alpha + 1.0).min(120.0);
    } else {
        beta = (beta + 1.0).min(120.0);
    }
    let next_card = HarnessScorecard {
        key: key.clone(),
        alpha: alpha.max(MIN_POSTERIOR_PARAM),
        beta: beta.max(MIN_POSTERIOR_PARAM),
        ewma_latency_ms: blend_ewma(prev_lat, latency_ms, ewma_alpha),
        ewma_tok_s: blend_ewma(prev_tps, tok_s, ewma_alpha),
        ewma_wh: blend_ewma(prev_wh, wh, ewma_alpha),
        total_runs: runs.saturating_add(1),
        escalations: if escalated {
            esc.saturating_add(1)
        } else {
            esc
        },
        last_used_at: Some(now.clone()),
        updated_at: now,
    };

    conn.execute(
        "INSERT INTO harness_scorecards (
            node_id, hardware_fingerprint, model_id, harness_id, task_tier,
            alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh,
            total_runs, escalations, last_used_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(node_id, hardware_fingerprint, model_id, harness_id, task_tier) DO UPDATE SET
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
            next_card.key.node_id,
            next_card.key.hardware_fingerprint,
            next_card.key.model_id,
            next_card.key.harness_id,
            next_card.key.task_tier.as_str(),
            next_card.alpha,
            next_card.beta,
            next_card.ewma_latency_ms,
            next_card.ewma_tok_s,
            next_card.ewma_wh,
            next_card.total_runs as i64,
            next_card.escalations as i64,
            next_card.last_used_at,
            next_card.updated_at,
        ],
    )
    .map_err(|e| format!("upsert harness_scorecards failed: {e}"))?;

    Ok(next_card)
}
