// gateway/src/db_maint.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-tier telemetry downsampling (`6h` raw -> `5m` to `7d` -> `1h` to `30d`),
//! restart-safe cumulative `Wh` bucket folding, 30-day usage/effort pruning,
//! and periodic incremental SQLite compaction + glibc heap trimming.

use std::collections::BTreeMap;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::clock;
use crate::config::StorageConfig;
use crate::state::AppState;

const INITIAL_DELAY: Duration = Duration::from_secs(15);
const MAINT_INTERVAL: Duration = Duration::from_secs(600);
const COMPACT_BATCH_PAGES: u32 = 256;

/// Summary of rows rolled up, deleted, and pages reclaimed in one maintenance pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    pub energy_rolled_up: u64,
    pub node_energy_rolled_up: u64,
    pub resource_rolled_up: u64,
    pub history_pruned: u64,
    pub pages_freed: i64,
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

#[derive(Clone)]
struct RawEnergyRow {
    ts: i64,
    gpu_w: Option<f64>,
    cpu_w: Option<f64>,
    total_w: Option<f64>,
    generation_w: Option<f64>,
    net_w: Option<f64>,
    interval_s: f64,
    gpu_wh: f64,
    cpu_wh: f64,
    generation_wh: f64,
    cpu_estimated: bool,
    wall_w: Option<f64>,
    wall_wh: f64,
}

#[derive(Default)]
struct WeightedAcc {
    weighted_sum: f64,
    weight_total: f64,
}

impl WeightedAcc {
    fn push(&mut self, val: Option<f64>, weight: f64) {
        if let Some(v) = val.filter(|x| x.is_finite()) {
            let w = weight.max(1e-6);
            self.weighted_sum += v * w;
            self.weight_total += w;
        }
    }

    fn finish(&self) -> Option<f64> {
        if self.weight_total > 0.0 {
            Some(self.weighted_sum / self.weight_total)
        } else {
            None
        }
    }
}

fn wh_reset_between(prev: &RawEnergyRow, cur: &RawEnergyRow) -> bool {
    (cur.gpu_wh + 1e-9 < prev.gpu_wh)
        || (cur.cpu_wh + 1e-9 < prev.cpu_wh)
        || (cur.generation_wh + 1e-9 < prev.generation_wh)
        || (cur.wall_wh + 1e-9 < prev.wall_wh)
}

fn fold_energy_bucket(rows: &[RawEnergyRow]) -> Vec<RawEnergyRow> {
    let mut segments: Vec<Vec<&RawEnergyRow>> = Vec::new();
    for r in rows {
        let start_new = match segments.last().and_then(|s| s.last()) {
            None => true,
            Some(prev) => wh_reset_between(prev, r),
        };
        if start_new {
            segments.push(vec![r]);
        } else if let Some(cur_seg) = segments.last_mut() {
            cur_seg.push(r);
        }
    }
    if segments.len() == rows.len() {
        return Vec::new();
    }

    let mut folded = Vec::with_capacity(segments.len());
    for seg in segments {
        let last = seg[seg.len() - 1];
        let mut gpu_w = WeightedAcc::default();
        let mut cpu_w = WeightedAcc::default();
        let mut total_w = WeightedAcc::default();
        let mut gen_w = WeightedAcc::default();
        let mut net_w = WeightedAcc::default();
        let mut wall_w = WeightedAcc::default();
        let mut sum_interval = 0.0f64;
        let mut any_est = false;
        for r in seg {
            let iv = r.interval_s.max(0.0);
            sum_interval += iv;
            gpu_w.push(r.gpu_w, iv);
            cpu_w.push(r.cpu_w, iv);
            total_w.push(r.total_w, iv);
            gen_w.push(r.generation_w, iv);
            net_w.push(r.net_w, iv);
            wall_w.push(r.wall_w, iv);
            any_est |= r.cpu_estimated;
        }
        folded.push(RawEnergyRow {
            ts: last.ts,
            gpu_w: gpu_w.finish(),
            cpu_w: cpu_w.finish(),
            total_w: total_w.finish(),
            generation_w: gen_w.finish(),
            net_w: net_w.finish(),
            interval_s: sum_interval,
            gpu_wh: last.gpu_wh,
            cpu_wh: last.cpu_wh,
            generation_wh: last.generation_wh,
            cpu_estimated: any_est,
            wall_w: wall_w.finish(),
            wall_wh: last.wall_wh,
        });
    }
    folded
}

fn rollup_energy_window(
    conn: &Connection,
    from_ts: i64,
    to_ts: i64,
    step_s: i64,
) -> Result<u64, String> {
    if from_ts >= to_ts {
        return Ok(0);
    }
    let mut buckets: BTreeMap<i64, Vec<RawEnergyRow>> = BTreeMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT ts, gpu_w, cpu_w, total_w, generation_w, net_w,
                        COALESCE(interval_s, 0.0), COALESCE(gpu_wh, 0.0),
                        COALESCE(cpu_wh, 0.0), COALESCE(generation_wh, 0.0),
                        cpu_estimated, wall_w, COALESCE(wall_wh, 0.0)
                 FROM energy_samples
                 WHERE ts >= ?1 AND ts < ?2
                 ORDER BY ts ASC",
            )
            .map_err(|e| format!("prepare energy_samples rollup failed: {e}"))?;
        let rows = stmt
            .query_map(params![from_ts, to_ts], |r| {
                Ok(RawEnergyRow {
                    ts: r.get(0)?,
                    gpu_w: r.get(1)?,
                    cpu_w: r.get(2)?,
                    total_w: r.get(3)?,
                    generation_w: r.get(4)?,
                    net_w: r.get(5)?,
                    interval_s: r.get(6)?,
                    gpu_wh: r.get(7)?,
                    cpu_wh: r.get(8)?,
                    generation_wh: r.get(9)?,
                    cpu_estimated: r.get::<_, i64>(10).unwrap_or(0) != 0,
                    wall_w: r.get(11)?,
                    wall_wh: r.get(12)?,
                })
            })
            .map_err(|e| format!("query energy_samples rollup failed: {e}"))?;
        for item in rows {
            let row = item.map_err(|e| format!("decode energy_samples row: {e}"))?;
            let b = row.ts.div_euclid(step_s) * step_s;
            buckets.entry(b).or_default().push(row);
        }
    }

    let mut collapsed = 0u64;
    for rows in buckets.values() {
        let folded = fold_energy_bucket(rows);
        if folded.is_empty() {
            continue;
        }
        let min_ts = rows[0].ts;
        let max_ts = rows[rows.len() - 1].ts;
        conn.execute(
            "DELETE FROM energy_samples WHERE ts >= ?1 AND ts <= ?2",
            params![min_ts, max_ts],
        )
        .map_err(|e| format!("delete raw energy_samples failed: {e}"))?;
        for f in &folded {
            conn.execute(
                "INSERT OR REPLACE INTO energy_samples
                   (ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
                    gpu_wh, cpu_wh, generation_wh, cpu_estimated, wall_w, wall_wh)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    f.ts,
                    f.gpu_w,
                    f.cpu_w,
                    f.total_w,
                    f.generation_w,
                    f.net_w,
                    f.interval_s,
                    f.gpu_wh,
                    f.cpu_wh,
                    f.generation_wh,
                    i64::from(f.cpu_estimated),
                    f.wall_w,
                    f.wall_wh,
                ],
            )
            .map_err(|e| format!("insert rolled energy_samples failed: {e}"))?;
        }
        collapsed += (rows.len().saturating_sub(folded.len())) as u64;
    }
    Ok(collapsed)
}

#[derive(Clone)]
struct RawNodeEnergyRow {
    energy: RawEnergyRow,
    tare_w: Option<f64>,
    ups_state: Option<String>,
    battery_pct: Option<f64>,
}

fn rollup_node_energy_window(
    conn: &Connection,
    from_ts: i64,
    to_ts: i64,
    step_s: i64,
) -> Result<u64, String> {
    if from_ts >= to_ts {
        return Ok(0);
    }
    let mut buckets: BTreeMap<(String, i64), Vec<RawNodeEnergyRow>> = BTreeMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT node, ts, gpu_w, cpu_w, total_w, wall_w, tare_w,
                        COALESCE(interval_s, 0.0), COALESCE(gpu_wh, 0.0),
                        COALESCE(cpu_wh, 0.0), COALESCE(wall_wh, 0.0),
                        cpu_estimated, ups_state, battery_pct
                 FROM node_energy_samples
                 WHERE ts >= ?1 AND ts < ?2
                 ORDER BY node ASC, ts ASC",
            )
            .map_err(|e| format!("prepare node_energy_samples rollup failed: {e}"))?;
        let rows = stmt
            .query_map(params![from_ts, to_ts], |r| {
                let node: String = r.get(0)?;
                let ts: i64 = r.get(1)?;
                Ok((
                    node,
                    RawNodeEnergyRow {
                        energy: RawEnergyRow {
                            ts,
                            gpu_w: r.get(2)?,
                            cpu_w: r.get(3)?,
                            total_w: r.get(4)?,
                            generation_w: None,
                            net_w: None,
                            interval_s: r.get(7)?,
                            gpu_wh: r.get(8)?,
                            cpu_wh: r.get(9)?,
                            generation_wh: 0.0,
                            cpu_estimated: r.get::<_, i64>(11).unwrap_or(0) != 0,
                            wall_w: r.get(5)?,
                            wall_wh: r.get(10)?,
                        },
                        tare_w: r.get(6)?,
                        ups_state: r.get(12)?,
                        battery_pct: r.get(13)?,
                    },
                ))
            })
            .map_err(|e| format!("query node_energy_samples rollup failed: {e}"))?;
        for item in rows {
            let (node, row) = item.map_err(|e| format!("decode node_energy row: {e}"))?;
            let b = row.energy.ts.div_euclid(step_s) * step_s;
            buckets.entry((node, b)).or_default().push(row);
        }
    }

    let mut collapsed = 0u64;
    for ((node, _), rows) in &buckets {
        let energy_vec: Vec<RawEnergyRow> = rows.iter().map(|r| r.energy.clone()).collect();
        let folded = fold_energy_bucket(&energy_vec);
        if folded.is_empty() {
            continue;
        }
        let min_ts = rows[0].energy.ts;
        let max_ts = rows[rows.len() - 1].energy.ts;
        conn.execute(
            "DELETE FROM node_energy_samples WHERE node = ?1 AND ts >= ?2 AND ts <= ?3",
            params![node, min_ts, max_ts],
        )
        .map_err(|e| format!("delete raw node_energy_samples failed: {e}"))?;
        for f in &folded {
            let meta = rows
                .iter()
                .rev()
                .find(|r| r.energy.ts <= f.ts)
                .unwrap_or(&rows[rows.len() - 1]);
            conn.execute(
                "INSERT OR REPLACE INTO node_energy_samples
                   (node, ts, gpu_w, cpu_w, total_w, wall_w, tare_w, interval_s,
                    gpu_wh, cpu_wh, wall_wh, cpu_estimated, ups_state, battery_pct)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    node,
                    f.ts,
                    f.gpu_w,
                    f.cpu_w,
                    f.total_w,
                    f.wall_w,
                    meta.tare_w,
                    f.interval_s,
                    f.gpu_wh,
                    f.cpu_wh,
                    f.wall_wh,
                    i64::from(f.cpu_estimated),
                    meta.ups_state,
                    meta.battery_pct,
                ],
            )
            .map_err(|e| format!("insert rolled node_energy_samples failed: {e}"))?;
        }
        collapsed += (rows.len().saturating_sub(folded.len())) as u64;
    }
    Ok(collapsed)
}

#[derive(Clone)]
struct RawResourceRow {
    ts: i64,
    queue_depth: i64,
    in_flight: i64,
    ram_total_gib: Option<f64>,
    ram_avail_gib: Option<f64>,
    vram_total_gib: Option<f64>,
    vram_free_gib: Option<f64>,
    cpu_pct: Option<f64>,
}

fn min_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a.filter(|v| v.is_finite()), b.filter(|v| v.is_finite())) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn rollup_resource_window(
    conn: &Connection,
    from_ts: i64,
    to_ts: i64,
    step_s: i64,
) -> Result<u64, String> {
    if from_ts >= to_ts {
        return Ok(0);
    }
    let mut buckets: BTreeMap<i64, Vec<RawResourceRow>> = BTreeMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT ts, queue_depth, in_flight, ram_total_gib, ram_avail_gib,
                        vram_total_gib, vram_free_gib, cpu_pct
                 FROM resource_samples
                 WHERE ts >= ?1 AND ts < ?2
                 ORDER BY ts ASC",
            )
            .map_err(|e| format!("prepare resource_samples rollup failed: {e}"))?;
        let rows = stmt
            .query_map(params![from_ts, to_ts], |r| {
                Ok(RawResourceRow {
                    ts: r.get(0)?,
                    queue_depth: r.get(1)?,
                    in_flight: r.get(2)?,
                    ram_total_gib: r.get(3)?,
                    ram_avail_gib: r.get(4)?,
                    vram_total_gib: r.get(5)?,
                    vram_free_gib: r.get(6)?,
                    cpu_pct: r.get(7)?,
                })
            })
            .map_err(|e| format!("query resource_samples rollup failed: {e}"))?;
        for item in rows {
            let row = item.map_err(|e| format!("decode resource_samples row: {e}"))?;
            let b = row.ts.div_euclid(step_s) * step_s;
            buckets.entry(b).or_default().push(row);
        }
    }

    let mut collapsed = 0u64;
    for (&bucket_ts, rows) in &buckets {
        if rows.len() == 1 && rows[0].ts == bucket_ts {
            continue;
        }
        let min_ts = rows[0].ts;
        let max_ts = rows[rows.len() - 1].ts;
        let mut max_q = 0i64;
        let mut max_inf = 0i64;
        let mut ram_tot = WeightedAcc::default();
        let mut min_ram_avail = None;
        let mut vram_tot = WeightedAcc::default();
        let mut min_vram_free = None;
        let mut cpu_acc = WeightedAcc::default();
        for r in rows {
            max_q = max_q.max(r.queue_depth);
            max_inf = max_inf.max(r.in_flight);
            ram_tot.push(r.ram_total_gib, 1.0);
            min_ram_avail = min_opt(min_ram_avail, r.ram_avail_gib);
            vram_tot.push(r.vram_total_gib, 1.0);
            min_vram_free = min_opt(min_vram_free, r.vram_free_gib);
            cpu_acc.push(r.cpu_pct, 1.0);
        }
        conn.execute(
            "DELETE FROM resource_samples WHERE ts >= ?1 AND ts <= ?2",
            params![min_ts, max_ts],
        )
        .map_err(|e| format!("delete raw resource_samples failed: {e}"))?;
        conn.execute(
            "INSERT OR REPLACE INTO resource_samples
               (ts, queue_depth, in_flight, ram_total_gib, ram_avail_gib,
                vram_total_gib, vram_free_gib, cpu_pct)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                bucket_ts,
                max_q,
                max_inf,
                ram_tot.finish(),
                min_ram_avail,
                vram_tot.finish(),
                min_vram_free,
                cpu_acc.finish(),
            ],
        )
        .map_err(|e| format!("insert rolled resource_samples failed: {e}"))?;
        collapsed += (rows.len().saturating_sub(1)) as u64;
    }
    Ok(collapsed)
}

/// Run one full downsampling, retention pruning, and optional incremental compaction pass.
pub fn run_maintenance_pass(
    conn: &Connection,
    cfg: &StorageConfig,
    now_epoch_s: i64,
    truncate_wal: bool,
) -> Result<MaintenanceReport, String> {
    let raw_cut = now_epoch_s - (cfg.raw_retention_hours.max(1) as i64) * 3600;
    let rollup_5m_cut = now_epoch_s - (cfg.rollup_5m_days.max(1) as i64) * 86_400;
    let keep_days = cfg.retention_days.max(cfg.rollup_5m_days).max(1) as i64;
    let hard_cut = now_epoch_s - keep_days * 86_400;
    let hard_cut_iso = clock::epoch_to_utc_iso(hard_cut);

    let mut rep = MaintenanceReport::default();
    conn.execute_batch("SAVEPOINT db_maint_pass")
        .map_err(|e| format!("start maintenance savepoint failed: {e}"))?;

    let step_res = (|| -> Result<(), String> {
        if table_exists(conn, "energy_samples") {
            let _ = conn.execute("DELETE FROM energy_samples WHERE ts < ?1", params![hard_cut]);
            rep.energy_rolled_up += rollup_energy_window(conn, hard_cut, rollup_5m_cut, 3600)?;
            rep.energy_rolled_up +=
                rollup_energy_window(conn, rollup_5m_cut.max(hard_cut), raw_cut, 300)?;
        }
        if table_exists(conn, "node_energy_samples") {
            let _ = conn.execute(
                "DELETE FROM node_energy_samples WHERE ts < ?1",
                params![hard_cut],
            );
            rep.node_energy_rolled_up +=
                rollup_node_energy_window(conn, hard_cut, rollup_5m_cut, 3600)?;
            rep.node_energy_rolled_up +=
                rollup_node_energy_window(conn, rollup_5m_cut.max(hard_cut), raw_cut, 300)?;
        }
        if table_exists(conn, "resource_samples") {
            let _ = conn.execute(
                "DELETE FROM resource_samples WHERE ts < ?1",
                params![hard_cut],
            );
            rep.resource_rolled_up += rollup_resource_window(conn, hard_cut, rollup_5m_cut, 3600)?;
            rep.resource_rolled_up +=
                rollup_resource_window(conn, rollup_5m_cut.max(hard_cut), raw_cut, 300)?;
        }
        if table_exists(conn, "monitor_samples") {
            let mon_days = keep_days.min(14);
            let _ = crate::monitor::prune_and_downsample(
                conn,
                now_epoch_s,
                cfg.raw_retention_hours.max(1) as i64,
                mon_days,
            );
        }
        for tbl in ["usage", "cloud_usage", "effort_events"] {
            if table_exists(conn, tbl) {
                let n = conn
                    .execute(
                        &format!("DELETE FROM {tbl} WHERE ts < ?1"),
                        params![hard_cut_iso],
                    )
                    .map_err(|e| format!("prune {tbl} failed: {e}"))?;
                rep.history_pruned += n as u64;
            }
        }
        Ok(())
    })();

    match step_res {
        Ok(()) => {
            conn.execute_batch("RELEASE SAVEPOINT db_maint_pass")
                .map_err(|e| format!("release maintenance savepoint failed: {e}"))?;
        }
        Err(e) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT db_maint_pass; RELEASE SAVEPOINT db_maint_pass;",
            );
            return Err(e);
        }
    }

    if cfg.auto_compact {
        if let Ok(cstats) =
            crate::db_pragmas::incremental_compact(conn, COMPACT_BATCH_PAGES, truncate_wal)
        {
            rep.pages_freed = cstats.pages_freed;
        }
        let _ = crate::mem_diet::trim_allocator_heap();
    }
    Ok(rep)
}

/// Spawn periodic background database maintenance (initial pass after 15s, then every 600s).
pub fn spawn_maintenance_loop(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(INITIAL_DELAY).await;
        loop {
            let storage_cfg = state
                .config
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .storage
                .clone();
            let usage = state.usage.clone();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let _ = tokio::task::spawn_blocking(move || {
                let handle = usage.conn_handle();
                let conn = handle.lock().unwrap_or_else(|e| e.into_inner());
                let _ = run_maintenance_pass(&conn, &storage_cfg, now, false);
            })
            .await;
            tokio::time::sleep(MAINT_INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests {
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
        // 48 hours ago -> older than 6h raw window, inside 7d 300s rollup window.
        let bucket_start = ((now - 2 * 86_400) / 300) * 300;
        // Baseline row just before bucket: 10.0 Wh.
        insert_test_energy(&conn, bucket_start - 5, 100.0, 5.0, 10.0);
        // Pre-restart rows inside bucket: climbs 10.0 -> 12.5 Wh (+2.5 Wh).
        insert_test_energy(&conn, bucket_start + 5, 180.0, 5.0, 11.0);
        insert_test_energy(&conn, bucket_start + 10, 180.0, 5.0, 12.5);
        // Daemon restart mid-bucket: Wh counter resets to 0.0 and climbs to 1.5 Wh (+1.5 Wh).
        insert_test_energy(&conn, bucket_start + 15, 120.0, 5.0, 0.0);
        insert_test_energy(&conn, bucket_start + 20, 120.0, 5.0, 1.5);

        let ecfg = EnergyConfig::default();
        let before = summarize(&conn, &ecfg, "7d", now).unwrap();
        let raw_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM energy_samples", [], |r| r.get(0))
            .unwrap();
        assert_eq!(raw_count, 5);

        let rep = run_maintenance_pass(&conn, &StorageConfig::default(), now, false).unwrap();
        assert!(rep.energy_rolled_up > 0);
        // Second pass on already-folded data must be an idempotent no-op.
        let rep2 = run_maintenance_pass(&conn, &StorageConfig::default(), now, false).unwrap();
        assert_eq!(rep2.energy_rolled_up, 0);

        let after = summarize(&conn, &ecfg, "7d", now).unwrap();
        let post_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM energy_samples", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            post_count, 3,
            "expected 5 rows compressed to baseline + pre-reset + post-reset, got {post_count}"
        );
        assert!(
            (before.gpu_kwh.unwrap() - after.gpu_kwh.unwrap()).abs() < 1e-9,
            "gpu_kwh drifted: before={:?} after={:?}",
            before.gpu_kwh,
            after.gpu_kwh
        );
        assert!(
            (before.wall_kwh.unwrap() - after.wall_kwh.unwrap()).abs() < 1e-9,
            "wall_kwh drifted: before={:?} after={:?}",
            before.wall_kwh,
            after.wall_kwh
        );
        assert!((before.covered_seconds - after.covered_seconds).abs() < 1e-6);
    }

    #[test]
    fn node_energy_and_resource_rollup_and_30d_usage_pruning() {
        let conn = Connection::open_in_memory().unwrap();
        crate::schema::migrate_usage_db(&conn).unwrap();
        let now = 1_800_000_000i64;
        let b5m = ((now - 12 * 3600) / 300) * 300; // 12h ago -> 5m bucket
        let b1h = ((now - 10 * 86_400) / 3600) * 3600; // 10d ago -> 1h bucket
        let expired = now - 35 * 86_400; // 35d ago -> pruned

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
        assert_eq!(res_cnt, 2, "expected 1 5m row + 1 1h row after pruning expired");
        let peak_q: i64 = conn
            .query_row(
                "SELECT queue_depth FROM resource_samples WHERE ts = ?1",
                params![b5m],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(peak_q, 30, "expected MAX(queue_depth) preserved");
        let usage_cnt: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(usage_cnt, 1);
    }
}
