// gateway/src/scorecard/cache.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Stamp-coherent in-memory cache for `model_scorecards`, `harness_scorecards`,
//! and latest node wattages.
//!
//! Reads SQLite header change counters, WAL headers/tails, and the 96-byte
//! `.db-shm` `WalIndexHdr` (`iChange`, `mxFrame`, `aCksum`) so both in-process
//! writes and out-of-process CLI commits (including same-millisecond in-place
//! WAL Frame 2+ overwrites after a passive checkpoint) are detected cleanly.
//! Routing callers acquire an `Arc<CachedScorecards>` once per decision (`O(1)`
//! stamp check, zero deep map clones inside `models * harnesses` loops).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::SystemTime;

use super::facet_store::{load_all_facet_scorecards, FacetScorecard, FacetScorecardKey};
use super::fingerprint::match_feasible_arms;
use super::harness_store::{load_all_harness_scorecards, HarnessScorecard, HarnessScorecardKey};
use super::store::{open_readonly, row_to_scorecard, table_exists, LoadScorecardsError};
use super::{ModelScorecard, ScorecardKey, TierScorecardSummary};
use crate::selector::Tier;

/// Map of `(node_id, arm_fingerprint, model_id)` to `ModelScorecard`.
pub type ArmScorecardMap = BTreeMap<(String, String, String), ModelScorecard>;

const MAX_CACHED_STATE_DIRS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
struct DbFileStamp {
    dev: u64,
    ino: u64,
    db_len: u64,
    db_mtime: Option<SystemTime>,
    db_hdr32: [u8; 32],
    wal_present: bool,
    wal_len: u64,
    wal_mtime: Option<SystemTime>,
    wal_hdr32: [u8; 32],
    wal_tail8: [u8; 8],
    shm_present: bool,
    shm_hdr96: [u8; 96],
}

/// Immutable reference-counted snapshot of scorecards and latest node wattages
/// for one `state_dir`.
#[derive(Debug)]
pub struct CachedScorecards {
    stamp: DbFileStamp,
    model_cards: BTreeMap<ScorecardKey, ModelScorecard>,
    harness_cards: BTreeMap<HarnessScorecardKey, HarnessScorecard>,
    facet_cards: BTreeMap<FacetScorecardKey, FacetScorecard>,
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

static CACHE: OnceLock<RwLock<HashMap<PathBuf, Arc<CachedScorecards>>>> = OnceLock::new();

fn cache_map() -> &'static RwLock<HashMap<PathBuf, Arc<CachedScorecards>>> {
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

fn probe_db_stamp(state_dir: &Path) -> Result<Option<DbFileStamp>, LoadScorecardsError> {
    let db_path = state_dir.join("locaility.db");
    if !db_path.exists() {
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
    let mut db_hdr32 = [0u8; 32];
    if meta.len() > 0 {
        let mut f = File::open(&db_path).map_err(|e| {
            LoadScorecardsError::StoreError(format!("cannot open {}: {e}", db_path.display()))
        })?;
        let _ = f.read(&mut db_hdr32).map_err(|e| {
            LoadScorecardsError::StoreError(format!("cannot read {}: {e}", db_path.display()))
        })?;
    }

    let wal_path = state_dir.join("locaility.db-wal");
    let mut wal_present = false;
    let mut wal_len = 0u64;
    let mut wal_mtime = None;
    let mut wal_hdr32 = [0u8; 32];
    let mut wal_tail8 = [0u8; 8];
    if let Ok(wmeta) = fs::metadata(&wal_path) {
        if wmeta.is_file() {
            wal_present = true;
            wal_len = wmeta.len();
            wal_mtime = wmeta.modified().ok();
            if wal_len > 0 {
                if let Ok(mut wf) = File::open(&wal_path) {
                    let _ = wf.read(&mut wal_hdr32);
                    if wal_len >= 40 && wf.seek(SeekFrom::End(-8)).is_ok() {
                        let _ = wf.read_exact(&mut wal_tail8);
                    }
                }
            }
        }
    }

    // Read both 48-byte copies of SQLite's WalIndexHdr from `locaility.db-shm`
    // (`iChange`, `mxFrame`, and `aCksum` update on every WAL commit even when
    // overwriting pre-allocated frames in place after a PASSIVE checkpoint).
    let shm_path = state_dir.join("locaility.db-shm");
    let mut shm_present = false;
    let mut shm_hdr96 = [0u8; 96];
    if let Ok(mut sf) = File::open(&shm_path) {
        shm_present = true;
        let _ = sf.read(&mut shm_hdr96);
    }

    Ok(Some(DbFileStamp {
        dev,
        ino,
        db_len: meta.len(),
        db_mtime: meta.modified().ok(),
        db_hdr32,
        wal_present,
        wal_len,
        wal_mtime,
        wal_hdr32,
        wal_tail8,
        shm_present,
        shm_hdr96,
    }))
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

/// Obtain an immutable `Arc<CachedScorecards>` snapshot for `state_dir`,
/// probing the file stamp once and reloading from SQLite only on stamp change.
pub fn snapshot_cached(
    state_dir: &Path,
) -> Result<Option<Arc<CachedScorecards>>, LoadScorecardsError> {
    let key = canonical_state_key(state_dir);
    let Some(stamp) = probe_db_stamp(&key)? else {
        invalidate_state_dir(&key);
        return Ok(None);
    };

    {
        let guard = cache_map().read().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get(&key) {
            if entry.stamp == stamp {
                return Ok(Some(Arc::clone(entry)));
            }
        }
    }

    let Some(conn) = open_readonly(&key).map_err(LoadScorecardsError::StoreError)? else {
        invalidate_state_dir(&key);
        return Ok(None);
    };
    let model_cards = load_all_model_scorecards(&conn).map_err(LoadScorecardsError::StoreError)?;
    let harness_cards =
        load_all_harness_scorecards(&conn).map_err(LoadScorecardsError::StoreError)?;
    let facet_cards = load_all_facet_scorecards(&conn).map_err(LoadScorecardsError::StoreError)?;
    let latest_node_watts = load_latest_node_watts(&conn);
    let final_stamp = probe_db_stamp(&key)?.unwrap_or(stamp);
    let snap = Arc::new(CachedScorecards {
        stamp: final_stamp,
        model_cards,
        harness_cards,
        facet_cards,
        latest_node_watts,
    });

    {
        let mut guard = cache_map().write().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_CACHED_STATE_DIRS && !guard.contains_key(&key) {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&snap));
    }
    Ok(Some(snap))
}

/// Evict cached scorecards for `state_dir` after an in-process mutation or DB reset.
pub fn invalidate_state_dir(state_dir: &Path) {
    let key = canonical_state_key(state_dir);
    let mut guard = cache_map().write().unwrap_or_else(|e| e.into_inner());
    guard.remove(&key);
    guard.remove(state_dir);
}

/// Clear all cached state directories.
#[allow(dead_code)]
pub fn clear_all_caches() {
    let mut guard = cache_map().write().unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

/// Load feasible arm scorecards from memory (or refresh once from SQLite on stamp change).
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

/// Fetch one `ModelScorecard` by exact key from the stamp-validated cache.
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

/// Fetch one `HarnessScorecard` by exact key from the stamp-validated cache.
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
/// directly from the stamp-validated cache (zero `spawn_blocking` on worker `/health`).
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        clear_all_caches, get_harness_scorecard_cached, get_scorecard_cached,
        load_for_feasible_arms_cached, top_summaries_for_node_cached,
    };
    use crate::scorecard::harness_store::{record_harness_outcome, HarnessScorecardKey};
    use crate::scorecard::store::{open_readwrite, seed_prior_if_absent, LoadScorecardsError};
    use crate::scorecard::{ModelScorecard, ScorecardKey};
    use crate::selector::Tier;

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "locaility-sc-cache-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp cache dir");
        dir
    }

    #[test]
    fn cache_serves_hot_reads_and_detects_same_millisecond_external_mutation_and_corrupt_db() {
        clear_all_caches();
        let dir = temp_dir("coherence");
        let mut node_fps = BTreeMap::new();
        node_fps.insert("local".to_string(), "fp1".to_string());
        let triples = vec![("local".to_string(), "fp1".to_string(), "m1".to_string())];

        assert!(
            load_for_feasible_arms_cached(&dir, &node_fps, Tier::Small, &triples)
                .unwrap()
                .is_none()
        );

        let key = ScorecardKey::new("local", "fp1", "m1", Tier::Small);
        let hkey = HarnessScorecardKey::new("local", "fp1", "m1", "opencode", Tier::Small);
        {
            let conn = open_readwrite(&dir).unwrap();
            let mut card = ModelScorecard::weak_prior_from_score(
                key.clone(),
                0.8,
                5.0,
                "community",
                "2026-12-31T00:00:00Z",
            );
            card.is_seeded = true;
            assert!(seed_prior_if_absent(&conn, &card).unwrap());
            record_harness_outcome(
                &conn,
                &hkey,
                true,
                false,
                Some(250.0),
                Some(80.0),
                Some(0.02),
                0.2,
            )
            .unwrap();
        }

        let hit1 = get_scorecard_cached(&dir, &key)
            .unwrap()
            .expect("cached model card");
        assert_eq!(hit1.total_runs, 0);
        let hhit1 = get_harness_scorecard_cached(&dir, &hkey)
            .unwrap()
            .expect("cached harness card");
        assert_eq!(hhit1.total_runs, 1);
        let summaries = top_summaries_for_node_cached(&dir, "local", "fp1", 3);
        assert_eq!(summaries.len(), 1);

        {
            let conn = rusqlite::Connection::open(dir.join("locaility.db")).unwrap();
            conn.execute(
                "UPDATE model_scorecards SET total_runs = 9 WHERE model_id = 'm1'",
                [],
            )
            .unwrap();
        }
        let hit2 = get_scorecard_cached(&dir, &key).unwrap().unwrap();
        assert_eq!(hit2.total_runs, 9);

        let bad_dir = temp_dir("corrupt");
        std::fs::write(bad_dir.join("locaility.db"), b"not-a-sqlite-file").unwrap();
        assert!(matches!(
            load_for_feasible_arms_cached(&bad_dir, &node_fps, Tier::Small, &triples),
            Err(LoadScorecardsError::StoreError(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&bad_dir);
    }

    #[test]
    fn cache_preserves_stale_hardware_and_invalid_posterior_failover() {
        let dir = temp_dir("failover");
        {
            let conn = open_readwrite(&dir).unwrap();
            let card = ModelScorecard::weak_prior_from_score(
                ScorecardKey::new("local", "old_hw_fp", "m1", Tier::Medium),
                0.75,
                5.0,
                "seed",
                "2026-12-31T00:00:00Z",
            );
            seed_prior_if_absent(&conn, &card).unwrap();
        }
        let mut node_fps = BTreeMap::new();
        node_fps.insert("local".to_string(), "new_hw_fp".to_string());
        let triples = vec![(
            "local".to_string(),
            "new_hw_fp".to_string(),
            "m1".to_string(),
        )];
        assert_eq!(
            load_for_feasible_arms_cached(&dir, &node_fps, Tier::Medium, &triples),
            Err(LoadScorecardsError::StaleHardware)
        );

        {
            let conn = rusqlite::Connection::open(dir.join("locaility.db")).unwrap();
            conn.execute(
                "INSERT INTO model_scorecards (node_id, hardware_fingerprint, model_id, task_tier, alpha, beta, updated_at)
                 VALUES ('local', 'new_hw_fp', 'm1', 'medium', -1.0, 2.0, '2026-12-31T00:00:00Z')",
                [],
            )
            .unwrap();
        }
        assert!(matches!(
            load_for_feasible_arms_cached(&dir, &node_fps, Tier::Medium, &triples),
            Err(LoadScorecardsError::InvalidPosterior(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn cache_detects_inplace_wal_frame2_after_passive_checkpoint_and_symlink_alias() {
        clear_all_caches();
        let dir = temp_dir("shm-frame2");
        let alias = temp_dir("shm-alias-parent").join("link");
        std::os::unix::fs::symlink(&dir, &alias).unwrap();

        let key = ScorecardKey::new("local", "fp_shm", "m1", Tier::Small);
        let conn = open_readwrite(&dir).unwrap();
        let card = ModelScorecard::weak_prior_from_score(
            key.clone(),
            0.75,
            5.0,
            "seed",
            "2026-12-31T00:00:00Z",
        );
        seed_prior_if_absent(&conn, &card).unwrap();
        for n in 1..=6 {
            conn.execute(
                "UPDATE model_scorecards SET total_runs = ?1 WHERE model_id = 'm1'",
                [n],
            )
            .unwrap();
        }
        let _: (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();

        conn.execute(
            "UPDATE model_scorecards SET total_runs = 100 WHERE model_id = 'm1'",
            [],
        )
        .unwrap();
        let c1 = get_scorecard_cached(&dir, &key).unwrap().unwrap();
        assert_eq!(c1.total_runs, 100);

        conn.execute(
            "UPDATE model_scorecards SET total_runs = 200 WHERE model_id = 'm1'",
            [],
        )
        .unwrap();
        let c2 = get_scorecard_cached(&alias, &key).unwrap().unwrap();
        assert_eq!(
            c2.total_runs, 200,
            "expected in-place WAL Frame 2 commit detected via .db-shm WalIndexHdr"
        );

        let _ = std::fs::remove_dir_all(&dir);
        if let Some(p) = alias.parent() {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}
