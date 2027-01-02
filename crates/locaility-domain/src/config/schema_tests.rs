// crates/locaility-domain/src/config/schema_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for config schema versioning, SQLite v0/v1/v2 -> v3 migrations,
//! forward-version rejection, and `/admin` API version negotiation (issue #13).

use axum::http::header::HeaderName;
use axum::http::{HeaderMap, HeaderValue};
use rusqlite::Connection;
use serde_json::json;

use super::*;
use crate::config::Config;

#[test]
fn config_schema_version_accepts_legacy_unversioned_and_v1() {
    let legacy = json!({"runtime": "static", "slots": []});
    assert_eq!(validate_config_schema_version(&legacy).unwrap(), 0);
    let cfg = Config::from_value(&legacy).unwrap();
    assert_eq!(cfg.raw_schema_version, 0);
    assert_eq!(cfg.schema_version, CONFIG_SCHEMA_VERSION);

    let v0 = json!({"schema_version": 0, "runtime": "static"});
    assert_eq!(validate_config_schema_version(&v0).unwrap(), 0);

    let v1 = json!({"schema_version": 1, "runtime": "static"});
    assert_eq!(validate_config_schema_version(&v1).unwrap(), 1);
    let cfg1 = Config::from_value(&v1).unwrap();
    assert_eq!(cfg1.raw_schema_version, 1);
    assert_eq!(cfg1.schema_version, 1);
}

#[test]
fn config_schema_version_rejects_future_and_invalid_values() {
    let future = json!({"schema_version": 2, "runtime": "static"});
    let err = Config::from_value(&future).unwrap_err();
    assert!(err.contains("newer than supported version"), "{err}");
    assert!(err.contains("docs/migrations.md"), "{err}");

    let neg = json!({"schema_version": -1});
    assert!(validate_config_schema_version(&neg).is_err());

    let str_v = json!({"schema_version": "1"});
    assert!(validate_config_schema_version(&str_v).is_err());

    let non_obj = json!([1, 2, 3]);
    assert!(validate_config_schema_version(&non_obj).is_err());
}

#[test]
fn stamp_config_schema_version_sets_v1() {
    let mut cfg = json!({"runtime": "llamacpp"});
    stamp_config_schema_version(&mut cfg);
    assert_eq!(cfg["schema_version"], json!(CONFIG_SCHEMA_VERSION));
}

#[test]
fn migrate_usage_db_upgrades_minimal_v0_and_preserves_rows() {
    let conn = Connection::open_in_memory().unwrap();
    // Simulate an earliest 0.x DB: bare usage table, no schema_version table,
    // missing ttft_ms, rounds, task_id, clean_first_pass, cached_prompt_tokens, is_retry.
    conn.execute_batch(
        "CREATE TABLE usage (
            id INTEGER PRIMARY KEY,
            ts TEXT NOT NULL,
            kind TEXT NOT NULL,
            agent TEXT NOT NULL DEFAULT 'unknown',
            tag TEXT, model TEXT, slot TEXT, endpoint TEXT,
            status INTEGER, outcome TEXT,
            prompt_tokens INTEGER, completion_tokens INTEGER,
            queue_ms INTEGER, latency_ms INTEGER,
            stream INTEGER NOT NULL DEFAULT 0,
            reason TEXT
        );
        INSERT INTO usage (ts, kind, model, status, outcome, prompt_tokens, completion_tokens)
        VALUES ('2026-01-15T10:00:00+00:00', 'local', 'qwen', 200, 'ok', 120, 45);",
    )
    .unwrap();

    let v = migrate_usage_db(&conn).unwrap();
    assert_eq!(v, USAGE_DB_SCHEMA_VERSION);
    assert_eq!(read_db_schema_version(&conn).unwrap(), 4);

    // Existing row survived intact.
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM usage WHERE model = 'qwen'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 1);

    // All frozen v3 tables exist.
    for table in [
        "schema_version",
        "schema_migrations",
        "usage",
        "cloud_usage",
        "task_holds",
        "task_queue",
        "resource_samples",
        "effort_events",
        "monitor_samples",
        "monitor_events",
        "energy_samples",
        "facet_scorecards",
        "harness_scorecards",
        "benchmarks",
        "downloads",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![table],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing migrated table {table}");
    }

    // Migration audit log has versions 1, 2, 3, and 4, plus the one-time
    // retry reset marker (version -1).
    let mig_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mig_count, 5);
    let reset_markers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = -1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(reset_markers, 1);

    // Running again is idempotent.
    assert_eq!(migrate_usage_db(&conn).unwrap(), USAGE_DB_SCHEMA_VERSION);
}

#[test]
fn migrate_usage_db_upgrades_v1_and_v2_and_rejects_future_v99() {
    // v1 fixture
    let conn1 = Connection::open_in_memory().unwrap();
    conn1
        .execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version (version) VALUES (1);
             CREATE TABLE usage (id INTEGER PRIMARY KEY, ts TEXT NOT NULL, kind TEXT NOT NULL);",
        )
        .unwrap();
    assert_eq!(migrate_usage_db(&conn1).unwrap(), 4);
    assert_eq!(read_db_schema_version(&conn1).unwrap(), 4);

    // v2 fixture
    let conn2 = Connection::open_in_memory().unwrap();
    conn2
        .execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version (version) VALUES (2);",
        )
        .unwrap();
    assert_eq!(migrate_usage_db(&conn2).unwrap(), 4);
    assert_eq!(read_db_schema_version(&conn2).unwrap(), 4);

    // Future v99 must fail safely without mutating the database.
    let conn99 = Connection::open_in_memory().unwrap();
    conn99
        .execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version (version) VALUES (99);",
        )
        .unwrap();
    let err = migrate_usage_db(&conn99).unwrap_err();
    assert!(err.contains("newer than supported version"), "{err}");
    assert!(err.contains("docs/migrations.md"), "{err}");
    assert_eq!(read_db_schema_version(&conn99).unwrap(), 99);
}

#[test]
fn migrate_queue_db_tracks_v1_and_rejects_future() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE schema_version (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
         INSERT INTO schema_version (id, version) VALUES (1, 1);",
    )
    .unwrap();
    assert_eq!(migrate_queue_db(&conn).unwrap(), 1);
    let mig: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(mig, 1);

    conn.execute("UPDATE schema_version SET version = 5 WHERE id = 1", [])
        .unwrap();
    let err = migrate_queue_db(&conn).unwrap_err();
    assert!(err.contains("newer than supported version"), "{err}");
    assert!(err.contains("docs/migrations.md"), "{err}");
}

#[test]
fn admin_api_version_header_parsing() {
    let empty = HeaderMap::new();
    assert_eq!(
        parse_requested_admin_api_version(&empty).unwrap(),
        ADMIN_API_VERSION
    );

    let mut v1 = HeaderMap::new();
    v1.insert(
        HeaderName::from_static(ADMIN_API_VERSION_HEADER),
        HeaderValue::from_static("1"),
    );
    assert_eq!(parse_requested_admin_api_version(&v1).unwrap(), 1);

    let mut v2 = HeaderMap::new();
    v2.insert(
        HeaderName::from_static(ADMIN_API_VERSION_HEADER),
        HeaderValue::from_static("2"),
    );
    let err = parse_requested_admin_api_version(&v2).unwrap_err();
    assert!(err.contains("unsupported X-LOCAILITY-API-Version"), "{err}");

    let mut bad = HeaderMap::new();
    bad.insert(
        HeaderName::from_static(ADMIN_API_VERSION_HEADER),
        HeaderValue::from_static("not-a-number"),
    );
    assert!(parse_requested_admin_api_version(&bad).is_err());
}

#[test]
fn interface_versions_json_matches_constants() {
    let v = interface_versions_json("0.8.5");
    assert_eq!(v["version"], json!("0.8.5"));
    assert_eq!(v["api_version"], json!(ADMIN_API_VERSION));
    assert_eq!(v["supported_api_versions"], json!([ADMIN_API_VERSION]));
    assert_eq!(v["config_schema_version"], json!(CONFIG_SCHEMA_VERSION));
    assert_eq!(v["usage_db_schema_version"], json!(USAGE_DB_SCHEMA_VERSION));
    assert_eq!(v["queue_db_schema_version"], json!(QUEUE_DB_SCHEMA_VERSION));
    assert_eq!(v["cli_contract_version"], json!(CLI_CONTRACT_VERSION));
    assert_eq!(v["mcp_contract_version"], json!(MCP_CONTRACT_VERSION));
}
