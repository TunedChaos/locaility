// crates/locaility-domain/src/bandit/strategy_history.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Historical model performance stats and observed per-(node, device, model)
//! throughput loaded from SQLite `usage` and `benchmarks` tables (issues #30, #48).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::clock;
use crate::selector::SlotSnapshot;

const USAGE_WINDOW_DAYS: i64 = 30;

/// Aggregated recent usage and benchmark performance for one configured model.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct ModelPerfStats {
    pub samples: u64,
    pub avg_tok_s: f64,
    pub avg_ttft_ms: f64,
    pub error_rate: f64,
    pub clean_first_pass_rate: f64,
    pub bench_pass_rate: Option<f64>,
    pub bench_wins: u64,
}

impl ModelPerfStats {
    /// Blended quality and speed score in `[0.0, 1.0]`. Zero when no data exists.
    pub fn composite_score(&self) -> f64 {
        if self.samples == 0 && self.bench_pass_rate.is_none() {
            return 0.0;
        }
        let mut score = 0.0;
        if let Some(bp) = self.bench_pass_rate {
            score += 0.35 * bp.clamp(0.0, 1.0);
            score += 0.10 * ((self.bench_wins as f64) / 10.0).clamp(0.0, 1.0);
        }
        score += 0.25 * self.clean_first_pass_rate.clamp(0.0, 1.0);
        score += 0.20 * (self.avg_tok_s / 100.0).clamp(0.0, 1.0);
        score -= 0.10 * self.error_rate.clamp(0.0, 1.0);
        score -= 0.10 * (self.avg_ttft_ms / 5000.0).clamp(0.0, 1.0);
        score.clamp(0.0, 1.0)
    }
}

/// Observed local inference throughput for one `(node, device, model)` tuple.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct ObservedThroughput {
    pub node: String,
    pub device: String,
    pub model: String,
    pub tok_per_s: f64,
    pub ttft_ms: f64,
    pub samples: u64,
}

fn now_epoch_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        params![name],
        |_| Ok(()),
    )
    .is_ok()
}

/// Load 30-day per-model usage and benchmark aggregates from `conn`.
/// Missing tables are ignored so fresh or minimal databases never fail.
pub fn load_model_perf_stats(conn: &Connection) -> BTreeMap<String, ModelPerfStats> {
    let mut out: BTreeMap<String, ModelPerfStats> = BTreeMap::new();
    let cutoff = clock::epoch_to_utc_iso(now_epoch_s() - USAGE_WINDOW_DAYS * 86_400);

    if table_exists(conn, "usage") {
        let sql = "SELECT model,
                   COUNT(*),
                   COALESCE(AVG(CASE WHEN completion_tokens > 0 AND latency_ms > 0
                                THEN (completion_tokens * 1000.0) / latency_ms END), 0.0),
                   COALESCE(AVG(CASE WHEN ttft_ms > 0 THEN ttft_ms END), 0.0),
                   COALESCE(SUM(CASE WHEN outcome IS NOT NULL AND outcome != 'ok' THEN 1 ELSE 0 END), 0),
                   COALESCE(SUM(CASE WHEN clean_first_pass = 1 THEN 1 ELSE 0 END), 0),
                   COALESCE(SUM(CASE WHEN clean_first_pass IS NOT NULL THEN 1 ELSE 0 END), 0)
            FROM usage
            WHERE kind = 'local' AND COALESCE(agent, '') != 'locaility-bench' AND model IS NOT NULL AND ts >= ?1
            GROUP BY model";
        if let Ok(mut stmt) = conn.prepare(sql) {
            if let Ok(mut rows) = stmt.query(params![cutoff]) {
                while let Ok(Some(row)) = rows.next() {
                    let model: String = row.get(0).unwrap_or_default();
                    if model.is_empty() {
                        continue;
                    }
                    let samples = row.get::<_, i64>(1).unwrap_or(0).max(0) as u64;
                    let avg_tok_s = row.get::<_, f64>(2).unwrap_or(0.0).max(0.0);
                    let avg_ttft_ms = row.get::<_, f64>(3).unwrap_or(0.0).max(0.0);
                    let errors = row.get::<_, i64>(4).unwrap_or(0).max(0) as u64;
                    let cleans = row.get::<_, i64>(5).unwrap_or(0).max(0) as u64;
                    let clean_denom = row.get::<_, i64>(6).unwrap_or(0).max(0) as u64;
                    let entry = out.entry(model).or_default();
                    entry.samples = samples;
                    entry.avg_tok_s = avg_tok_s;
                    entry.avg_ttft_ms = avg_ttft_ms;
                    entry.error_rate = if samples > 0 {
                        errors as f64 / samples as f64
                    } else {
                        0.0
                    };
                    entry.clean_first_pass_rate = if clean_denom > 0 {
                        cleans as f64 / clean_denom as f64
                    } else if samples > 0 {
                        1.0 - entry.error_rate
                    } else {
                        0.0
                    };
                }
            }
        }
    }

    if table_exists(conn, "benchmarks") {
        let mut sums: BTreeMap<String, (f64, u64, f64, f64, u64)> = BTreeMap::new();
        let sql = "SELECT incumbent, challenger, incumbent_pass_rate, challenger_pass_rate,
                          incumbent_tok_s, challenger_tok_s, incumbent_ttft_ms, challenger_ttft_ms,
                          winner
                   FROM benchmarks";
        if let Ok(mut stmt) = conn.prepare(sql) {
            if let Ok(mut rows) = stmt.query([]) {
                while let Ok(Some(row)) = rows.next() {
                    let inc: String = row.get(0).unwrap_or_default();
                    let chal: String = row.get(1).unwrap_or_default();
                    let inc_pass: f64 = row.get(2).unwrap_or(0.0);
                    let chal_pass: f64 = row.get(3).unwrap_or(0.0);
                    let inc_tok: f64 = row.get(4).unwrap_or(0.0);
                    let chal_tok: f64 = row.get(5).unwrap_or(0.0);
                    let inc_ttft: f64 = row.get(6).unwrap_or(0.0);
                    let chal_ttft: f64 = row.get(7).unwrap_or(0.0);
                    let winner: String = row.get(8).unwrap_or_default();

                    if !inc.is_empty() {
                        let e = sums.entry(inc).or_default();
                        e.0 += inc_pass.clamp(0.0, 1.0);
                        e.1 += 1;
                        e.2 += inc_tok.max(0.0);
                        e.3 += inc_ttft.max(0.0);
                        if winner == "incumbent" {
                            e.4 += 1;
                        }
                    }
                    if !chal.is_empty() {
                        let e = sums.entry(chal).or_default();
                        e.0 += chal_pass.clamp(0.0, 1.0);
                        e.1 += 1;
                        e.2 += chal_tok.max(0.0);
                        e.3 += chal_ttft.max(0.0);
                        if winner == "challenger" {
                            e.4 += 1;
                        }
                    }
                }
            }
        }
        for (model, (pass_sum, count, tok_sum, ttft_sum, wins)) in sums {
            if count == 0 {
                continue;
            }
            let entry = out.entry(model).or_default();
            entry.bench_pass_rate = Some((pass_sum / count as f64).clamp(0.0, 1.0));
            entry.bench_wins = wins;
            if entry.avg_tok_s <= 0.0 && tok_sum > 0.0 {
                entry.avg_tok_s = tok_sum / count as f64;
            }
            if entry.avg_ttft_ms <= 0.0 && ttft_sum > 0.0 {
                entry.avg_ttft_ms = ttft_sum / count as f64;
            }
        }
    }

    out
}

/// Best-effort CLI/MCP helper: open `<state_dir>/locaility.db` read-only if
/// present and load model performance history.
pub fn load_model_perf_from_state_dir(state_dir: &Path) -> BTreeMap<String, ModelPerfStats> {
    let db_path = state_dir.join("locaility.db");
    if !db_path.is_file() {
        return BTreeMap::new();
    }
    match Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(conn) => {
            let _ = crate::db_pragmas::apply_readonly_pragmas(&conn);
            load_model_perf_stats(&conn)
        }
        Err(_) => BTreeMap::new(),
    }
}

/// Load observed per-`(node, device, model)` throughput from recent usage rows,
/// mapping each row's `slot` onto `(node, device)` via `slots`.
pub fn load_observed_throughput(
    conn: &Connection,
    slots: &[SlotSnapshot],
) -> Vec<ObservedThroughput> {
    if !table_exists(conn, "usage") {
        return Vec::new();
    }
    let cutoff = clock::epoch_to_utc_iso(now_epoch_s() - USAGE_WINDOW_DAYS * 86_400);
    let slot_map: BTreeMap<&str, (&str, &str)> = slots
        .iter()
        .map(|s| (s.name.as_str(), (s.norm_node(), s.device.as_str())))
        .collect();
    let sql = "SELECT COALESCE(slot, ''), model,
                      COUNT(*),
                      COALESCE(AVG((completion_tokens * 1000.0) / latency_ms), 0.0),
                      COALESCE(AVG(CASE WHEN ttft_ms > 0 THEN ttft_ms END), 0.0)
               FROM usage
               WHERE kind = 'local'
                 AND COALESCE(agent, '') != 'locaility-bench'
                 AND model IS NOT NULL
                 AND completion_tokens > 0
                 AND latency_ms > 0
                 AND ts >= ?1
               GROUP BY slot, model";
    let mut grouped: BTreeMap<(String, String, String), (f64, f64, u64)> = BTreeMap::new();
    if let Ok(mut stmt) = conn.prepare(sql) {
        if let Ok(mut rows) = stmt.query(params![cutoff]) {
            while let Ok(Some(row)) = rows.next() {
                let slot_name: String = row.get(0).unwrap_or_default();
                let model: String = row.get(1).unwrap_or_default();
                if model.is_empty() {
                    continue;
                }
                let samples = row.get::<_, i64>(2).unwrap_or(0).max(0) as u64;
                let tok_s = row.get::<_, f64>(3).unwrap_or(0.0).max(0.0);
                let ttft_ms = row.get::<_, f64>(4).unwrap_or(0.0).max(0.0);
                if samples == 0 || tok_s <= 0.0 {
                    continue;
                }
                let (node, dev) = slot_map
                    .get(slot_name.as_str())
                    .copied()
                    .unwrap_or(("local", "gpu"));
                let key = (node.to_string(), dev.to_ascii_lowercase(), model);
                let acc = grouped.entry(key).or_default();
                acc.0 += tok_s * samples as f64;
                acc.1 += ttft_ms * samples as f64;
                acc.2 += samples;
            }
        }
    }
    grouped
        .into_iter()
        .filter(|(_, (_, _, n))| *n > 0)
        .map(|((node, device, model), (tok_sum, ttft_sum, samples))| {
            let n = samples as f64;
            ObservedThroughput {
                node,
                device,
                model,
                tok_per_s: ((tok_sum / n) * 10.0).round() / 10.0,
                ttft_ms: ((ttft_sum / n) * 10.0).round() / 10.0,
                samples,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_usage_and_benchmark_history_and_throughput() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        conn.execute_batch(
            "CREATE TABLE benchmarks (
                id INTEGER PRIMARY KEY, ts TEXT NOT NULL, role TEXT NOT NULL,
                incumbent TEXT NOT NULL, challenger TEXT NOT NULL,
                incumbent_pass_rate REAL NOT NULL, challenger_pass_rate REAL NOT NULL,
                incumbent_tok_s REAL NOT NULL, challenger_tok_s REAL NOT NULL,
                incumbent_ttft_ms REAL NOT NULL, challenger_ttft_ms REAL NOT NULL,
                winner TEXT NOT NULL, promoted INTEGER NOT NULL DEFAULT 0,
                details_json TEXT NOT NULL
            );",
        )
        .unwrap();
        let now = clock::utc_now_iso();
        conn.execute(
            "INSERT INTO usage (ts, kind, model, slot, outcome, completion_tokens, latency_ms, ttft_ms, clean_first_pass)
             VALUES (?1, 'local', 'fast-model', 'gpu0', 'ok', 200, 2000, 120, 1)",
            params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage (ts, kind, model, slot, outcome, completion_tokens, latency_ms, ttft_ms, clean_first_pass)
             VALUES (?1, 'local', 'slow-model', 'cpu0', 'error', 20, 4000, 2500, 0)",
            params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmarks (ts, role, incumbent, challenger, incumbent_pass_rate, challenger_pass_rate,
                incumbent_tok_s, challenger_tok_s, incumbent_ttft_ms, challenger_ttft_ms, winner, promoted, details_json)
             VALUES (?1, 'coding', 'slow-model', 'fast-model', 0.4, 0.9, 10.0, 95.0, 900.0, 150.0, 'challenger', 1, '{}')",
            params![now],
        )
        .unwrap();

        let stats = load_model_perf_stats(&conn);
        let fast = stats.get("fast-model").unwrap();
        let slow = stats.get("slow-model").unwrap();
        assert_eq!(fast.samples, 1);
        assert!((fast.avg_tok_s - 100.0).abs() < 0.5);
        assert_eq!(fast.bench_wins, 1);
        assert_eq!(fast.bench_pass_rate, Some(0.9));
        assert!(fast.composite_score() > slow.composite_score());

        let slots = vec![
            SlotSnapshot {
                name: "gpu0".into(),
                node: "local".into(),
                device: "gpu".into(),
                ..SlotSnapshot::default()
            },
            SlotSnapshot {
                name: "cpu0".into(),
                node: "worker-a".into(),
                device: "cpu".into(),
                ..SlotSnapshot::default()
            },
        ];
        let tp = load_observed_throughput(&conn, &slots);
        assert_eq!(tp.len(), 2);
        let gpu_tp = tp.iter().find(|t| t.model == "fast-model").unwrap();
        assert_eq!(gpu_tp.node, "local");
        assert_eq!(gpu_tp.device, "gpu");
        assert!((gpu_tp.tok_per_s - 100.0).abs() < 0.5);
    }
}
