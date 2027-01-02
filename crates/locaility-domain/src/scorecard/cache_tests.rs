// crates/locaility-domain/src/scorecard/cache_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    clear_all_caches, get_harness_scorecard_cached, get_scorecard_cached,
    load_for_feasible_arms_cached, snapshot_cached, top_summaries_for_node_cached,
};
use crate::scorecard::harness_store::{record_harness_outcome, HarnessScorecardKey};
use crate::scorecard::store::{
    open_readonly, open_readwrite, seed_prior_if_absent, LoadScorecardsError,
};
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

#[cfg(target_os = "linux")]
fn pid_holds_posix_lock(pid: u32, ino: u64) -> bool {
    use std::io::Read;

    let pid_str = pid.to_string();
    let ino_str = ino.to_string();
    // Read `/proc/locks` into a 256 KiB buffer so `seq_read` snapshots the kernel
    // lock list in one syscall instead of 32-byte `read_to_string` growth chunks
    // that can skip an index when parallel tests release locks between reads.
    for attempt in 0..4 {
        if let Ok(mut f) = std::fs::File::open("/proc/locks") {
            let mut buf = vec![0u8; 256 * 1024];
            let mut total = 0usize;
            while total < buf.len() {
                match f.read(&mut buf[total..]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => total += n,
                }
            }
            let raw = String::from_utf8_lossy(&buf[..total]);
            let found = raw.lines().any(|line| {
                let toks: Vec<&str> = line.split_whitespace().collect();
                toks.len() >= 6
                    && toks[1] == "POSIX"
                    && toks[4] == pid_str
                    && toks[5].rsplit(':').next() == Some(ino_str.as_str())
            });
            if found {
                return true;
            }
        }
        if attempt < 3 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    false
}

#[test]
#[cfg(target_os = "linux")]
fn snapshot_cached_preserves_posix_fcntl_wal_locks_during_active_write() {
    use std::os::unix::fs::MetadataExt;

    clear_all_caches();
    let dir = temp_dir("posix-fcntl-lock");
    let conn = open_readwrite(&dir).unwrap();
    let key = ScorecardKey::new("local", "fp_lock", "m1", Tier::Small);
    let card =
        ModelScorecard::weak_prior_from_score(key, 0.75, 5.0, "seed", "2026-12-31T00:00:00Z");
    seed_prior_if_absent(&conn, &card).unwrap();

    let pid = std::process::id();
    let db_ino = std::fs::metadata(dir.join("locaility.db")).unwrap().ino();
    assert!(
        pid_holds_posix_lock(pid, db_ino),
        "precondition: writer connection must hold POSIX SHARED lock on locaility.db"
    );

    // Begin an active write transaction holding SQLite's POSIX fcntl
    // WAL_WRITE_LOCK on `locaility.db-shm` alongside SHARED lock on `locaility.db`.
    conn.execute_batch(
        "BEGIN IMMEDIATE; UPDATE model_scorecards SET total_runs = 42 WHERE model_id = 'm1';",
    )
    .unwrap();
    let shm_ino = std::fs::metadata(dir.join("locaility.db-shm"))
        .unwrap()
        .ino();
    assert!(
        pid_holds_posix_lock(pid, shm_ino),
        "precondition: writer connection must hold POSIX WAL_WRITE_LOCK on locaility.db-shm"
    );

    // Calling snapshot_cached (both initial miss and warm hit) MUST NOT open/close
    // raw File descriptors that wipe the process's POSIX fcntl locks!
    let _ = snapshot_cached(&dir).unwrap();
    assert!(
        pid_holds_posix_lock(pid, db_ino),
        "snapshot_cached wiped process POSIX fcntl lock on locaility.db!"
    );
    assert!(
        pid_holds_posix_lock(pid, shm_ino),
        "snapshot_cached wiped process POSIX fcntl WAL_WRITE_LOCK on locaility.db-shm!"
    );

    // Warm hit must also preserve both POSIX fcntl locks!
    let _ = snapshot_cached(&dir).unwrap();
    assert!(
        pid_holds_posix_lock(pid, db_ino),
        "warm snapshot_cached wiped process POSIX fcntl lock on locaility.db!"
    );
    assert!(
        pid_holds_posix_lock(pid, shm_ino),
        "warm snapshot_cached wiped process POSIX fcntl WAL_WRITE_LOCK on locaility.db-shm!"
    );

    conn.execute_batch("COMMIT;").unwrap();
    let snap = snapshot_cached(&dir).unwrap().unwrap();
    assert_eq!(
        snap.get_model(&ScorecardKey::new("local", "fp_lock", "m1", Tier::Small))
            .unwrap()
            .total_runs,
        42
    );
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_readonly_succeeds_on_cleanly_closed_wal_db_without_shm_and_enforces_query_only() {
    clear_all_caches();
    let dir = temp_dir("wal-no-shm");
    {
        let conn = open_readwrite(&dir).unwrap();
        let card = ModelScorecard::weak_prior_from_score(
            ScorecardKey::new("local", "fp_wal", "m1", Tier::Small),
            0.8,
            5.0,
            "seed",
            "2026-12-31T00:00:00Z",
        );
        seed_prior_if_absent(&conn, &card).unwrap();
    }
    // After the last readwrite connection closes cleanly, SQLite unlinks `-wal` and `-shm`
    // while leaving `locaility.db` marked as WAL mode (header bytes 18..19 == 2).
    assert!(!dir.join("locaility.db-shm").exists());
    assert!(!dir.join("locaility.db-wal").exists());

    let ro = open_readonly(&dir)
        .expect("open_readonly must open cleanly closed WAL database without -shm")
        .expect("locaility.db exists");
    assert!(
        ro.execute("DELETE FROM model_scorecards", []).is_err(),
        "query_only connection must reject mutations"
    );
    let st = crate::db_ops::inspect_status(&dir)
        .expect("inspect_status must succeed on cleanly closed WAL database");
    assert_eq!(st.table_rows.get("model_scorecards").copied(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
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

#[test]
fn warm_cache_allows_zero_wal_compact_and_reset_and_concurrent_writes_stay_intact() {
    clear_all_caches();
    let dir = temp_dir("warm-reset-stress");
    let usage = crate::usage::UsageDb::new(&dir).unwrap();
    for i in 0..20 {
        assert!(usage.append_sync(&crate::usage::UsageRecord {
            model: Some(format!("m{}", i % 3)),
            ..Default::default()
        }));
    }
    // Warm the persistent scorecard reader connection before compact & reset.
    let _ = snapshot_cached(&dir).unwrap();

    let compacted =
        crate::db_ops::compact_databases(&dir, &crate::config::StorageConfig::default(), None)
            .unwrap();
    assert_eq!(
        compacted.usage_wal_bytes, 0,
        "warm reader must not block WAL TRUNCATE"
    );

    let _ = snapshot_cached(&dir).unwrap();
    let rep = crate::db_ops::reset_databases(
        &dir,
        &crate::db_ops::DbResetOptions {
            backup: false,
            seed_priors: false,
            include_queue: false,
        },
        None,
        None,
    )
    .unwrap();
    assert!(rep.after_bytes < 262_144);
    let post = crate::db_ops::inspect_status(&dir).unwrap();
    assert_eq!(post.usage_wal_bytes, 0);
    assert_eq!(post.freelist_count, 0);

    // Hammer concurrent writers (monitor_samples + usage + model_scorecards) and
    // concurrent `snapshot_cached` readers across 6 threads, then assert integrity_check.
    let mut handles = Vec::new();
    for w in 0..2 {
        let d = dir.clone();
        handles.push(std::thread::spawn(move || {
            let conn = open_readwrite(&d).unwrap();
            for i in 0..60 {
                let ts = 1_700_000_000 + (w * 1000) + i;
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO monitor_samples (ts, resolution_s, cpu_pct) VALUES (?1, 5, 12.5)",
                    [ts],
                );
                let _ = conn.execute(
                    "INSERT INTO usage (ts, kind, model, outcome) VALUES ('2026-12-31T00:00:00Z', 'local', 'm1', 'ok')",
                    [],
                );
                if i % 15 == 0 {
                    let _: Result<(i64, i64, i64), _> =
                        conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                        });
                }
            }
        }));
    }
    for _ in 0..4 {
        let d = dir.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..120 {
                let _ = snapshot_cached(&d).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let check_conn = open_readwrite(&dir).unwrap();
    let integrity: String = check_conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let _ = std::fs::remove_dir_all(&dir);
}
