// crates/locaility-server/src/bench/speed_safety_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

#[test]
fn window_handles_normal_wrap_and_override() {
    assert!(in_window(120, "02:00", "08:00").unwrap());
    assert!(!in_window(480, "02:00", "08:00").unwrap());
    assert!(!in_window(720, "02:00", "08:00").unwrap());
    assert!(in_window(1380, "22:00", "06:00").unwrap());
    assert!(in_window(300, "22:00", "06:00").unwrap());
    assert!(!in_window(720, "22:00", "06:00").unwrap());
    assert!(in_window(720, "00:00", "00:00").unwrap());
    assert!(check_window_at(720, "02:00", "08:00", false).is_err());
    assert!(check_window_at(720, "02:00", "08:00", true).is_ok());
}

#[test]
fn busy_and_snapshot_ignore_remote_workers() {
    let slots = json!({
        "slots": [
            { "name": "slot1", "node": "local", "state": "ready", "model": "qwen4", "in_flight": 0 },
            { "name": "worker-gpu", "node": "worker-3900x", "state": "ready", "model": "qwen3-0.6b", "in_flight": 2 }
        ]
    });
    let queue_idle =
        json!({ "models": { "qwen4": { "waiting": 0, "in_flight": 0 } }, "holds": [] });
    assert!(!is_gateway_busy(&slots, &queue_idle));
    let snap = snapshot_local_loaded_slots(&slots);
    assert_eq!(
        snap,
        vec![LoadedSlot {
            slot: "slot1".to_string(),
            model: "qwen4".to_string()
        }]
    );

    let queue_busy =
        json!({ "models": { "qwen4": { "waiting": 1, "in_flight": 0 } }, "holds": [] });
    assert!(is_gateway_busy(&slots, &queue_busy));
}

#[tokio::test]
async fn unload_restore_targets_local_slots_only_and_never_sends_all() {
    let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let c1 = Arc::clone(&calls);
    let c2 = Arc::clone(&calls);
    let app = Router::new()
        .route(
            "/admin/unload",
            post(move |Json(body): Json<Value>| {
                let c = Arc::clone(&c1);
                async move {
                    c.lock().unwrap().push(("unload".to_string(), body));
                    Json(json!({"slots": []}))
                }
            }),
        )
        .route(
            "/admin/load",
            post(move |Json(body): Json<Value>| {
                let c = Arc::clone(&c2);
                async move {
                    c.lock().unwrap().push(("load".to_string(), body));
                    Json(json!({"ok": true}))
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let before = vec![LoadedSlot {
        slot: "slot1".to_string(),
        model: "qwen4".to_string(),
    }];
    unload_local_slots(&base, &[], &before).await.unwrap();
    let current = json!({
        "slots": [
            { "name": "slot1", "node": "local", "state": "ready", "model": "qwen3-coder" },
            { "name": "worker-gpu", "node": "worker-3900x", "state": "ready", "model": "qwen3-0.6b" }
        ]
    });
    let warnings = restore_local_slots(&base, &[], &before, &current).await;
    assert!(warnings.is_empty());
    let log = calls.lock().unwrap();
    assert_eq!(log.len(), 3);
    assert!(log.iter().all(|(_, b)| b.get("all").is_none()));
    assert_eq!(log[0], ("unload".to_string(), json!({"slot": "slot1"})));
    assert_eq!(log[1], ("unload".to_string(), json!({"slot": "slot1"})));
    assert_eq!(
        log[2],
        (
            "load".to_string(),
            json!({"model": "qwen4", "slot": "slot1"})
        )
    );
}

#[tokio::test]
async fn wait_until_idle_times_out_without_interrupting() {
    let mutated = Arc::new(Mutex::new(false));
    let m_clone = Arc::clone(&mutated);
    let app = Router::new()
        .route(
            "/admin/slots",
            get(|| async {
                Json(json!({"slots": [{"name": "slot1", "node": "local", "in_flight": 1}]}))
            }),
        )
        .route(
            "/admin/queue",
            get(|| async { Json(json!({"models": {}, "holds": []})) }),
        )
        .route(
            "/events/wait",
            get(|| async { Json(json!({"matched": false})) }),
        )
        .route(
            "/admin/unload",
            post(move || {
                let m = Arc::clone(&m_clone);
                async move {
                    *m.lock().unwrap() = true;
                    Json(json!({}))
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let err = wait_until_idle(&format!("http://{addr}"), &[], 0)
        .await
        .unwrap_err();
    assert!(err.contains("stayed busy"));
    assert!(!*mutated.lock().unwrap());
}

#[test]
fn bench_agent_counted_in_usage_but_not_savings_and_excluded_from_effort() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-bench-usage-excl");
    let db = crate::usage::UsageDb::new(&dir).unwrap();
    let mut real = crate::usage::UsageRecord {
        kind: "local".to_string(),
        agent: Some("opencode".to_string()),
        model: Some("qwen4".to_string()),
        prompt_tokens: Some(100),
        completion_tokens: Some(50),
        latency_ms: Some(1000),
        ..Default::default()
    };
    let mut bench = crate::usage::UsageRecord {
        kind: "local".to_string(),
        agent: Some("locaility-bench".to_string()),
        model: Some("qwen4".to_string()),
        prompt_tokens: Some(9000),
        completion_tokens: Some(9000),
        latency_ms: Some(1000),
        ..Default::default()
    };
    assert!(db.append_record_sync(&mut real));
    assert!(db.append_record_sync(&mut bench));
    let conn = db.conn.lock().unwrap();
    let effort_n: i64 = conn
        .query_row("SELECT COUNT(*) FROM effort_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(effort_n, 1);
    drop(conn);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rep = rt.block_on(db.report(None, "model"));
    // Benchmark rows count in usage totals but not in savings or retries.
    assert_eq!(rep["local_requests"], 2);
    assert_eq!(rep["completion_tokens"], 9050);
    assert_eq!(rep["benchmark_requests"], 1);
    assert_eq!(rep["first_pass_requests"], 1);
    assert_eq!(rep["retry_requests"], 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn effective_window_respects_prefs_custom_override_and_now_hint() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-bench-window-eff");
    let default_cfg = BenchSpeedConfig::default();
    let err = effective_window_check_at(&dir, &default_cfg, false, 12 * 60).unwrap_err();
    assert!(err.contains("pass --now"), "expected --now hint: {err}");
    assert!(!err.contains("--force"), "must not suggest --force: {err}");
    assert!(effective_window_check_at(&dir, &default_cfg, true, 12 * 60).is_ok());
    assert!(effective_window_check_at(&dir, &default_cfg, false, 3 * 60).is_ok());
    assert_eq!(effective_window_label(&dir, &default_cfg), "02:00..08:00");

    let custom_cfg = BenchSpeedConfig {
        window_start: "23:00".to_string(),
        window_end: "04:00".to_string(),
        ..Default::default()
    };
    assert!(effective_window_check_at(&dir, &custom_cfg, false, 23 * 60 + 30).is_ok());
    assert!(effective_window_check_at(&dir, &custom_cfg, false, 5 * 60).is_err());
    assert_eq!(effective_window_label(&dir, &custom_cfg), "23:00..04:00");

    std::fs::write(
        dir.join("config.json"),
        r#"{"preferences":{"heavy_gpu":"anytime"}}"#,
    )
    .unwrap();
    assert!(effective_window_check_at(&dir, &default_cfg, false, 12 * 60).is_ok());
    assert_eq!(effective_window_label(&dir, &default_cfg), "anytime");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cleanup_bench_local_slots_uses_cooperative_local_unload_only() {
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let c1 = Arc::clone(&calls);
    let app = Router::new().route(
        "/admin/unload",
        post(move |Json(body): Json<Value>| {
            let c = Arc::clone(&c1);
            async move {
                c.lock().unwrap().push(body);
                Json(json!({"slots": []}))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let current = json!({
        "slots": [
            { "name": "slot1", "node": "local", "state": "ready", "model": "qwen4" },
            { "name": "worker-gpu", "node": "worker-3900x", "state": "ready", "model": "qwen3-0.6b" }
        ]
    });
    let warnings = cleanup_bench_local_slots(&format!("http://{addr}"), &[], &current).await;
    assert!(warnings.is_empty());
    let log = calls.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert!(log[0].get("all").is_none());
    assert_eq!(
        log[0],
        json!({
            "slot": "slot1",
            "cooperative": true,
            "agent": "locaility-bench"
        })
    );
}

#[tokio::test]
async fn acquire_and_release_local_bench_hold_retries_conflict_and_releases() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&attempts);
    let r = Arc::clone(&released);
    let app = Router::new()
        .route(
            "/admin/slots",
            get(|| async {
                Json(json!({"slots": [{"name": "slot1", "node": "local", "in_flight": 0}]}))
            }),
        )
        .route(
            "/admin/queue",
            get(|| async { Json(json!({"models": {}, "holds": []})) }),
        )
        .route(
            "/admin/tasks/{id}/hold",
            post(move |Json(body): Json<Value>| {
                let a = Arc::clone(&a);
                async move {
                    assert_eq!(body["local_only"], true);
                    if a.fetch_add(1, Ordering::SeqCst) == 0 {
                        (
                            StatusCode::CONFLICT,
                            Json(json!({"error": {"code": "slot_busy"}})),
                        )
                    } else {
                        (
                            StatusCode::OK,
                            Json(json!({"task": "bench-1", "held": ["slot1"]})),
                        )
                    }
                }
            }),
        )
        .route(
            "/admin/tasks/{id}/release",
            post(move || {
                let r = Arc::clone(&r);
                async move {
                    r.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"released": [["bench-1", "slot1"]]}))
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base = format!("http://{addr}");
    let held = acquire_local_bench_hold(&base, &[], "bench-1", Some(12), 5)
        .await
        .unwrap();
    assert!(held);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    release_bench_hold(&base, &[], "bench-1").await;
    assert_eq!(released.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn acquire_local_bench_hold_falls_back_cleanly_on_404() {
    let app = Router::new()
        .route("/admin/slots", get(|| async { Json(json!({"slots": []})) }))
        .route(
            "/admin/queue",
            get(|| async { Json(json!({"models": {}, "holds": []})) }),
        )
        .route(
            "/admin/tasks/{id}/hold",
            post(|| async { (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))) }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let held = acquire_local_bench_hold(&format!("http://{addr}"), &[], "bench-old", None, 5)
        .await
        .unwrap();
    assert!(!held);
}
