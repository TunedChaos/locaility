// crates/locaility-domain/src/db/db_ops_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `db_ops.rs` live compaction, reset, backup, and prior seeding.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rusqlite::Connection;

use super::{compact_databases, inspect_status, reset_databases, DbResetOptions, LiveDbHandles};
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
            on_clear_scorecard_summaries: None,
        }),
    )
    .unwrap();

    let cfg = Config::default();
    let live = LiveDbHandles {
        usage: &usage,
        task_holds: &holds,
        queue_store: &qstore,
        on_clear_scorecard_summaries: None,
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
