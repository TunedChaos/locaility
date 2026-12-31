// gateway/src/scorecard/store.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! SQLite persistence, idempotent migration, atomic upserts, and queries for `model_scorecards`.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{params, Connection, OpenFlags};

use super::{
    update_beta_posterior, update_ewma, ModelScorecard, ScorecardKey, TaskOutcome,
    TierScorecardSummary, DEFAULT_PRIOR_STRENGTH, MIN_POSTERIOR_PARAM,
};
use crate::clock;
use crate::config::RouterConfig;
use crate::selector::Tier;

/// Normative DDL for `model_scorecards` inside `<state_dir>/locaility.db`.
/// Column order matches `docs/interface-contract.json` (`databases["locaility.db"].tables.model_scorecards`).
pub const MODEL_SCORECARDS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS model_scorecards (
  node_id              TEXT    NOT NULL,
  hardware_fingerprint TEXT    NOT NULL,
  model_id             TEXT    NOT NULL,
  task_tier            TEXT    NOT NULL CHECK (task_tier IN ('small', 'medium', 'large')),
  alpha                REAL    NOT NULL DEFAULT 2.5,
  beta                 REAL    NOT NULL DEFAULT 2.5,
  ewma_latency_ms      REAL    NOT NULL DEFAULT 0.0,
  ewma_tok_s           REAL    NOT NULL DEFAULT 0.0,
  ewma_wh              REAL    NOT NULL DEFAULT 0.0,
  ewma_cloud_reviews   REAL    NOT NULL DEFAULT 0.0,
  total_runs           INTEGER NOT NULL DEFAULT 0,
  escalations          INTEGER NOT NULL DEFAULT 0,
  is_seeded            INTEGER NOT NULL DEFAULT 0,
  prior_source         TEXT    NOT NULL DEFAULT 'none',
  last_used_at         TEXT,
  updated_at           TEXT    NOT NULL,
  execution_mode       TEXT    NOT NULL DEFAULT 'gpu',
  PRIMARY KEY (node_id, hardware_fingerprint, model_id, task_tier)
);
CREATE INDEX IF NOT EXISTS idx_scorecards_node_tier
  ON model_scorecards (node_id, task_tier);
CREATE INDEX IF NOT EXISTS idx_scorecards_model
  ON model_scorecards (model_id, last_used_at);
";

fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.prepare(&format!("PRAGMA table_info({table})"))
        .and_then(|mut st| {
            let cols: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect();
            Ok(cols.iter().any(|c| c == column))
        })
        .unwrap_or(false)
}

/// Idempotent additive migration for `model_scorecards`, invoked from `schema::migrate_usage_db`.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(MODEL_SCORECARDS_SCHEMA)
        .map_err(|e| format!("model_scorecards migration failed: {e}"))?;
    for (col, ddl) in [
        ("ewma_wh", "REAL NOT NULL DEFAULT 0.0"),
        ("ewma_cloud_reviews", "REAL NOT NULL DEFAULT 0.0"),
        ("escalations", "INTEGER NOT NULL DEFAULT 0"),
        ("is_seeded", "INTEGER NOT NULL DEFAULT 0"),
        ("prior_source", "TEXT NOT NULL DEFAULT 'none'"),
        ("last_used_at", "TEXT"),
        ("execution_mode", "TEXT NOT NULL DEFAULT 'gpu'"),
    ] {
        if !has_column(conn, "model_scorecards", col) {
            conn.execute(
                &format!("ALTER TABLE model_scorecards ADD COLUMN {col} {ddl}"),
                [],
            )
            .map_err(|e| format!("model_scorecards migration add {col}: {e}"))?;
        }
    }
    Ok(())
}

/// Open `<state_dir>/locaility.db` read-write with standard LocAIlity WAL and busy-timeout pragmas.
pub fn open_readwrite(state_dir: &Path) -> Result<Connection, String> {
    std::fs::create_dir_all(state_dir)
        .map_err(|e| format!("cannot create state dir {}: {e}", state_dir.display()))?;
    let path = state_dir.join("locaility.db");
    let conn =
        Connection::open(&path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mode: String = conn
        .pragma_update_and_check(None, "journal_mode", "wal", |row| row.get(0))
        .map_err(|e| format!("pragma journal_mode failed: {e}"))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(format!("journal_mode is {mode} after requesting wal"));
    }
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -2000;
         PRAGMA mmap_size = 0;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|e| format!("pragma batch failed: {e}"))?;
    migrate(&conn)?;
    super::harness_store::migrate(&conn)?;
    Ok(conn)
}

/// Open `<state_dir>/locaility.db` read-only for non-mutating routing queries.
/// Returns `Ok(None)` when the database file does not exist yet (cold start),
/// and `Err(...)` if the path exists as a directory or unreadable/corrupt file.
pub fn open_readonly(state_dir: &Path) -> Result<Option<Connection>, String> {
    let path = state_dir.join("locaility.db");
    if !path.exists() {
        return Ok(None);
    }
    if !path.is_file() {
        return Err(format!("{} is not a regular SQLite file", path.display()));
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    conn.execute_batch("PRAGMA busy_timeout = 2000; PRAGMA mmap_size = 0;")
        .map_err(|e| format!("readonly pragma failed: {e}"))?;
    // Probe sqlite_master immediately so corrupt files surface as StoreError.
    let _: i64 = conn
        .query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))
        .map_err(|e| format!("sqlite_master probe failed: {e}"))?;
    Ok(Some(conn))
}

pub(super) fn table_exists(conn: &Connection) -> Result<bool, String> {
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'model_scorecards'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("sqlite_master query failed: {e}"))?;
    Ok(n > 0)
}

pub(super) fn row_to_scorecard(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModelScorecard> {
    let node_id: String = row.get(0)?;
    let hardware_fingerprint: String = row.get(1)?;
    let model_id: String = row.get(2)?;
    let tier_raw: String = row.get(3)?;
    let task_tier = Tier::parse(&tier_raw).unwrap_or(Tier::Medium);
    Ok(ModelScorecard {
        key: ScorecardKey {
            node_id,
            hardware_fingerprint,
            model_id,
            task_tier,
        },
        alpha: row.get::<_, Option<f64>>(4)?.unwrap_or(f64::NAN),
        beta: row.get::<_, Option<f64>>(5)?.unwrap_or(f64::NAN),
        ewma_latency_ms: row.get::<_, Option<f64>>(6)?.unwrap_or(f64::NAN),
        ewma_tok_s: row.get::<_, Option<f64>>(7)?.unwrap_or(f64::NAN),
        ewma_wh: row.get::<_, Option<f64>>(8)?.unwrap_or(f64::NAN),
        ewma_cloud_reviews: row.get::<_, Option<f64>>(9)?.unwrap_or(f64::NAN),
        total_runs: row.get::<_, i64>(10)?.max(0) as u64,
        escalations: row.get::<_, i64>(11)?.max(0) as u64,
        is_seeded: row.get::<_, i64>(12)? != 0,
        prior_source: row.get(13)?,
        last_used_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

/// Failure modes surfaced during Tier 2 scorecard lookup so `bandit.rs` emits
/// the exact Tier 3 failover reason code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadScorecardsError {
    StoreError(String),
    InvalidPosterior(String),
    StaleHardware,
}

/// Load scorecards matching `(node_id, current_fingerprint, model_id, tier)` for
/// feasible `(node, model)` pairs. Detects corrupt parameters and stale hardware fingerprints.
#[cfg(test)]
pub fn load_for_feasible(
    conn: &Connection,
    node_fingerprints: &BTreeMap<String, String>,
    tier: Tier,
    feasible_pairs: &[(String, String)],
) -> Result<BTreeMap<(String, String), ModelScorecard>, LoadScorecardsError> {
    if feasible_pairs.is_empty() {
        return Ok(BTreeMap::new());
    }
    if !table_exists(conn).map_err(LoadScorecardsError::StoreError)? {
        return Ok(BTreeMap::new());
    }

    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh, ewma_cloud_reviews,
                    total_runs, escalations, is_seeded, prior_source, last_used_at, updated_at
             FROM model_scorecards
             WHERE task_tier = ?1",
        )
        .map_err(|e| LoadScorecardsError::StoreError(format!("prepare scorecards failed: {e}")))?;

    let rows = stmt
        .query_map(params![tier.as_str()], row_to_scorecard)
        .map_err(|e| LoadScorecardsError::StoreError(format!("query scorecards failed: {e}")))?;

    let mut matched: BTreeMap<(String, String), ModelScorecard> = BTreeMap::new();
    let mut saw_stale_for_feasible = false;

    for item in rows {
        let card =
            item.map_err(|e| LoadScorecardsError::StoreError(format!("row decode failed: {e}")))?;
        let pair = (card.key.node_id.clone(), card.key.model_id.clone());
        if !feasible_pairs.iter().any(|p| p == &pair) {
            continue;
        }
        let Some(expected_fp) = node_fingerprints.get(&card.key.node_id) else {
            continue;
        };
        if &card.key.hardware_fingerprint == expected_fp {
            if !card.is_valid() {
                return Err(LoadScorecardsError::InvalidPosterior(format!(
                    "invalid posterior on ({}, {}): alpha={}, beta={}",
                    card.key.node_id, card.key.model_id, card.alpha, card.beta
                )));
            }
            matched.insert(pair, card);
        } else {
            saw_stale_for_feasible = true;
        }
    }

    if matched.is_empty() && saw_stale_for_feasible {
        return Err(LoadScorecardsError::StaleHardware);
    }
    Ok(matched)
}

/// Fetch one scorecard by exact key if present.
pub fn get_scorecard(
    conn: &Connection,
    key: &ScorecardKey,
) -> Result<Option<ModelScorecard>, String> {
    if !table_exists(conn)? {
        return Ok(None);
    }
    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh, ewma_cloud_reviews,
                    total_runs, escalations, is_seeded, prior_source, last_used_at, updated_at
             FROM model_scorecards
             WHERE node_id = ?1 AND hardware_fingerprint = ?2 AND model_id = ?3 AND task_tier = ?4",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query(params![
            key.node_id,
            key.hardware_fingerprint,
            key.model_id,
            key.task_tier.as_str()
        ])
        .map_err(|e| e.to_string())?;
    match rows.next().map_err(|e| e.to_string())? {
        Some(r) => row_to_scorecard(r).map(Some).map_err(|e| e.to_string()),
        None => Ok(None),
    }
}

fn upsert_card(conn: &Connection, card: &ModelScorecard) -> Result<(), String> {
    conn.execute(
        "INSERT INTO model_scorecards (
           node_id, hardware_fingerprint, model_id, task_tier,
           alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh, ewma_cloud_reviews,
           total_runs, escalations, is_seeded, prior_source, last_used_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(node_id, hardware_fingerprint, model_id, task_tier) DO UPDATE SET
           alpha = excluded.alpha,
           beta = excluded.beta,
           ewma_latency_ms = excluded.ewma_latency_ms,
           ewma_tok_s = excluded.ewma_tok_s,
           ewma_wh = excluded.ewma_wh,
           ewma_cloud_reviews = excluded.ewma_cloud_reviews,
           total_runs = excluded.total_runs,
           escalations = excluded.escalations,
           is_seeded = excluded.is_seeded,
           prior_source = excluded.prior_source,
           last_used_at = excluded.last_used_at,
           updated_at = excluded.updated_at",
        params![
            card.key.node_id,
            card.key.hardware_fingerprint,
            card.key.model_id,
            card.key.task_tier.as_str(),
            card.alpha,
            card.beta,
            card.ewma_latency_ms,
            card.ewma_tok_s,
            card.ewma_wh,
            card.ewma_cloud_reviews,
            card.total_runs as i64,
            card.escalations as i64,
            i64::from(card.is_seeded),
            card.prior_source,
            card.last_used_at,
            card.updated_at,
        ],
    )
    .map_err(|e| format!("scorecard upsert failed: {e}"))?;
    Ok(())
}

/// Seed a weak prior row only if no row exists yet for `card.key` (never overwrites real runs).
pub fn seed_prior_if_absent(conn: &Connection, card: &ModelScorecard) -> Result<bool, String> {
    migrate(conn)?;
    if !card.is_valid() {
        return Err("refusing to seed invalid prior scorecard".to_string());
    }
    let inserted = conn
        .execute(
            "INSERT OR IGNORE INTO model_scorecards (
               node_id, hardware_fingerprint, model_id, task_tier,
               alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh, ewma_cloud_reviews,
               total_runs, escalations, is_seeded, prior_source, last_used_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                card.key.node_id,
                card.key.hardware_fingerprint,
                card.key.model_id,
                card.key.task_tier.as_str(),
                card.alpha,
                card.beta,
                card.ewma_latency_ms,
                card.ewma_tok_s,
                card.ewma_wh,
                card.ewma_cloud_reviews,
                card.total_runs as i64,
                card.escalations as i64,
                i64::from(card.is_seeded),
                card.prior_source,
                card.last_used_at,
                card.updated_at,
            ],
        )
        .map_err(|e| format!("seed_prior_if_absent failed: {e}"))?;
    Ok(inserted > 0)
}

/// Atomically apply one observed `TaskOutcome` with proportional non-stationarity decay
/// (`alpha + beta <= router_cfg.max_effective_samples`) inside a SQLite savepoint.
pub fn apply_task_outcome(
    conn: &Connection,
    outcome: &TaskOutcome,
    router_cfg: &RouterConfig,
) -> Result<ModelScorecard, String> {
    migrate(conn)?;
    conn.execute_batch("SAVEPOINT scorecard_outcome")
        .map_err(|e| format!("savepoint start failed: {e}"))?;

    let res = (|| -> Result<ModelScorecard, String> {
        let now = clock::utc_now_iso();
        let existing = get_scorecard(conn, &outcome.key)?;
        let (base, had_runs) = match existing {
            Some(c) if c.is_valid() => {
                let hr = c.total_runs > 0;
                (c, hr)
            }
            _ => (
                ModelScorecard::ephemeral_neutral_prior(
                    outcome.key.clone(),
                    router_cfg.prior_strength,
                    &now,
                ),
                false,
            ),
        };

        let success = outcome.local_passed && !outcome.escalated_to_cloud;
        let (alpha, beta) = update_beta_posterior(
            base.alpha,
            base.beta,
            success,
            router_cfg.max_effective_samples,
        );
        let ewma_w = router_cfg.ewma_alpha;
        let updated = ModelScorecard {
            key: outcome.key.clone(),
            alpha,
            beta,
            ewma_latency_ms: update_ewma(
                base.ewma_latency_ms,
                outcome.latency_ms,
                ewma_w,
                had_runs && base.ewma_latency_ms > 0.0,
            ),
            ewma_tok_s: update_ewma(
                base.ewma_tok_s,
                outcome.tok_s,
                ewma_w,
                had_runs && base.ewma_tok_s > 0.0,
            ),
            ewma_wh: update_ewma(base.ewma_wh, outcome.measured_wh, ewma_w, had_runs),
            ewma_cloud_reviews: update_ewma(
                base.ewma_cloud_reviews,
                Some(outcome.cloud_reviews as f64),
                ewma_w,
                had_runs,
            ),
            total_runs: base.total_runs.saturating_add(1),
            escalations: base
                .escalations
                .saturating_add(u64::from(outcome.escalated_to_cloud)),
            is_seeded: base.is_seeded || outcome.is_bootstrap_seed,
            prior_source: outcome.prior_source.clone().unwrap_or_else(|| {
                if outcome.is_bootstrap_seed {
                    "bootstrap_bench".to_string()
                } else if base.prior_source == "ephemeral_neutral" || base.prior_source == "none" {
                    "online".to_string()
                } else {
                    base.prior_source.clone()
                }
            }),
            last_used_at: Some(now.clone()),
            updated_at: now,
        };
        upsert_card(conn, &updated)?;
        Ok(updated)
    })();

    match res {
        Ok(card) => {
            conn.execute_batch("RELEASE SAVEPOINT scorecard_outcome")
                .map_err(|e| format!("savepoint release failed: {e}"))?;
            Ok(card)
        }
        Err(e) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT scorecard_outcome; RELEASE SAVEPOINT scorecard_outcome;",
            );
            Err(e)
        }
    }
}

/// Update EWMA telemetry for an intermediate fix-loop retry round (`rounds > 1`)
/// without inflating `total_runs` or `alpha`.
pub fn record_retry_telemetry(
    conn: &Connection,
    key: &ScorecardKey,
    latency_ms: Option<f64>,
    tok_s: Option<f64>,
    measured_wh: Option<f64>,
    router_cfg: &RouterConfig,
) -> Result<(), String> {
    let Some(mut card) = get_scorecard(conn, key)? else {
        return Ok(());
    };
    if !card.is_valid() {
        return Ok(());
    }
    let w = router_cfg.ewma_alpha;
    card.ewma_latency_ms = update_ewma(
        card.ewma_latency_ms,
        latency_ms,
        w,
        card.ewma_latency_ms > 0.0,
    );
    card.ewma_tok_s = update_ewma(card.ewma_tok_s, tok_s, w, card.ewma_tok_s > 0.0);
    card.ewma_wh = update_ewma(card.ewma_wh, measured_wh, w, card.total_runs > 0);
    card.updated_at = clock::utc_now_iso();
    upsert_card(conn, &card)
}

/// Attribute a recorded `cloud_usage` review or escalation back to the local model
/// that executed `task_id`, converting a provisional round-1 pass into an escalation failure.
pub fn record_retroactive_cloud_feedback(
    conn: &Connection,
    key: &ScorecardKey,
    cloud_reviews: u32,
    escalated: bool,
    router_cfg: &RouterConfig,
) -> Result<bool, String> {
    migrate(conn)?;
    conn.execute_batch("SAVEPOINT scorecard_cloud")
        .map_err(|e| format!("savepoint start failed: {e}"))?;

    let res = (|| -> Result<bool, String> {
        let Some(mut card) = get_scorecard(conn, key)? else {
            return Ok(false);
        };
        if !card.is_valid() {
            return Ok(false);
        }
        if escalated {
            // Undo provisional +1.0 alpha (down to half-prior floor) and add +1.0 beta failure.
            let floor = (0.25 * DEFAULT_PRIOR_STRENGTH).max(MIN_POSTERIOR_PARAM);
            let a = (card.alpha - 1.0).max(floor);
            let mut b = card.beta + 1.0;
            let mut a_final = a;
            let cap = router_cfg.max_effective_samples.max(10.0);
            if a_final + b > cap {
                let scale = cap / (a_final + b);
                a_final = (a_final * scale).max(MIN_POSTERIOR_PARAM);
                b = (b * scale).max(MIN_POSTERIOR_PARAM);
            }
            card.alpha = a_final;
            card.beta = b;
            card.escalations = card.escalations.saturating_add(1);
        }
        if cloud_reviews > 0 {
            card.ewma_cloud_reviews = update_ewma(
                card.ewma_cloud_reviews,
                Some(cloud_reviews as f64),
                router_cfg.ewma_alpha,
                card.total_runs > 0,
            );
        }
        card.updated_at = clock::utc_now_iso();
        upsert_card(conn, &card)?;
        Ok(true)
    })();

    match res {
        Ok(changed) => {
            conn.execute_batch("RELEASE SAVEPOINT scorecard_cloud")
                .map_err(|e| format!("savepoint release failed: {e}"))?;
            Ok(changed)
        }
        Err(e) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT scorecard_cloud; RELEASE SAVEPOINT scorecard_cloud;",
            );
            Err(e)
        }
    }
}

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
                // Combine worker completions with coordinator-known escalations.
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
