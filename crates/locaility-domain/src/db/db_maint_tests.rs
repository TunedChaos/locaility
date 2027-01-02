// crates/locaility-domain/src/db/db_maint_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and regression tests for multi-tier telemetry rollups (`db_maint.rs`).

use rusqlite::{params, Connection};

use super::run_maintenance_pass;
use crate::clock;
use crate::config::StorageConfig;
use crate::energy::{insert_sample, summarize, EnergyConfig, EnergySample};

fn insert_test_energy(conn: &Connection, ts: i64, gpu_w: f64, interval_s: f64, gpu_wh: f64) {
    insert_sample(
        conn,
        &EnergySample {
            ts,
            gpu_w: Some(gpu_w),
            cpu_w: Some(40.0),
            total_w: Some(gpu_w + 40.0),
            generation_w: None,
            net_w: Some(gpu_w + 40.0),
            interval_s,
            gpu_wh,
            cpu_wh: gpu_wh * 0.25,
            generation_wh: 0.0,
            cpu_estimated: false,
            wall_w: Some(gpu_w + 60.0),
            wall_wh: gpu_wh * 1.2,
        },
    )
    .unwrap();
}

#[test]
fn energy_rollup_preserves_kwh_across_mid_bucket_restart() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::migrate_usage_db(&conn).unwrap();
    let now = 1_800_000_000i64;
    let bucket_start = ((now - 2 * 86_400) / 300) * 300;
    insert_test_energy(&conn, bucket_start - 5, 100.0, 5.0, 10.0);
    insert_test_energy(&conn, bucket_start + 5, 180.0, 5.0, 11.0);
    insert_test_energy(&conn, bucket_start + 10, 180.0, 5.0, 12.5);
    insert_test_energy(&conn, bucket_start + 15, 120.0, 5.0, 0.0);
    insert_test_energy(&conn, bucket_start + 20, 120.0, 5.0, 1.5);

    let ecfg = EnergyConfig::default();
    let before = summarize(&conn, &ecfg, "7d", now).unwrap();
    let rep = run_maintenance_pass(&conn, &StorageConfig::default(), now, false).unwrap();
    assert!(rep.energy_rolled_up > 0);
    let rep2 = run_maintenance_pass(&conn, &StorageConfig::default(), now, false).unwrap();
    assert_eq!(rep2.energy_rolled_up, 0);

    let after = summarize(&conn, &ecfg, "7d", now).unwrap();
    assert!((before.gpu_kwh.unwrap() - after.gpu_kwh.unwrap()).abs() < 1e-9);
    assert!((before.wall_kwh.unwrap() - after.wall_kwh.unwrap()).abs() < 1e-9);
    assert!((before.covered_seconds - after.covered_seconds).abs() < 1e-6);
}

#[test]
fn energy_rollup_preserves_kwh_when_post_restart_exceeds_pre_restart_and_across_buckets() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::migrate_usage_db(&conn).unwrap();
    let now = 1_800_000_000i64;
    let b0 = ((now - 2 * 86_400) / 300) * 300;
    let b1 = b0 + 300;

    // Baseline before b0: 10.0 Wh
    insert_test_energy(&conn, b0 - 5, 100.0, 5.0, 10.0);
    // Inside b0 pre-restart: climbs 10.0 -> 14.0 Wh (+4.0 Wh)
    insert_test_energy(&conn, b0 + 5, 150.0, 5.0, 12.0);
    insert_test_energy(&conn, b0 + 10, 150.0, 5.0, 14.0);
    // Mid-bucket restart inside b0 where post-restart climbs HIGHER than 14.0 (0.0 -> 30.0 Wh, +30.0 Wh)
    insert_test_energy(&conn, b0 + 15, 200.0, 5.0, 0.0);
    insert_test_energy(&conn, b0 + 20, 200.0, 5.0, 15.0);
    insert_test_energy(&conn, b0 + 25, 200.0, 5.0, 30.0);

    // Bucket-boundary restart right at start of b1 where post-restart climbs HIGHER than 30.0 (0.0 -> 45.0 Wh, +45.0 Wh)
    insert_test_energy(&conn, b1 + 5, 220.0, 5.0, 0.0);
    insert_test_energy(&conn, b1 + 10, 220.0, 5.0, 22.0);
    insert_test_energy(&conn, b1 + 15, 220.0, 5.0, 45.0);

    let ecfg = EnergyConfig::default();
    let before = summarize(&conn, &ecfg, "7d", now).unwrap();
    // Total inside 7d window = 10.0 (initial) + 4.0 (pre-restart) + 30.0 (restart 1) + 45.0 (restart 2) = 89.0 Wh = 0.089 kWh.
    assert!((before.gpu_kwh.unwrap() - 0.089).abs() < 1e-9);

    let rep = run_maintenance_pass(&conn, &StorageConfig::default(), now, false).unwrap();
    assert!(rep.energy_rolled_up >= 3);
    // Idempotent second pass:
    let rep2 = run_maintenance_pass(&conn, &StorageConfig::default(), now, false).unwrap();
    assert_eq!(rep2.energy_rolled_up, 0);

    let after = summarize(&conn, &ecfg, "7d", now).unwrap();
    assert!(
        (before.gpu_kwh.unwrap() - after.gpu_kwh.unwrap()).abs() < 1e-9,
        "lost kWh across high post-restart climb or bucket boundary: before={:?} after={:?}",
        before.gpu_kwh,
        after.gpu_kwh
    );
    assert!((before.covered_seconds - after.covered_seconds).abs() < 1e-6);
}

#[test]
fn unaligned_cutoffs_do_not_split_or_reaverage_active_buckets() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::migrate_usage_db(&conn).unwrap();
    // Pick an unaligned `now` 150s into a 300s bucket so `now - 6h` lands mid-bucket.
    let aligned = 1_800_000_000i64 / 300 * 300;
    let now = aligned + 150;
    let straddling_bucket = aligned - 6 * 3600;
    // Two rows inside the straddling bucket before `now - 6h` (+10s, +20s):
    conn.execute(
        "INSERT INTO resource_samples (ts, queue_depth, in_flight, cpu_pct) VALUES (?1, 1, 1, 20.0), (?2, 2, 1, 40.0)",
        params![straddling_bucket + 10, straddling_bucket + 20],
    )
    .unwrap();
    let rep = run_maintenance_pass(&conn, &StorageConfig::default(), now, false).unwrap();
    assert_eq!(
        rep.resource_rolled_up, 0,
        "in-progress straddling 300s bucket must not be partially folded before bucket completion"
    );
}

#[test]
fn node_energy_and_resource_rollup_and_30d_usage_pruning() {
    let conn = Connection::open_in_memory().unwrap();
    crate::schema::migrate_usage_db(&conn).unwrap();
    let now = 1_800_000_000i64;
    let b5m = ((now - 12 * 3600) / 300) * 300;
    let b1h = ((now - 10 * 86_400) / 3600) * 3600;
    let expired = now - 35 * 86_400;

    for off in [0i64, 10, 20, 30] {
        conn.execute(
            "INSERT INTO resource_samples (ts, queue_depth, in_flight, ram_total_gib, ram_avail_gib, vram_total_gib, vram_free_gib, cpu_pct)
             VALUES (?1, ?2, 1, 32.0, ?3, 24.0, 12.0, 50.0)",
            params![b5m + off, off, 16.0 - (off as f64 * 0.1)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO resource_samples (ts, queue_depth, in_flight, ram_total_gib, ram_avail_gib, vram_total_gib, vram_free_gib, cpu_pct)
             VALUES (?1, 2, 1, 32.0, 10.0, 24.0, 8.0, 25.0)",
            params![b1h + off * 30],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO node_energy_samples (node, ts, gpu_w, cpu_w, total_w, interval_s, gpu_wh, cpu_wh, wall_wh, cpu_estimated)
             VALUES ('worker-3900x', ?1, 90.0, 45.0, 135.0, 10.0, ?2, 1.0, 0.0, 0)",
            params![b5m + off, 5.0 + off as f64 * 0.2],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO resource_samples (ts, queue_depth, in_flight) VALUES (?1, 0, 0)",
        params![expired],
    )
    .unwrap();

    let old_iso = clock::epoch_to_utc_iso(expired);
    let fresh_iso = clock::epoch_to_utc_iso(now - 3600);
    conn.execute(
        "INSERT INTO usage (ts, kind, agent, model) VALUES (?1, 'local', 'a', 'qwen4'), (?2, 'local', 'a', 'qwen4')",
        params![old_iso, fresh_iso],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cloud_usage (ts, agent, task_id, tokens_in, tokens_out) VALUES (?1, 'a', 't1', 10, 10), (?2, 'a', 't2', 10, 10)",
        params![old_iso, fresh_iso],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO effort_events (ts, task_id, agent, rounds) VALUES (?1, 't1', 'a', 1), (?2, 't2', 'a', 1)",
        params![old_iso, fresh_iso],
    )
    .unwrap();

    let rep = run_maintenance_pass(&conn, &StorageConfig::default(), now, false).unwrap();
    assert!(rep.resource_rolled_up >= 6);
    assert!(rep.node_energy_rolled_up >= 3);
    assert_eq!(rep.history_pruned, 3);

    let res_cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM resource_samples", [], |r| r.get(0))
        .unwrap();
    assert_eq!(res_cnt, 2);
    let peak_q: i64 = conn
        .query_row(
            "SELECT queue_depth FROM resource_samples WHERE ts = ?1",
            params![b5m],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(peak_q, 30);
    let usage_cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
        .unwrap();
    assert_eq!(usage_cnt, 1);
}
