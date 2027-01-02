// crates/locaility-server/src/admin/history_routing.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Historical routing-source aggregation for `GET /admin/history` (`routing` slice):
//! buckets `usage.reason` across `bandit_primary`, `bandit_cloud_bypass`, `fallback_*`,
//! and direct `pinned` local requests without modifying any frozen SQLite schema.

use std::collections::BTreeMap;

use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};

const ROUTING_QUERY: &str = concat!(
    "SELECT CAST(strftime('%s', ts) AS INTEGER), kind, reason FROM usage ",
    "WHERE ts >= ?1 AND COALESCE(agent, '') != 'locaility-bench' ",
    "AND (kind = 'skip' OR outcome IS NULL OR outcome = 'ok') ORDER BY ts"
);

fn bucket_index(ts: i64, start: i64, step: i64, last: usize) -> usize {
    let clamped = ts.max(start);
    (((clamped - start) / step.max(1)) as usize).min(last)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn empty_payload() -> Value {
    json!({
        "bandit_primary": [],
        "bandit_cloud_bypass": [],
        "fallback": [],
        "pinned": [],
        "totals": {
            "auto_routed": 0,
            "bandit_primary": 0,
            "bandit_cloud_bypass": 0,
            "fallback": 0,
            "pinned": 0,
            "bandit_share_pct": 0.0
        },
        "by_source": {}
    })
}

/// Aggregate routing decisions from `usage` into per-bucket time series and totals.
pub fn query_routing_history(
    conn: &Connection,
    start_iso: &str,
    start: i64,
    end: i64,
    bucket: i64,
    n_buckets: usize,
) -> Value {
    if n_buckets == 0 {
        return empty_payload();
    }
    let mut bandit_primary = vec![0i64; n_buckets];
    let mut bandit_cloud_bypass = vec![0i64; n_buckets];
    let mut fallback = vec![0i64; n_buckets];
    let mut pinned = vec![0i64; n_buckets];
    let mut by_source: BTreeMap<String, i64> = BTreeMap::new();

    let last = n_buckets.saturating_sub(1);
    let step = bucket.max(1);
    let Ok(mut stmt) = conn.prepare(ROUTING_QUERY) else {
        return empty_payload();
    };
    let Ok(rows) = stmt.query_map(params![start_iso], |row| {
        Ok((
            row.get::<_, Option<i64>>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    }) else {
        return empty_payload();
    };

    for (ts_opt, kind, reason) in rows.flatten() {
        let Some(ts) = ts_opt else {
            continue;
        };
        if ts < start || ts > end {
            continue;
        }
        let idx = bucket_index(ts, start, step, last);
        let r = reason.as_deref().unwrap_or("");
        let is_local = kind == "local";
        let is_bp = is_local && r == "bandit_primary";
        let is_bcb = r == "bandit_cloud_bypass";
        let is_fb = is_local && r.starts_with("fallback_");

        if is_bp || is_bcb || is_fb {
            *by_source.entry(r.to_string()).or_insert(0) += 1;
        }
        if is_bp {
            bandit_primary[idx] += 1;
        } else if is_bcb {
            bandit_cloud_bypass[idx] += 1;
        } else if is_fb {
            fallback[idx] += 1;
        } else if is_local {
            pinned[idx] += 1;
        }
    }

    let bp: i64 = bandit_primary.iter().sum();
    let bcb: i64 = bandit_cloud_bypass.iter().sum();
    let fb: i64 = fallback.iter().sum();
    let pn: i64 = pinned.iter().sum();
    let auto_routed = bp + bcb + fb;
    let bandit_share_pct = if auto_routed == 0 {
        0.0
    } else {
        round1(((bp + bcb) as f64 * 100.0) / auto_routed as f64)
    };
    let by_source_map: Map<String, Value> = by_source
        .into_iter()
        .map(|(k, v)| (k, Value::from(v)))
        .collect();

    json!({
        "bandit_primary": bandit_primary,
        "bandit_cloud_bypass": bandit_cloud_bypass,
        "fallback": fallback,
        "pinned": pinned,
        "totals": {
            "auto_routed": auto_routed,
            "bandit_primary": bp,
            "bandit_cloud_bypass": bcb,
            "fallback": fb,
            "pinned": pn,
            "bandit_share_pct": bandit_share_pct
        },
        "by_source": by_source_map
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_EPOCH: i64 = 1_704_067_200; // 2024-01-01T00:00:00Z

    fn db() -> Connection {
        let conn = Connection::open_in_memory().expect("open in memory db");
        conn.execute_batch(&crate::usage::schema())
            .expect("apply usage schema");
        conn
    }

    fn seed(
        conn: &Connection,
        ts: &str,
        kind: &str,
        reason: Option<&str>,
        outcome: Option<&str>,
        agent: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO usage (ts, kind, reason, outcome, agent) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ts, kind, reason, outcome, agent.unwrap_or("unknown")],
        )
        .expect("seed usage row");
    }

    #[test]
    fn bucket_indexing_clamps_to_window() {
        assert_eq!(bucket_index(0, 0, 60, 4), 0);
        assert_eq!(bucket_index(59, 0, 60, 4), 0);
        assert_eq!(bucket_index(60, 0, 60, 4), 1);
        assert_eq!(bucket_index(99_999, 0, 60, 4), 4);
        assert_eq!(bucket_index(125, 120, 0, 2), 2);
    }

    #[test]
    fn routing_history_buckets_bandit_bypass_fallback_and_pinned() {
        let conn = db();
        seed(
            &conn,
            "2024-01-01T00:00:10Z",
            "local",
            Some("bandit_primary"),
            Some("ok"),
            None,
        );
        seed(
            &conn,
            "2024-01-01T00:00:30Z",
            "local",
            Some("bandit_cloud_bypass"),
            Some("ok"),
            None,
        );
        seed(
            &conn,
            "2024-01-01T00:01:10Z",
            "local",
            Some("fallback_cold_start"),
            Some("ok"),
            None,
        );
        seed(
            &conn,
            "2024-01-01T00:01:30Z",
            "local",
            None,
            Some("ok"),
            None,
        );
        seed(
            &conn,
            "2024-01-01T00:00:45Z",
            "skip",
            Some("bandit_cloud_bypass"),
            None,
            None,
        );
        // Excluded benchmark runner row.
        seed(
            &conn,
            "2024-01-01T00:00:15Z",
            "local",
            Some("bandit_primary"),
            Some("ok"),
            Some("locaility-bench"),
        );

        let out = query_routing_history(
            &conn,
            "2024-01-01T00:00:00Z",
            BASE_EPOCH,
            BASE_EPOCH + 600,
            60,
            10,
        );
        assert_eq!(out["bandit_primary"][0], 1);
        assert_eq!(out["bandit_cloud_bypass"][0], 2);
        assert_eq!(out["fallback"][1], 1);
        assert_eq!(out["pinned"][1], 1);
        assert_eq!(out["totals"]["auto_routed"], 4);
        assert_eq!(out["totals"]["pinned"], 1);
        assert_eq!(out["totals"]["bandit_share_pct"], 75.0);
        assert_eq!(out["by_source"]["bandit_primary"], 1);
        assert_eq!(out["by_source"]["bandit_cloud_bypass"], 2);
        assert_eq!(out["by_source"]["fallback_cold_start"], 1);
    }
}
