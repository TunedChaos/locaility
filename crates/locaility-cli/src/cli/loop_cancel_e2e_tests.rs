// crates/locaility-cli/src/cli/loop_cancel_e2e_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end gateway tests for:
//! - Qwen3 thinking-profile clamping (`temperature: 0.0 -> 0.2`, `presence_penalty: 0.3`)
//! - Mid-stream reasoning loop abortion (`code: "loop_aborted"`, `outcome = "loop_aborted"`,
//!   scorecard `beta` increment, `/admin/live` `stop_reason = "loop_aborted"`)
//! - Manual operator in-flight cancellation (`POST /admin/live/{target}/cancel` on both
//!   SSE and buffered `stream: false` requests, `prompt_cancelled_by_user` / `do_not_resubmit`,
//!   zero scorecard penalty, and preserved `409` on `POST /admin/queue/{request_id}/cancel`)

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use http_body_util::BodyExt;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};
use tokio::net::TcpListener;

use crate::config::Config;
use crate::usage::UsageDb;
use locaility_domain::task_holds::TaskHolds;
use locaility_server::controller::Controller;
use locaility_server::scheduler::Scheduler;
use locaility_server::state::AppState;

type SeenBodies = Arc<Mutex<Vec<Value>>>;

async fn spawn_loop_and_slow_upstream() -> (String, SeenBodies, tokio::task::JoinHandle<()>) {
    let seen: SeenBodies = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route(
            "/v1/chat/completions",
            post(
                |AxumState(log): AxumState<SeenBodies>, Json(body): Json<Value>| async move {
                    log.lock().unwrap().push(body.clone());
                    let prompt = body
                        .pointer("/messages/0/content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);

                    if prompt.contains("TRIGGER_INFINITE_THINK_LOOP") {
                        let phrase =
                            "Wait, let me re-verify the parametric flange offset dimension again.\n";
                        let tokens: Vec<String> = (0..60)
                            .flat_map(|_| {
                                phrase
                                    .split_inclusive(' ')
                                    .map(str::to_string)
                                    .collect::<Vec<_>>()
                            })
                            .collect();
                        let s = stream::iter(tokens.into_iter().map(|tok| {
                            let frame = json!({
                                "choices": [{"index": 0, "delta": {"reasoning_content": tok}}]
                            });
                            Ok::<_, std::io::Error>(format!("data: {frame}\n\n"))
                        }));
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(CONTENT_TYPE, "text/event-stream")
                            .body(Body::from_stream(s))
                            .unwrap();
                    }

                    if prompt.contains("SLOW_HANG_STREAM") && is_stream {
                        let s = stream::unfold(0u32, |step| async move {
                            if step == 0 {
                                let frame = json!({
                                    "choices": [{"index": 0, "delta": {"content": "working... "}}]
                                });
                                return Some((
                                    Ok::<_, std::io::Error>(format!("data: {frame}\n\n")),
                                    1,
                                ));
                            }
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            None
                        });
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(CONTENT_TYPE, "text/event-stream")
                            .body(Body::from_stream(s))
                            .unwrap();
                    }

                    if prompt.contains("SLOW_HANG_BUFFERED") && !is_stream {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }

                    Json(json!({
                        "id": "chatcmpl-ok",
                        "object": "chat.completion",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "ok"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10}
                    }))
                    .into_response()
                },
            ),
        )
        .with_state(Arc::clone(&seen));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), seen, handle)
}

async fn spawn_test_gateway(
    state_dir: &Path,
    upstream_url: &str,
) -> (String, tokio::task::JoinHandle<()>) {
    let config_json = json!({
        "schema_version": 1,
        "runtime": "static",
        "dashboard": { "live_content": true },
        "gateway": {
            "loop_guard": {
                "enabled": true,
                "min_tokens_before_check": 40,
                "reasoning_repeat_threshold": 4
            }
        },
        "slots": [
            {"name": "worker-gpu", "role": "small", "memory_gib": 6.0, "max_concurrency": 1}
        ],
        "models": {
            "qwen3-4b": {
                "url": upstream_url,
                "memory_gib": 3.5,
                "roles": ["small", "triage"],
                "tier": "small"
            }
        }
    });
    let cfg_path = state_dir.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&config_json).unwrap(),
    )
    .unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let usage = Arc::new(UsageDb::new(state_dir).unwrap());
    let holds = TaskHolds::new(&state_dir.join("locaility.db"), 3600, 60, 60, 60, 5).unwrap();
    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = Scheduler::new(Arc::clone(&cfg_arc), Controller::Static);
    let app_state = AppState::new(
        cfg_arc,
        sched,
        Controller::Static,
        usage,
        holds,
        Some(cfg_path),
    );
    let app = locaility_server::router(app_state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

async fn admin_call(method: Method, url: &str, body: Option<&Value>) -> (StatusCode, Value) {
    let client = Client::builder(TokioExecutor::new()).build_http::<Body>();
    let builder = Request::builder().method(method).uri(url);
    let req = match body {
        Some(b) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(b).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = client.request(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn qwen3_4b_profile_clamps_greedy_temp_and_watchdog_aborts_infinite_think_loop() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-loop-guard-e2e");
    let (up_url, seen, up_h) = spawn_loop_and_slow_upstream().await;
    let (gw, gw_h) = spawn_test_gateway(&dir, &up_url).await;

    // Send bench-style greedy temperature: 0.0 with no max_tokens or presence_penalty.
    let (code, res, hdrs) = crate::cli_ask::stream_http::post_chat_stream_or_json(
        &format!("{gw}/v1/chat/completions"),
        &[],
        &json!({
            "model": "qwen3-4b",
            "stream": true,
            "temperature": 0.0,
            "messages": [{"role": "user", "content": "TRIGGER_INFINITE_THINK_LOOP"}]
        }),
        15.0,
    )
    .await
    .unwrap();
    assert_eq!(code, 200);
    assert_eq!(res.pointer("/error/code"), Some(&json!("loop_aborted")));
    assert_eq!(
        res.pointer("/error/reason"),
        Some(&json!("repetition_loop"))
    );
    let prof_hdr = hdrs
        .get("x-locaility-profile")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        prof_hdr.contains("qwen3-4b*") && prof_hdr.contains("clamp"),
        "expected clamp profile header, got: {prof_hdr}"
    );

    // Verify forwarded body had temperature clamped >= 0.2 and presence_penalty: 0.3 injected.
    let forwarded = seen.lock().unwrap().last().cloned().unwrap();
    assert!(forwarded["temperature"].as_f64().unwrap() >= 0.2);
    assert_eq!(forwarded["presence_penalty"], json!(0.3));
    assert_eq!(forwarded["max_tokens"], json!(4096));

    // Verify /admin/live exposes stop_reason = "loop_aborted" and usage DB logged outcome="loop_aborted"
    // with scorecard beta > baseline (failed model run).
    let (live_st, live_val) = admin_call(Method::GET, &format!("{gw}/admin/live"), None).await;
    assert_eq!(live_st, StatusCode::OK);
    assert_eq!(
        live_val.pointer("/slots/0/stop_reason"),
        Some(&json!("loop_aborted"))
    );

    let conn = rusqlite::Connection::open(dir.join("locaility.db")).unwrap();
    let (outcome, comp_tok): (String, i64) = conn
        .query_row(
            "SELECT outcome, COALESCE(completion_tokens, 0) FROM usage ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(outcome, "loop_aborted");
    assert!(
        comp_tok >= 40,
        "expected estimated burned tokens, got {comp_tok}"
    );

    let beta_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM model_scorecards WHERE model_id = 'qwen3-4b' AND total_runs >= 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(beta_rows, 1, "loop_aborted must update model_scorecards");

    gw_h.abort();
    up_h.abort();
}

#[tokio::test]
async fn live_cancel_aborts_active_sse_and_buffered_requests_without_scorecard_penalty() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-live-cancel-e2e");
    let (up_url, _seen, up_h) = spawn_loop_and_slow_upstream().await;
    let (gw, gw_h) = spawn_test_gateway(&dir, &up_url).await;

    // 1. Start a slow SSE stream in the background.
    let gw_sse = gw.clone();
    let sse_task = tokio::spawn(async move {
        crate::cli_ask::stream_http::post_chat_stream_or_json(
            &format!("{gw_sse}/v1/chat/completions"),
            &[],
            &json!({
                "model": "qwen3-4b",
                "stream": true,
                "messages": [{"role": "user", "content": "SLOW_HANG_STREAM"}]
            }),
            20.0,
        )
        .await
        .unwrap()
    });

    // Wait briefly until /admin/live reports the active request_id on worker-gpu.
    let mut active_req_id = String::new();
    for _ in 0..40 {
        let (_, live_val) = admin_call(Method::GET, &format!("{gw}/admin/live"), None).await;
        if let Some(rid) = live_val
            .pointer("/slots/0/request_id")
            .and_then(Value::as_str)
        {
            if live_val.pointer("/slots/0/active") == Some(&json!(true)) {
                active_req_id = rid.to_string();
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !active_req_id.is_empty(),
        "expected active request_id in /admin/live"
    );

    // Frozen v1 contract check: /admin/queue/{id}/cancel MUST still return 409 when running.
    let (q_st, q_val) = admin_call(
        Method::POST,
        &format!("{gw}/admin/queue/{active_req_id}/cancel"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(q_st, StatusCode::CONFLICT);
    assert_eq!(
        q_val.pointer("/error/code"),
        Some(&json!("prompt_already_running"))
    );

    // Cancel via additive /admin/live/{target}/cancel with expected_request_id guard.
    let (c_st, c_val) = admin_call(
        Method::POST,
        &format!("{gw}/admin/live/worker-gpu/cancel"),
        Some(&json!({
            "reason": "dashboard_stop",
            "expected_request_id": active_req_id
        })),
    )
    .await;
    assert_eq!(c_st, StatusCode::OK);
    assert_eq!(c_val["cancelled"], json!(true));
    assert_eq!(c_val["reason"], json!("dashboard_stop"));

    let (sse_status, sse_res, sse_hdrs) = sse_task.await.unwrap();
    assert_eq!(
        crate::http_client::cancelled_prompt_reason(sse_status, &sse_hdrs, &sse_res).as_deref(),
        Some("dashboard_stop")
    );

    // 2. Start a slow buffered (`stream: false`) request and abort by slot name.
    let gw_buf = gw.clone();
    let buf_task = tokio::spawn(async move {
        admin_call(
            Method::POST,
            &format!("{gw_buf}/v1/chat/completions"),
            Some(&json!({
                "model": "qwen3-4b",
                "stream": false,
                "messages": [{"role": "user", "content": "SLOW_HANG_BUFFERED"}]
            })),
        )
        .await
    });

    for _ in 0..40 {
        let (_, live_val) = admin_call(Method::GET, &format!("{gw}/admin/live"), None).await;
        if live_val.pointer("/slots/0/active") == Some(&json!(true)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let (cb_st, _) = admin_call(
        Method::POST,
        &format!("{gw}/admin/live/worker-gpu/cancel"),
        Some(&json!({"reason": "cli_abort"})),
    )
    .await;
    assert_eq!(cb_st, StatusCode::OK);

    let (buf_st, buf_val) = buf_task.await.unwrap();
    assert_eq!(buf_st, StatusCode::GONE);
    assert_eq!(
        buf_val.pointer("/error/code"),
        Some(&json!("prompt_cancelled_by_user"))
    );

    // User cancellations must record outcome="cancelled" and zero model_scorecards rows.
    let conn = rusqlite::Connection::open(dir.join("locaility.db")).unwrap();
    let sc_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM model_scorecards", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        sc_rows, 0,
        "operator cancel must not penalize model_scorecards"
    );

    gw_h.abort();
    up_h.abort();
}

#[tokio::test]
async fn post_ttft_stall_watchdog_aborts_hung_stream_and_hot_reload_updates_loop_guard() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-stall-guard-e2e");
    let (up_url, _seen, up_h) = spawn_loop_and_slow_upstream().await;
    let (gw, gw_h) = spawn_test_gateway(&dir, &up_url).await;

    // Hot-reload gateway.loop_guard.post_ttft_stall_timeout_s via Control Panel API.
    let (cfg_st, cfg_val) = admin_call(
        Method::POST,
        &format!("{gw}/admin/control/config"),
        Some(&json!({
            "dry_run": false,
            "mode": "immediate",
            "patch": {
                "gateway": {
                    "loop_guard": {
                        "post_ttft_stall_timeout_s": 0.15
                    }
                }
            }
        })),
    )
    .await;
    assert_eq!(
        cfg_st,
        StatusCode::OK,
        "control config hot-reload failed: {cfg_val}"
    );
    assert_eq!(cfg_val["restart_needed"], json!(false));

    // SLOW_HANG_STREAM emits 1 token ("working... ") so TTFT completes, then stalls.
    let (code, res, _hdrs) = crate::cli_ask::stream_http::post_chat_stream_or_json(
        &format!("{gw}/v1/chat/completions"),
        &[],
        &json!({
            "model": "qwen3-4b",
            "stream": true,
            "messages": [{"role": "user", "content": "SLOW_HANG_STREAM"}]
        }),
        5.0,
    )
    .await
    .unwrap();
    assert_eq!(code, 200);
    assert_eq!(res.pointer("/error/code"), Some(&json!("loop_aborted")));
    assert_eq!(
        res.pointer("/error/reason"),
        Some(&json!("post_ttft_stall"))
    );

    let (u_st, u_val) = admin_call(Method::GET, &format!("{gw}/admin/usage"), None).await;
    assert_eq!(u_st, StatusCode::OK);
    assert_eq!(u_val["loop_aborted"], json!(1));
    assert_eq!(u_val["loop_aborted_by_model"]["qwen3-4b"], json!(1));

    gw_h.abort();
    up_h.abort();
}

#[test]
fn isolated_git_cmd_scrubs_inherited_git_dir_environment() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-git-scrub");
    let cmd = crate::kit::isolated_git_cmd(&dir);
    let scrubbed: Vec<String> = cmd
        .get_envs()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
    ] {
        assert!(
            scrubbed.iter().any(|s| s == var),
            "isolated_git_cmd must scrub {var}, saw {scrubbed:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
