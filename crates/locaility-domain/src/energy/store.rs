// crates/locaility-domain/src/energy/store.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! SQLite schema, retention pruning, and Wh integration storage for `crate::energy`.

use rusqlite::Connection;

use super::EnergyReading;

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS energy_samples (
  ts INTEGER PRIMARY KEY,
  gpu_w REAL,
  cpu_w REAL,
  total_w REAL,
  generation_w REAL,
  net_w REAL,
  interval_s REAL,
  gpu_wh REAL,
  cpu_wh REAL,
  generation_wh REAL,
  cpu_estimated INTEGER NOT NULL DEFAULT 0,
  wall_w REAL,
  wall_wh REAL NOT NULL DEFAULT 0.0
);
CREATE TABLE IF NOT EXISTS node_energy_samples (
  node TEXT NOT NULL,
  ts INTEGER NOT NULL,
  gpu_w REAL,
  cpu_w REAL,
  total_w REAL,
  wall_w REAL,
  tare_w REAL,
  interval_s REAL,
  gpu_wh REAL NOT NULL DEFAULT 0.0,
  cpu_wh REAL NOT NULL DEFAULT 0.0,
  wall_wh REAL NOT NULL DEFAULT 0.0,
  cpu_estimated INTEGER NOT NULL DEFAULT 0,
  ups_state TEXT,
  battery_pct REAL,
  PRIMARY KEY (node, ts)
);";

/// Additive migration, called next to `monitor::migrate` in `UsageDb::new`.
pub fn migrate(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA)
        .map_err(|e| format!("energy migration failed: {e}"))?;
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(energy_samples)")
        .and_then(|mut st| {
            Ok(st
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect())
        })
        .unwrap_or_default();
    if !cols.iter().any(|n| n == "cpu_estimated") {
        conn.execute(
            "ALTER TABLE energy_samples ADD COLUMN cpu_estimated INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("energy migration add cpu_estimated: {e}"))?;
    }
    if !cols.iter().any(|n| n == "wall_w") {
        conn.execute("ALTER TABLE energy_samples ADD COLUMN wall_w REAL", [])
            .map_err(|e| format!("energy migration add wall_w: {e}"))?;
    }
    if !cols.iter().any(|n| n == "wall_wh") {
        conn.execute(
            "ALTER TABLE energy_samples ADD COLUMN wall_wh REAL NOT NULL DEFAULT 0.0",
            [],
        )
        .map_err(|e| format!("energy migration add wall_wh: {e}"))?;
    }
    Ok(())
}

/// Delete samples older than the retention window.
pub fn prune(conn: &Connection, now: i64, retention_days: i64) -> Result<u64, String> {
    let cutoff = now - retention_days.max(1) * 86_400;
    let n = conn
        .execute("DELETE FROM energy_samples WHERE ts < ?1", [cutoff])
        .map_err(|e| e.to_string())?;
    let _ = conn.execute("DELETE FROM node_energy_samples WHERE ts < ?1", [cutoff]);
    Ok(n as u64)
}

/// Integrated energy state: cumulative Wh per sensor since boot.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WhState {
    pub gpu_wh: f64,
    pub cpu_wh: f64,
    pub generation_wh: f64,
    pub wall_wh: f64,
}

/// A stored sample row.
#[derive(Debug, Clone, Copy)]
pub struct EnergySample {
    pub ts: i64,
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
    pub total_w: Option<f64>,
    pub generation_w: Option<f64>,
    pub net_w: Option<f64>,
    pub interval_s: f64,
    pub gpu_wh: f64,
    pub cpu_wh: f64,
    pub generation_wh: f64,
    /// True when cpu_w came from the utilization estimate.
    pub cpu_estimated: bool,
    /// Optional UPS wall draw in watts (issue #65).
    pub wall_w: Option<f64>,
    /// Cumulative integrated wall Wh since boot.
    pub wall_wh: f64,
}

/// Integrate one reading into the cumulative Wh state. `prev` is the prior
/// `(ts, reading, wh)`; gaps longer than 10x the interval skip that step's
/// accumulation (the counter carries over unchanged), and the first reading
/// only seeds the counters.
pub fn integrate(
    prev: Option<(i64, EnergyReading, WhState)>,
    ts: i64,
    cur: EnergyReading,
    interval_s: u64,
) -> (WhState, f64) {
    let Some((prev_ts, prev_r, mut wh)) = prev else {
        return (WhState::default(), interval_s as f64);
    };
    let elapsed = (ts - prev_ts).max(0) as f64;
    let gap = elapsed > (interval_s.max(1) as f64) * 10.0;
    let hours = elapsed / 3600.0;
    if !gap && elapsed > 0.0 {
        let avg = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(x), Some(y)) => Some((x + y) / 2.0),
            _ => None,
        };
        if let Some(w) = avg(prev_r.gpu_w, cur.gpu_w) {
            wh.gpu_wh += w * hours;
        }
        if let Some(w) = avg(prev_r.cpu_w, cur.cpu_w) {
            wh.cpu_wh += w * hours;
        }
        if let Some(w) = avg(prev_r.generation_w, cur.generation_w) {
            wh.generation_wh += w * hours;
        }
        if let Some(w) = avg(prev_r.wall_w, cur.wall_w) {
            wh.wall_wh += w * hours;
        }
    }
    (wh, elapsed)
}

/// Insert one sample row (latest-wins on the ts primary key).
pub fn insert_sample(conn: &Connection, s: &EnergySample) -> Result<(), String> {
    conn.execute(
        "INSERT INTO energy_samples
           (ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
            gpu_wh, cpu_wh, generation_wh, cpu_estimated, wall_w, wall_wh)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(ts) DO UPDATE SET
           gpu_w=excluded.gpu_w, cpu_w=excluded.cpu_w, total_w=excluded.total_w,
           generation_w=excluded.generation_w, net_w=excluded.net_w,
           interval_s=excluded.interval_s, gpu_wh=excluded.gpu_wh,
           cpu_wh=excluded.cpu_wh, generation_wh=excluded.generation_wh,
           cpu_estimated=excluded.cpu_estimated, wall_w=excluded.wall_w,
           wall_wh=excluded.wall_wh",
        rusqlite::params![
            s.ts,
            s.gpu_w,
            s.cpu_w,
            s.total_w,
            s.generation_w,
            s.net_w,
            s.interval_s,
            s.gpu_wh,
            s.cpu_wh,
            s.generation_wh,
            s.cpu_estimated as i64,
            s.wall_w,
            s.wall_wh
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Build the row (and net fields) from a reading plus integrated counters.
pub fn build_sample(ts: i64, r: &EnergyReading, wh: WhState, interval_s: f64) -> EnergySample {
    let total_w = match (r.gpu_w, r.cpu_w) {
        (Some(g), Some(c)) => Some(g + c),
        (Some(g), None) => Some(g),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    };
    let net_base = r.wall_w.or(total_w);
    let net_w = match (net_base, r.generation_w) {
        (Some(t), Some(g)) => Some(t - g),
        _ => None,
    };
    EnergySample {
        ts,
        gpu_w: r.gpu_w,
        cpu_w: r.cpu_w,
        total_w,
        generation_w: r.generation_w,
        net_w,
        interval_s,
        gpu_wh: wh.gpu_wh,
        cpu_wh: wh.cpu_wh,
        generation_wh: wh.generation_wh,
        cpu_estimated: r.cpu_estimated,
        wall_w: r.wall_w,
        wall_wh: wh.wall_wh,
    }
}

fn row_to_sample(row: &rusqlite::Row<'_>) -> rusqlite::Result<EnergySample> {
    Ok(EnergySample {
        ts: row.get(0)?,
        gpu_w: row.get(1)?,
        cpu_w: row.get(2)?,
        total_w: row.get(3)?,
        generation_w: row.get(4)?,
        net_w: row.get(5)?,
        interval_s: row.get(6)?,
        gpu_wh: row.get(7)?,
        cpu_wh: row.get(8)?,
        generation_wh: row.get(9)?,
        cpu_estimated: row.get::<_, i64>(10).unwrap_or(0) != 0,
        wall_w: row.get(11).unwrap_or(None),
        wall_wh: row.get(12).unwrap_or(0.0),
    })
}

/// Latest stored row, newest first.
pub fn latest_sample(conn: &Connection) -> Result<Option<EnergySample>, String> {
    let row = conn
        .query_row(
            "SELECT ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
                    gpu_wh, cpu_wh, generation_wh, cpu_estimated, wall_w, wall_wh
             FROM energy_samples ORDER BY ts DESC LIMIT 1",
            [],
            row_to_sample,
        )
        .ok();
    Ok(row)
}

/// Rows in `[from, to]`, oldest first.
pub fn samples_in_range(
    conn: &Connection,
    from: i64,
    to: i64,
    limit: Option<usize>,
) -> Result<Vec<EnergySample>, String> {
    let mut sql = String::from(
        "SELECT ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
                gpu_wh, cpu_wh, generation_wh, cpu_estimated, wall_w, wall_wh
         FROM energy_samples WHERE ts >= ?1 AND ts <= ?2 ORDER BY ts ASC",
    );
    if let Some(l) = limit {
        sql.push_str(&format!(" LIMIT {l}"));
    }
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![from, to], row_to_sample)
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| e.to_string())?);
    }
    Ok(out)
}

/// Last row at or before `ts` (the integration baseline for a range summary).
pub fn sample_before(conn: &Connection, ts: i64) -> Result<Option<EnergySample>, String> {
    let row = conn
        .query_row(
            "SELECT ts, gpu_w, cpu_w, total_w, generation_w, net_w, interval_s,
                    gpu_wh, cpu_wh, generation_wh, cpu_estimated, wall_w, wall_wh
             FROM energy_samples WHERE ts <= ?1 ORDER BY ts DESC LIMIT 1",
            [ts],
            row_to_sample,
        )
        .ok();
    Ok(row)
}
