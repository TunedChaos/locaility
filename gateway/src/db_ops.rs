// gateway/src/db_ops.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Database status inspection, online `VACUUM INTO` `0600` backups, full
//! incremental compaction, and live-handle-safe reset-to-zero (`locaility.db`
//! and `queue.db`) with optional weak-prior seeding.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::clock;
use crate::config::{Config, StorageConfig};
use crate::node_health::NodeHealth;
use crate::queue_store::QueueStore;
use crate::scorecard::community_priors::seed_priors_from_cached_bundle;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::store::{open_readwrite, seed_prior_if_absent};
use crate::scorecard::{ModelScorecard, ScorecardKey};
use crate::selector::{infer_tier, Tier};
use crate::task_holds::TaskHolds;
use crate::usage::UsageDb;

static BACKUP_SEQ: AtomicU64 = AtomicU64::new(1);

const RESETTABLE_USAGE_TABLES: &[&str] = &[
    "usage",
    "cloud_usage",
    "resource_samples",
    "effort_events",
    "energy_samples",
    "node_energy_samples",
    "monitor_samples",
    "monitor_events",
    "model_scorecards",
    "facet_scorecards",
    "harness_scorecards",
    "benchmarks",
    "speed_benchmarks",
    "downloads",
    "task_holds",
    "task_queue",
];

/// Per-node database footprint, pragma posture, and row distribution report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DbStatusReport {
    pub state_dir: String,
    pub usage_db_bytes: u64,
    pub usage_wal_bytes: u64,
    pub queue_db_bytes: u64,
    pub queue_wal_bytes: u64,
    pub total_bytes: u64,
    pub auto_vacuum_mode: String,
    pub page_count: i64,
    pub freelist_count: i64,
    pub schema_version: i64,
    pub queue_schema_version: i64,
    pub total_rows: u64,
    pub table_rows: BTreeMap<String, u64>,
}

/// Receipt produced by `backup_databases`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DbBackupReceipt {
    pub backup_dir: String,
    pub files: Vec<String>,
    pub total_bytes: u64,
    pub created_at: String,
}

/// Options controlling `reset_databases`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DbResetOptions {
    pub backup: bool,
    pub seed_priors: bool,
    pub include_queue: bool,
}

impl Default for DbResetOptions {
    fn default() -> Self {
        Self {
            backup: true,
            seed_priors: true,
            include_queue: true,
        }
    }
}

/// Summary returned by `reset_databases`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DbResetReport {
    pub backup: Option<DbBackupReceipt>,
    pub tables_cleared: Vec<String>,
    pub seeded_priors: usize,
    pub before_bytes: u64,
    pub after_bytes: u64,
}

/// Borrowed handles to live in-daemon database wrappers so `backup`, `compact`,
/// and `reset` operate through the active locked connections without unlinking
/// open inodes.
pub struct LiveDbHandles<'a> {
    pub usage: &'a UsageDb,
    pub task_holds: &'a TaskHolds,
    pub queue_store: &'a QueueStore,
    pub node_health: Option<&'a NodeHealth>,
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn total_state_db_bytes(state_dir: &Path) -> u64 {
    file_len(&state_dir.join("locaility.db"))
        + file_len(&state_dir.join("locaility.db-wal"))
        + file_len(&state_dir.join("queue.db"))
        + file_len(&state_dir.join("queue.db-wal"))
}

#[cfg(unix)]
fn set_unix_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_unix_mode(_path: &Path, _mode: u32) {}

fn auto_vacuum_label(code: i64) -> &'static str {
    match code {
        1 => "full",
        2 => "incremental",
        _ => "none",
    }
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
        > 0
}

/// Inspect file sizes, pragma posture, schema versions, and per-table row counts.
pub fn inspect_status(state_dir: &Path) -> Result<DbStatusReport, String> {
    let usage_db = state_dir.join("locaility.db");
    let usage_wal = state_dir.join("locaility.db-wal");
    let queue_db = state_dir.join("queue.db");
    let queue_wal = state_dir.join("queue.db-wal");

    let mut rep = DbStatusReport {
        state_dir: state_dir.display().to_string(),
        usage_db_bytes: file_len(&usage_db),
        usage_wal_bytes: file_len(&usage_wal),
        queue_db_bytes: file_len(&queue_db),
        queue_wal_bytes: file_len(&queue_wal),
        ..DbStatusReport::default()
    };
    rep.total_bytes =
        rep.usage_db_bytes + rep.usage_wal_bytes + rep.queue_db_bytes + rep.queue_wal_bytes;

    if usage_db.is_file() {
        let conn = Connection::open_with_flags(
            &usage_db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("cannot open {}: {e}", usage_db.display()))?;
        crate::db_pragmas::apply_readonly_pragmas(&conn)?;
        let av: i64 = conn
            .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
            .unwrap_or(0);
        rep.auto_vacuum_mode = auto_vacuum_label(av).to_string();
        rep.page_count = conn
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap_or(0);
        rep.freelist_count = conn
            .query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap_or(0);
        rep.schema_version = crate::schema::read_db_schema_version(&conn).unwrap_or(0);

        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .map_err(|e| format!("query sqlite_master failed: {e}"))?;
        let names: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(|e| format!("read table names failed: {e}"))?
            .filter_map(Result::ok)
            .collect();
        for tbl in names {
            let cnt: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM \"{tbl}\""), [], |r| r.get(0))
                .unwrap_or(0);
            let u = cnt.max(0) as u64;
            rep.total_rows += u;
            rep.table_rows.insert(tbl, u);
        }
    } else {
        rep.auto_vacuum_mode = "absent".to_string();
    }

    if queue_db.is_file() {
        if let Ok(qconn) = Connection::open_with_flags(
            &queue_db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            let _ = crate::db_pragmas::apply_readonly_pragmas(&qconn);
            rep.queue_schema_version = crate::schema::read_db_schema_version(&qconn).unwrap_or(0);
            if table_exists(&qconn, "queue_entries") {
                let qcnt: i64 = qconn
                    .query_row("SELECT COUNT(*) FROM queue_entries", [], |r| r.get(0))
                    .unwrap_or(0);
                let u = qcnt.max(0) as u64;
                rep.total_rows += u;
                rep.table_rows.insert("queue.queue_entries".to_string(), u);
            }
        }
    }
    Ok(rep)
}

fn backup_dir_for(state_dir: &Path) -> Result<(PathBuf, String), String> {
    let created_at = clock::utc_now_iso();
    let compact_ts: String = created_at
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = state_dir
        .join("backups")
        .join("db")
        .join(format!("{compact_ts}-{seq}"));
    fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create backup dir {}: {e}", dir.display()))?;
    set_unix_mode(&state_dir.join("backups"), 0o700);
    set_unix_mode(&state_dir.join("backups").join("db"), 0o700);
    set_unix_mode(&dir, 0o700);
    Ok((dir, created_at))
}

fn vacuum_into_file(conn: &Connection, dest: &Path) -> Result<u64, String> {
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    let dest_str = dest.to_string_lossy();
    conn.execute("VACUUM INTO ?1", params![dest_str.as_ref()])
        .map_err(|e| format!("VACUUM INTO {} failed: {e}", dest.display()))?;
    set_unix_mode(dest, 0o600);
    Ok(file_len(dest))
}

/// Create a transactionally consistent `0600` online backup of `locaility.db`
/// and `queue.db` under `<state_dir>/backups/db/<timestamp>/`.
pub fn backup_databases(
    state_dir: &Path,
    live: Option<&LiveDbHandles<'_>>,
) -> Result<DbBackupReceipt, String> {
    let usage_path = state_dir.join("locaility.db");
    let queue_path = state_dir.join("queue.db");
    let (bdir, created_at) = backup_dir_for(state_dir)?;
    let mut files = Vec::new();
    let mut total_bytes = 0u64;

    if let Some(handles) = live {
        if usage_path.is_file() {
            let u_handle = handles.usage.conn_handle();
            let u_conn = u_handle.lock().unwrap_or_else(|e| e.into_inner());
            let dest = bdir.join("locaility.db");
            total_bytes += vacuum_into_file(&u_conn, &dest)?;
            files.push("locaility.db".to_string());
        }
        let qdest = bdir.join("queue.db");
        if handles
            .queue_store
            .backup_sqlite_to(&qdest)
            .map_err(|e| e.to_string())?
        {
            total_bytes += file_len(&qdest);
            files.push("queue.db".to_string());
        }
    } else {
        if usage_path.is_file() {
            let conn = Connection::open(&usage_path)
                .map_err(|e| format!("cannot open {}: {e}", usage_path.display()))?;
            crate::db_pragmas::apply_lean_pragmas(&conn)?;
            let dest = bdir.join("locaility.db");
            total_bytes += vacuum_into_file(&conn, &dest)?;
            files.push("locaility.db".to_string());
        }
        if queue_path.is_file() {
            let qconn = Connection::open(&queue_path)
                .map_err(|e| format!("cannot open {}: {e}", queue_path.display()))?;
            crate::db_pragmas::apply_lean_pragmas(&qconn)?;
            let qdest = bdir.join("queue.db");
            total_bytes += vacuum_into_file(&qconn, &qdest)?;
            files.push("queue.db".to_string());
        }
    }

    Ok(DbBackupReceipt {
        backup_dir: bdir.display().to_string(),
        files,
        total_bytes,
        created_at,
    })
}

/// Run a full rollup/pruning maintenance pass, promote `auto_vacuum = INCREMENTAL`
/// if legacy `NONE`, reclaim all free pages, truncate WALs, and trim glibc heap.
pub fn compact_databases(
    state_dir: &Path,
    cfg: &StorageConfig,
    live: Option<&LiveDbHandles<'_>>,
) -> Result<DbStatusReport, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let usage_path = state_dir.join("locaility.db");
    let queue_path = state_dir.join("queue.db");

    if let Some(handles) = live {
        if usage_path.is_file() {
            let u_handle = handles.usage.conn_handle();
            let u_conn = u_handle.lock().unwrap_or_else(|e| e.into_inner());
            let _th_conn = handles
                .task_holds
                .conn
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let _ = crate::db_maint::run_maintenance_pass(&u_conn, cfg, now, true)?;
            crate::db_pragmas::promote_incremental_vacuum(&u_conn)?;
            let _ = crate::db_pragmas::incremental_compact(&u_conn, 0, true)?;
        }
        handles.queue_store.compact().map_err(|e| e.to_string())?;
    } else {
        if usage_path.is_file() {
            let conn = Connection::open(&usage_path)
                .map_err(|e| format!("cannot open {}: {e}", usage_path.display()))?;
            crate::db_pragmas::apply_lean_pragmas(&conn)?;
            let _ = crate::db_maint::run_maintenance_pass(&conn, cfg, now, true)?;
            crate::db_pragmas::promote_incremental_vacuum(&conn)?;
            let _ = crate::db_pragmas::incremental_compact(&conn, 0, true)?;
        }
        if queue_path.is_file() {
            let qconn = Connection::open(&queue_path)
                .map_err(|e| format!("cannot open {}: {e}", queue_path.display()))?;
            crate::db_pragmas::apply_lean_pragmas(&qconn)?;
            crate::db_pragmas::promote_incremental_vacuum(&qconn)?;
            let _ = crate::db_pragmas::incremental_compact(&qconn, 0, true)?;
        }
    }

    crate::scorecard::cache::invalidate_state_dir(state_dir);
    let _ = crate::mem_diet::trim_allocator_heap();
    inspect_status(state_dir)
}

fn clear_usage_tables_and_vacuum(conn: &Connection) -> Result<Vec<String>, String> {
    let mut cleared = Vec::new();
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("begin reset transaction failed: {e}"))?;
    let res = (|| -> Result<(), String> {
        for &tbl in RESETTABLE_USAGE_TABLES {
            if table_exists(conn, tbl) {
                conn.execute(&format!("DELETE FROM \"{tbl}\""), [])
                    .map_err(|e| format!("clear table {tbl} failed: {e}"))?;
                cleared.push(tbl.to_string());
            }
        }
        Ok(())
    })();
    match res {
        Ok(()) => conn
            .execute_batch("COMMIT")
            .map_err(|e| format!("commit reset transaction failed: {e}"))?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    crate::db_pragmas::promote_incremental_vacuum(conn)?;
    // If already in INCREMENTAL mode, run VACUUM once on reset so B-tree root pages
    // and interior pointer-map pages collapse down to minimum page count too.
    conn.execute_batch("VACUUM;")
        .map_err(|e| format!("post-reset VACUUM failed: {e}"))?;
    let _ = crate::db_pragmas::incremental_compact(conn, 0, true)?;
    Ok(cleared)
}

fn seed_reset_weak_priors(state_dir: &Path, cfg: &Config) -> Result<usize, String> {
    if cfg.models.is_empty() {
        return Ok(0);
    }
    let mut count = 0usize;
    if let Ok(summaries) = seed_priors_from_cached_bundle(state_dir, cfg, false) {
        count += summaries.iter().filter(|s| s.applied).count();
    }
    let conn = open_readwrite(state_dir)?;
    let local_fp = local_hardware_fingerprint(cfg, &[]);
    let now_iso = clock::utc_now_iso();
    for (model_name, spec) in &cfg.models {
        let tier = infer_tier(model_name, spec);
        let default_score = match tier {
            Tier::Small => 0.62,
            Tier::Medium => 0.72,
            Tier::Large => 0.80,
        };
        let card = ModelScorecard::weak_prior_from_score(
            ScorecardKey::new("local", &local_fp, model_name, tier),
            default_score,
            cfg.router.prior_strength,
            "reset_weak_prior",
            &now_iso,
        );
        if seed_prior_if_absent(&conn, &card)? {
            count += 1;
        }
    }
    let _ = crate::db_pragmas::incremental_compact(&conn, 0, true);
    Ok(count)
}

/// Back up (optional), wipe all runtime/telemetry/scorecard rows to zero in place
/// while preserving open daemon file handles and frozen v4/v1 schema tables,
/// promote `auto_vacuum = INCREMENTAL`, truncate WALs, and optionally seed weak priors.
pub fn reset_databases(
    state_dir: &Path,
    opts: &DbResetOptions,
    cfg: Option<&Config>,
    live: Option<&LiveDbHandles<'_>>,
) -> Result<DbResetReport, String> {
    let before_bytes = total_state_db_bytes(state_dir);
    let backup = if opts.backup {
        Some(backup_databases(state_dir, live)?)
    } else {
        None
    };

    let usage_path = state_dir.join("locaility.db");
    let queue_path = state_dir.join("queue.db");
    let mut tables_cleared = Vec::new();

    if let Some(handles) = live {
        {
            let u_handle = handles.usage.conn_handle();
            let u_conn = u_handle.lock().unwrap_or_else(|e| e.into_inner());
            let _th_conn = handles
                .task_holds
                .conn
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if usage_path.is_file() {
                tables_cleared = clear_usage_tables_and_vacuum(&u_conn)?;
            }
        }
        if opts.include_queue {
            handles
                .queue_store
                .reset_all()
                .map_err(|e| format!("reset queue_store failed: {e}"))?;
            tables_cleared.push("queue.queue_entries".to_string());
        }
        if let Some(nh) = handles.node_health {
            nh.clear_scorecard_summaries();
        }
        crate::energy::reset_runtime_baselines();
    } else {
        if usage_path.is_file() {
            let conn = Connection::open(&usage_path)
                .map_err(|e| format!("cannot open {}: {e}", usage_path.display()))?;
            crate::db_pragmas::apply_lean_pragmas(&conn)?;
            crate::schema::migrate_usage_db(&conn)?;
            tables_cleared = clear_usage_tables_and_vacuum(&conn)?;
        }
        if opts.include_queue && queue_path.is_file() {
            let qconn = Connection::open(&queue_path)
                .map_err(|e| format!("cannot open {}: {e}", queue_path.display()))?;
            crate::db_pragmas::apply_lean_pragmas(&qconn)?;
            if table_exists(&qconn, "queue_entries") {
                qconn
                    .execute("DELETE FROM queue_entries", [])
                    .map_err(|e| format!("clear queue_entries failed: {e}"))?;
                tables_cleared.push("queue.queue_entries".to_string());
            }
            crate::db_pragmas::promote_incremental_vacuum(&qconn)?;
            qconn
                .execute_batch("VACUUM;")
                .map_err(|e| format!("queue VACUUM failed: {e}"))?;
            let _ = crate::db_pragmas::incremental_compact(&qconn, 0, true)?;
        }
    }

    crate::scorecard::cache::invalidate_state_dir(state_dir);
    let seeded_priors = if opts.seed_priors {
        match cfg {
            Some(c) => seed_reset_weak_priors(state_dir, c)?,
            None => 0,
        }
    } else {
        0
    };
    crate::scorecard::cache::invalidate_state_dir(state_dir);
    let _ = crate::mem_diet::trim_allocator_heap();
    let after_bytes = total_state_db_bytes(state_dir);

    Ok(DbResetReport {
        backup,
        tables_cleared,
        seeded_priors,
        before_bytes,
        after_bytes,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use rusqlite::Connection;

    use super::{
        compact_databases, inspect_status, reset_databases, DbResetOptions, LiveDbHandles,
    };
    use crate::config::{Config, ModelSpec, StorageConfig};
    use crate::queue_store::{QueueStore, QueueStoreConfig, QueuedPromptRecord};
    use crate::scorecard::cache::get_scorecard_cached;
    use crate::scorecard::fingerprint::local_hardware_fingerprint;
    use crate::scorecard::ScorecardKey;
    use crate::selector::Tier;
    use crate::task_holds::TaskHolds;
    use crate::usage::{UsageDb, UsageRecord};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(label: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "locaility-db-ops-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp db_ops dir");
        dir
    }

    #[tokio::test]
    async fn live_reset_keeps_open_usage_and_queue_handles_writable_and_tiny() {
        let dir = temp_dir("live-reset");
        // Simulate a legacy pre-upgrade database created with auto_vacuum = NONE (0)
        // before UsageDb and TaskHolds open concurrent connections to it.
        {
            let legacy = Connection::open(dir.join("locaility.db")).unwrap();
            legacy
                .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE schema_version (version INTEGER NOT NULL);")
                .unwrap();
        }
        let usage = UsageDb::new(&dir).unwrap();
        let holds = TaskHolds::new(&dir.join("locaility.db"), 300, 30, 60, 120, 5).unwrap();
        let qstore = Arc::new(QueueStore::open(&QueueStoreConfig::default(), &dir).unwrap());
        let big_reason = "x".repeat(2048);
        for i in 0..80 {
            assert!(
                usage
                    .append(UsageRecord {
                        model: Some(format!("m{i}")),
                        reason: Some(big_reason.clone()),
                        ..Default::default()
                    })
                    .await
            );
        }
        let guard = qstore.enqueue_guarded(QueuedPromptRecord::new(
            "req-1".into(),
            "qwen4".into(),
            "/v1/chat/completions".into(),
            "test".into(),
            None,
            None,
            None,
            "preview".into(),
            "full prompt".into(),
        ));
        guard.leak_for_crash_test();

        let _ = compact_databases(
            &dir,
            &StorageConfig::default(),
            Some(&LiveDbHandles {
                usage: &usage,
                task_holds: &holds,
                queue_store: &qstore,
                node_health: None,
            }),
        )
        .unwrap();

        let cfg = Config::default();
        let live = LiveDbHandles {
            usage: &usage,
            task_holds: &holds,
            queue_store: &qstore,
            node_health: None,
        };
        crate::energy::fleet::publish_local_sample(&crate::energy::EnergySample {
            ts: 1_700_000_000,
            gpu_w: Some(150.0),
            cpu_w: Some(45.0),
            total_w: Some(195.0),
            generation_w: None,
            net_w: Some(195.0),
            interval_s: 10.0,
            gpu_wh: 420.0,
            cpu_wh: 110.0,
            generation_wh: 0.0,
            cpu_estimated: false,
            wall_w: None,
            wall_wh: 0.0,
        });
        assert!(crate::energy::fleet::latest_local_sample().is_some());

        let rep = reset_databases(
            &dir,
            &DbResetOptions {
                backup: true,
                seed_priors: false,
                include_queue: true,
            },
            Some(&cfg),
            Some(&live),
        )
        .unwrap();
        assert!(
            crate::energy::fleet::latest_local_sample().is_none(),
            "live reset must clear pre-reset in-memory energy baseline"
        );

        let receipt = rep.backup.expect("backup receipt");
        assert!(!receipt.files.is_empty());
        let bak_usage = PathBuf::from(&receipt.backup_dir).join("locaility.db");
        let bak_conn = Connection::open(&bak_usage).unwrap();
        let bak_rows: i64 = bak_conn
            .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(bak_rows, 80, "backup must preserve pre-reset rows");

        assert!(
            rep.after_bytes < 262_144,
            "expected reset DB + WAL < 256 KiB, got {}",
            rep.after_bytes
        );
        let post_reset_st = inspect_status(&dir).unwrap();
        assert_eq!(post_reset_st.freelist_count, 0);
        assert_eq!(post_reset_st.usage_wal_bytes, 0);
        assert_eq!(post_reset_st.queue_wal_bytes, 0);

        // Live UsageDb and QueueStore handles must continue writing to the live files on disk!
        assert!(
            usage
                .append(UsageRecord {
                    model: Some("post-reset".into()),
                    ..Default::default()
                })
                .await
        );
        let mut g2 = qstore.enqueue_guarded(QueuedPromptRecord::new(
            "req-2".into(),
            "qwen4".into(),
            "/v1/chat/completions".into(),
            "test".into(),
            None,
            None,
            None,
            "p2".into(),
            "p2".into(),
        ));
        assert_eq!(qstore.list_upcoming().len(), 1);
        g2.finish();

        let st = inspect_status(&dir).unwrap();
        assert_eq!(st.table_rows.get("usage").copied(), Some(1));
        assert_eq!(st.auto_vacuum_mode, "incremental");
        assert_eq!(st.schema_version, 4);
        assert_eq!(st.queue_schema_version, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_with_seed_priors_populates_weak_priors_for_configured_models() {
        let dir = temp_dir("seed-priors");
        let _usage = UsageDb::new(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.models.insert(
            "qwen3-4b".to_string(),
            ModelSpec {
                source: Some("Qwen/Qwen3-4B-GGUF".to_string()),
                memory_gib: 4.6,
                ..ModelSpec::default()
            },
        );
        let rep = reset_databases(
            &dir,
            &DbResetOptions {
                backup: false,
                seed_priors: true,
                include_queue: false,
            },
            Some(&cfg),
            None,
        )
        .unwrap();
        assert!(rep.seeded_priors >= 1);
        let fp = local_hardware_fingerprint(&cfg, &[]);
        let card = get_scorecard_cached(
            &dir,
            &ScorecardKey::new("local", &fp, "qwen3-4b", Tier::Small),
        )
        .unwrap()
        .expect("seeded weak prior present in cache");
        assert_eq!(card.total_runs, 0);
        assert!(card.alpha > 0.0 && card.beta > 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
