// crates/locaility-domain/src/scorecard/cache.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! POSIX-`fcntl`-safe, stamp-coherent in-memory cache for `model_scorecards`,
//! `harness_scorecards`, `facet_scorecards`, and latest node wattages.
//!
//! Uses a persistent SQLite read-only connection per canonical `state_dir` and
//! probes `(dev, ino)` via `stat(2)` (`fs::metadata`) plus SQLite's own
//! `PRAGMA schema_version` + `PRAGMA data_version` (which inspects `.db-shm`
//! `WalIndexHdr` through SQLite's refcounted `unixInodeInfo` lock manager).
//! Never opens or closes raw `std::fs::File` descriptors on `.db`, `.db-wal`,
//! or `.db-shm`, preventing POSIX advisory `fcntl` lock cancellation across
//! in-process writer threads (`howtocorrupt.html` section 2.2).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use super::facet_store::{load_all_facet_scorecards, FacetScorecard, FacetScorecardKey};
use super::fingerprint::match_feasible_arms;
use super::harness_store::{load_all_harness_scorecards, HarnessScorecard, HarnessScorecardKey};
use super::joint_arm_store::{
    load_all_joint_arm_scorecards, JointArmScorecard, JointArmScorecardKey,
};
use super::store::{open_readonly, row_to_scorecard, table_exists, LoadScorecardsError};
use super::{FacetScorecardSummary, ModelScorecard, ScorecardKey, TierScorecardSummary};
use crate::selector::Tier;

/// Map of `(node_id, arm_fingerprint, model_id)` to `ModelScorecard`.
pub type ArmScorecardMap = BTreeMap<(String, String, String), ModelScorecard>;

const MAX_CACHED_STATE_DIRS: usize = 32;

/// Immutable reference-counted snapshot of scorecards and latest node wattages
/// for one `state_dir`.
#[derive(Debug)]
pub struct CachedScorecards {
    model_cards: BTreeMap<ScorecardKey, ModelScorecard>,
    harness_cards: BTreeMap<HarnessScorecardKey, HarnessScorecard>,
    facet_cards: BTreeMap<FacetScorecardKey, FacetScorecard>,
    joint_cards: BTreeMap<JointArmScorecardKey, JointArmScorecard>,
    latest_node_watts: BTreeMap<String, f64>,
}

impl CachedScorecards {
    pub fn get_model(&self, key: &ScorecardKey) -> Option<&ModelScorecard> {
        self.model_cards.get(key)
    }

    pub fn get_harness(&self, key: &HarnessScorecardKey) -> Option<&HarnessScorecard> {
        self.harness_cards.get(key)
    }

    pub fn get_facet(&self, key: &FacetScorecardKey) -> Option<&FacetScorecard> {
        self.facet_cards.get(key)
    }

    pub fn get_joint_arm(&self, key: &JointArmScorecardKey) -> Option<&JointArmScorecard> {
        self.joint_cards.get(key)
    }

    pub fn facet_cards(&self) -> &BTreeMap<FacetScorecardKey, FacetScorecard> {
        &self.facet_cards
    }

    pub fn live_watts(&self, node_id: &str) -> Option<f64> {
        self.latest_node_watts.get(node_id).copied()
    }

    pub fn match_arms(
        &self,
        node_base_fps: &BTreeMap<String, String>,
        tier: Tier,
        arm_triples: &[(String, String, String)],
    ) -> Result<ArmScorecardMap, LoadScorecardsError> {
        if arm_triples.is_empty() {
            return Ok(BTreeMap::new());
        }
        match_feasible_arms(self.model_cards.values(), node_base_fps, tier, arm_triples)
    }

    pub fn list_for_node(&self, node_id: &str, hardware_fingerprint: &str) -> Vec<ModelScorecard> {
        let fp = hardware_fingerprint.trim();
        self.model_cards
            .values()
            .filter(|c| {
                c.key.node_id == node_id
                    && (fp.is_empty() || c.key.hardware_fingerprint == fp)
                    && c.is_valid()
            })
            .cloned()
            .collect()
    }
}

struct PersistentReader {
    dev: u64,
    ino: u64,
    db_len: u64,
    schema_version: i64,
    data_version: i64,
    conn: rusqlite::Connection,
    snapshot: Arc<CachedScorecards>,
}

type DirSlot = Arc<Mutex<Option<PersistentReader>>>;

static CACHE: OnceLock<RwLock<HashMap<PathBuf, DirSlot>>> = OnceLock::new();

fn cache_map() -> &'static RwLock<HashMap<PathBuf, DirSlot>> {
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn canonical_state_key(state_dir: &Path) -> PathBuf {
    fs::canonicalize(state_dir).unwrap_or_else(|_| state_dir.to_path_buf())
}

#[cfg(unix)]
fn unix_dev_ino(meta: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn unix_dev_ino(_meta: &fs::Metadata) -> (u64, u64) {
    (0, 0)
}

fn slot_for_key(key: &Path) -> DirSlot {
    {
        let guard = cache_map().read().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.get(key) {
            return Arc::clone(slot);
        }
    }
    let mut guard = cache_map().write().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = guard.get(key) {
        return Arc::clone(slot);
    }
    if guard.len() >= MAX_CACHED_STATE_DIRS {
        guard.clear();
    }
    let slot = Arc::new(Mutex::new(None));
    guard.insert(key.to_path_buf(), Arc::clone(&slot));
    slot
}

/// Query `(schema_version, data_version)` on a SQLite connection.
/// Running `PRAGMA schema_version` first executes `OP_Transaction`, refreshing
/// the pager's `WalIndexHdr` view from `.db-shm` (and releasing the WAL read
/// lock immediately on completion) so `PRAGMA data_version` reflects every
/// external and in-process WAL commit, including in-place Frame 2+ overwrites.
fn read_sqlite_versions(conn: &rusqlite::Connection) -> Result<(i64, i64), String> {
    let sv: i64 = conn
        .query_row("PRAGMA schema_version", [], |r| r.get(0))
        .map_err(|e| format!("query schema_version failed: {e}"))?;
    let dv: i64 = conn
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .map_err(|e| format!("query data_version failed: {e}"))?;
    Ok((sv, dv))
}

fn load_all_model_scorecards(
    conn: &rusqlite::Connection,
) -> Result<BTreeMap<ScorecardKey, ModelScorecard>, String> {
    if !table_exists(conn)? {
        return Ok(BTreeMap::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT node_id, hardware_fingerprint, model_id, task_tier,
                    alpha, beta, ewma_latency_ms, ewma_tok_s, ewma_wh, ewma_cloud_reviews,
                    total_runs, escalations, is_seeded, prior_source, last_used_at, updated_at
             FROM model_scorecards",
        )
        .map_err(|e| format!("prepare model_scorecards failed: {e}"))?;
    let rows = stmt
        .query_map([], row_to_scorecard)
        .map_err(|e| format!("query model_scorecards failed: {e}"))?;
    let mut out = BTreeMap::new();
    for item in rows {
        let card = item.map_err(|e| format!("row decode failed: {e}"))?;
        out.insert(card.key.clone(), card);
    }
    Ok(out)
}

fn load_latest_node_watts(conn: &rusqlite::Connection) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    if let Ok(Some(w)) = conn.query_row(
        "SELECT COALESCE(wall_w, total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
         FROM energy_samples ORDER BY ts DESC LIMIT 1",
        [],
        |r| r.get::<_, Option<f64>>(0),
    ) {
        if w.is_finite() && w > 0.0 {
            out.insert("local".to_string(), w);
        }
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT n.node, COALESCE(n.wall_w, n.total_w, n.gpu_w + COALESCE(n.cpu_w, 0.0), n.gpu_w, n.cpu_w)
         FROM node_energy_samples n
         INNER JOIN (SELECT node, MAX(ts) AS max_ts FROM node_energy_samples GROUP BY node) m
           ON n.node = m.node AND n.ts = m.max_ts",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<f64>>(1)?))
        }) {
            for (node, w_opt) in rows.flatten() {
                if let Some(w) = w_opt.filter(|v| v.is_finite() && *v > 0.0) {
                    out.insert(node, w);
                }
            }
        }
    }
    out
}

fn load_snapshot_from_conn(conn: &rusqlite::Connection) -> Result<Arc<CachedScorecards>, String> {
    let model_cards = load_all_model_scorecards(conn)?;
    let harness_cards = load_all_harness_scorecards(conn)?;
    let facet_cards = load_all_facet_scorecards(conn)?;
    let joint_cards = load_all_joint_arm_scorecards(conn)?;
    let latest_node_watts = load_latest_node_watts(conn);
    Ok(Arc::new(CachedScorecards {
        model_cards,
        harness_cards,
        facet_cards,
        joint_cards,
        latest_node_watts,
    }))
}

/// Obtain an immutable `Arc<CachedScorecards>` snapshot for `state_dir`,
/// validating `(dev, ino)` via `stat(2)` and `(schema_version, data_version)`
/// on a persistent SQLite reader connection and reloading rows only on change.
pub fn snapshot_cached(
    state_dir: &Path,
) -> Result<Option<Arc<CachedScorecards>>, LoadScorecardsError> {
    let key = canonical_state_key(state_dir);
    let db_path = key.join("locaility.db");
    if !db_path.exists() {
        invalidate_state_dir(&key);
        return Ok(None);
    }
    let meta = fs::metadata(&db_path).map_err(|e| {
        LoadScorecardsError::StoreError(format!("cannot stat {}: {e}", db_path.display()))
    })?;
    if !meta.is_file() {
        return Err(LoadScorecardsError::StoreError(format!(
            "{} is not a regular SQLite file",
            db_path.display()
        )));
    }
    let (dev, ino) = unix_dev_ino(&meta);
    let db_len = meta.len();

    let slot = slot_for_key(&key);
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());

    if let Some(reader) = guard.as_mut() {
        if reader.dev == dev && reader.ino == ino {
            match read_sqlite_versions(&reader.conn) {
                Ok((sv, dv)) => {
                    if sv == reader.schema_version
                        && dv == reader.data_version
                        && db_len == reader.db_len
                    {
                        return Ok(Some(Arc::clone(&reader.snapshot)));
                    }
                    let snap = load_snapshot_from_conn(&reader.conn)
                        .map_err(LoadScorecardsError::StoreError)?;
                    let (sv2, dv2) = read_sqlite_versions(&reader.conn).unwrap_or((sv, dv));
                    reader.schema_version = sv2;
                    reader.data_version = dv2;
                    reader.db_len = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(db_len);
                    reader.snapshot = Arc::clone(&snap);
                    return Ok(Some(snap));
                }
                Err(_) => {
                    *guard = None;
                }
            }
        } else {
            *guard = None;
        }
    }

    let Some(conn) = open_readonly(&key).map_err(LoadScorecardsError::StoreError)? else {
        *guard = None;
        return Ok(None);
    };
    let snap = load_snapshot_from_conn(&conn).map_err(LoadScorecardsError::StoreError)?;
    let (sv, dv) = read_sqlite_versions(&conn).map_err(LoadScorecardsError::StoreError)?;
    let cur_len = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(db_len);
    *guard = Some(PersistentReader {
        dev,
        ino,
        db_len: cur_len,
        schema_version: sv,
        data_version: dv,
        conn,
        snapshot: Arc::clone(&snap),
    });
    Ok(Some(snap))
}

/// Evict cached scorecards (and close the pooled SQLite reader via SQLite's
/// refcounted `unixClose`) for `state_dir` after an in-process mutation or reset.
pub fn invalidate_state_dir(state_dir: &Path) {
    let key = canonical_state_key(state_dir);
    let removed = {
        let mut guard = cache_map().write().unwrap_or_else(|e| e.into_inner());
        let a = guard.remove(&key);
        let b = guard.remove(state_dir);
        (a, b)
    };
    if let Some(slot) = removed.0 {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    if let Some(slot) = removed.1 {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Clear all cached state directories.
#[allow(dead_code)]
pub fn clear_all_caches() {
    let drained: Vec<DirSlot> = {
        let mut guard = cache_map().write().unwrap_or_else(|e| e.into_inner());
        guard.drain().map(|(_, v)| v).collect()
    };
    for slot in drained {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Load feasible arm scorecards from memory (or refresh once from SQLite on version change).
#[cfg_attr(not(test), allow(dead_code))]
pub fn load_for_feasible_arms_cached(
    state_dir: &Path,
    node_base_fps: &BTreeMap<String, String>,
    tier: Tier,
    arm_triples: &[(String, String, String)],
) -> Result<Option<ArmScorecardMap>, LoadScorecardsError> {
    let Some(snap) = snapshot_cached(state_dir)? else {
        return Ok(None);
    };
    snap.match_arms(node_base_fps, tier, arm_triples).map(Some)
}

/// Fetch one `ModelScorecard` by exact key from the version-validated cache.
#[cfg_attr(not(test), allow(dead_code))]
pub fn get_scorecard_cached(
    state_dir: &Path,
    key: &ScorecardKey,
) -> Result<Option<ModelScorecard>, LoadScorecardsError> {
    let Some(snap) = snapshot_cached(state_dir)? else {
        return Ok(None);
    };
    Ok(snap.get_model(key).cloned())
}

/// Fetch one `HarnessScorecard` by exact key from the version-validated cache.
#[cfg_attr(not(test), allow(dead_code))]
pub fn get_harness_scorecard_cached(
    state_dir: &Path,
    key: &HarnessScorecardKey,
) -> Result<Option<HarnessScorecard>, LoadScorecardsError> {
    let Some(snap) = snapshot_cached(state_dir)? else {
        return Ok(None);
    };
    Ok(snap.get_harness(key).cloned())
}

/// Build top `per_tier_limit` summaries per `task_tier` for `node_id` and `hardware_fingerprint`
/// directly from the version-validated cache (zero `spawn_blocking` on worker `/health`).
pub fn top_summaries_for_node_cached(
    state_dir: &Path,
    node_id: &str,
    hardware_fingerprint: &str,
    per_tier_limit: usize,
) -> Vec<TierScorecardSummary> {
    if per_tier_limit == 0 {
        return Vec::new();
    }
    let Ok(Some(snap)) = snapshot_cached(state_dir) else {
        return Vec::new();
    };
    let mut by_tier: BTreeMap<Tier, Vec<&ModelScorecard>> = BTreeMap::new();
    for card in snap.model_cards.values() {
        if card.key.node_id == node_id
            && card.key.hardware_fingerprint == hardware_fingerprint
            && card.is_valid()
            && (card.is_seeded || card.total_runs > 0)
        {
            by_tier.entry(card.key.task_tier).or_default().push(card);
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
    out
}

/// Build top `per_facet_limit` specialty/media facet summaries per `(facet, task_tier)`
/// for `node_id` and `hardware_fingerprint` (including `:mode:runtime` arm suffixes).
pub fn top_facet_summaries_for_node_cached(
    state_dir: &Path,
    node_id: &str,
    hardware_fingerprint: &str,
    per_facet_limit: usize,
) -> Vec<FacetScorecardSummary> {
    if per_facet_limit == 0 {
        return Vec::new();
    }
    let Ok(Some(snap)) = snapshot_cached(state_dir) else {
        return Vec::new();
    };
    let fp_prefix = format!("{hardware_fingerprint}:");
    let mut by_facet: BTreeMap<(String, Tier), Vec<&FacetScorecard>> = BTreeMap::new();
    for card in snap.facet_cards.values() {
        if card.key.node_id == node_id
            && card.total_runs > 0
            && card.alpha.is_finite()
            && card.beta.is_finite()
            && card.alpha > 0.0
            && card.beta > 0.0
            && (card.key.hardware_fingerprint == hardware_fingerprint
                || card.key.hardware_fingerprint.starts_with(&fp_prefix))
        {
            by_facet
                .entry((card.key.facet.clone(), card.key.task_tier))
                .or_default()
                .push(card);
        }
    }
    let mut out = Vec::new();
    for ((facet, tier), mut cards) in by_facet {
        cards.sort_by(|a, b| {
            b.posterior_mean()
                .total_cmp(&a.posterior_mean())
                .then_with(|| b.ewma_tok_s.total_cmp(&a.ewma_tok_s))
                .then_with(|| a.key.model_id.cmp(&b.key.model_id))
        });
        let mut seen_models = std::collections::BTreeSet::new();
        for c in cards {
            if !seen_models.insert(c.key.model_id.as_str()) {
                continue;
            }
            if seen_models.len() > per_facet_limit {
                break;
            }
            if out.len() >= 32 {
                return out;
            }
            out.push(FacetScorecardSummary {
                facet: facet.clone(),
                task_tier: tier,
                model_id: c.key.model_id.clone(),
                alpha: (c.alpha * 1000.0).round() / 1000.0,
                beta: (c.beta * 1000.0).round() / 1000.0,
                mean_p_success: (c.posterior_mean() * 1000.0).round() / 1000.0,
                ewma_latency_ms: (c.ewma_latency_ms * 10.0).round() / 10.0,
                ewma_tok_s: (c.ewma_tok_s * 10.0).round() / 10.0,
                ewma_wh: (c.ewma_wh * 10_000.0).round() / 10_000.0,
                total_runs: c.total_runs,
            });
        }
    }
    out
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
