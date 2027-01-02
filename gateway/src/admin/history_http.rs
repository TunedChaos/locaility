// gateway/src/admin/history_http.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP handler (`GET /admin/history`), `UsageDb` connection handle accessor,
//! and additive migration/savings unit tests for `history`.

use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use rusqlite::Connection;
use serde_json::json;

use super::build;
#[cfg(test)]
use super::{has_column, migrate, MAX_POINTS, RANGES};
use crate::error::{json_response, unauthorized_response};
use crate::state::AppState;
use crate::usage::UsageDb;

#[derive(serde::Deserialize)]
pub struct HistoryQuery {
    range: Option<String>,
}

impl UsageDb {
    pub fn conn_handle(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }
}

pub async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let range = q.range.unwrap_or_else(|| "1h".to_string());
    let rates = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.gateway.cloud_input_usd_per_1m,
            cfg.gateway.cloud_output_usd_per_1m,
        )
    };
    let conn = state.usage.conn_handle();
    let payload = tokio::task::spawn_blocking(move || {
        let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
        build(&conn, &range, rates)
    })
    .await
    .ok()
    .flatten();
    match payload {
        Some(v) => json_response(StatusCode::OK, &v),
        None => json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": "range must be one of 1m, 5m, 15m, 30m, 1h, 24h, 7d, 30d", "type": "invalid_request_error"}}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::*;
    use crate::clock;

    #[test]
    fn migration_is_additive_and_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        conn.execute("INSERT INTO schema_version (version) VALUES (1)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO usage (ts, kind) VALUES ('2026-01-01T00:00:00+00:00', 'local')",
            [],
        )
        .unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        assert!(has_column(&conn, "usage", "ttft_ms"));
        assert!(has_column(&conn, "usage", "cached_prompt_tokens"));
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'cloud_usage'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1);
        let v: i64 = conn
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn savings_use_shared_calc_and_recorded_cloud_usage() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        migrate(&conn).unwrap();
        let now_iso = clock::utc_now_iso();
        conn.execute(
            "INSERT INTO usage (ts, kind, prompt_tokens, completion_tokens, cached_prompt_tokens) \
             VALUES (?1, 'local', 2000, 1000, 1000)",
            params![now_iso],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cloud_usage (ts, agent, task_id, tokens_in, tokens_out, cached_tokens) \
             VALUES (?1, 'tester', 'task-a', 1200, 300, 200)",
            params![now_iso],
        )
        .unwrap();
        let v = build(&conn, "30d", (3.0, 15.0)).unwrap();
        let s = &v["savings"];
        assert_eq!(s["new_prompt_tokens"], 1000);
        assert_eq!(s["cached_prompt_tokens"], 1000);
        assert!((s["est_cloud_saved_usd"].as_f64().unwrap() - 0.0183).abs() < 1e-9);
        assert_eq!(s["is_estimate"], true);
        assert_eq!(s["cloud_requests"], 1);
        assert_eq!(s["cloud_tokens_in"], 1200);
        assert_eq!(s["cloud_tokens_out"], 300);
        assert_eq!(s["cloud_cached_tokens"], 200);
        assert_eq!(s["savings_basis"], "gross_upper_bound_first_pass");
        assert_eq!(s["retry_requests"], 0);

        conn.execute(
            "INSERT INTO usage (ts, kind, task_id, rounds, is_retry, prompt_tokens, completion_tokens) \
             VALUES (?1, 'local', 'task-a', 2, 1, 5000, 2000)",
            params![now_iso],
        )
        .unwrap();
        let v2 = build(&conn, "30d", (3.0, 15.0)).unwrap();
        let s2 = &v2["savings"];
        assert!((s2["est_cloud_saved_usd"].as_f64().unwrap() - 0.0183).abs() < 1e-9);
        assert_eq!(s2["retry_requests"], 1);
        assert_eq!(s2["retry_tokens"], 7000);
        assert!((s2["retry_ratio"].as_f64().unwrap() - 0.5).abs() < 1e-9);
        assert!(s2["est_retry_churn_usd"].as_f64().unwrap() > 0.04);
        assert_eq!(s2["escalation_requests"], 1);
    }

    #[test]
    fn ranges_are_bounded() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        migrate(&conn).unwrap();
        for (name, _, _) in RANGES {
            let v = build(&conn, name, (3.0, 15.0)).unwrap();
            assert!(
                v["t"].as_array().unwrap().len() as i64 <= MAX_POINTS,
                "{name}"
            );
            assert_eq!(v["enough"], false);
        }
        assert!(build(&conn, "2h", (3.0, 15.0)).is_none());
    }
}
