// crates/locaility-server/src/admin/admin_profiles_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end integration tests for per-model parameter profiles across:
//! - Gateway proxy endpoints (/v1/chat/completions, /v1/messages, /v1/responses, /v1/embeddings)
//! - X-LOCAILITY-Profile bypass, posture/policy headers, and clamp probe protection
//! - GET and POST /admin/profiles (including hot reload and admin bearer auth)
//! - Per-model cloud pricing ROI accounting in UsageDb
//! - strategy::select_plan profile_hint attachment

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use axum::body::Body;
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};
use tokio::net::TcpListener;

use crate::config::Config;
use crate::controller::Controller;
use crate::scheduler::Scheduler;
use crate::state::AppState;
use crate::strategy::{select_plan, PlanRequest};
use crate::task_holds::TaskHolds;
use crate::usage::{CloudUsageRecord, UsageDb, UsageRecord};

type RecordedRequests = Arc<Mutex<Vec<(String, Value)>>>;

async fn http_call(
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (StatusCode, HeaderMap, Value) {
    let client = Client::builder(TokioExecutor::new()).build_http::<Body>();
    let mut builder = Request::builder().method(method).uri(url);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = if let Some(b) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(b).unwrap()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = client.request(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, resp_headers, parsed)
}

async fn spawn_mock_upstream() -> (String, RecordedRequests, tokio::task::JoinHandle<()>) {
    let seen: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route(
            "/v1/chat/completions",
            post(
                |AxumState(log): AxumState<RecordedRequests>, Json(body): Json<Value>| async move {
                    log.lock()
                        .unwrap()
                        .push(("/v1/chat/completions".to_string(), body));
                    Json(json!({
                        "id": "chatcmpl-test",
                        "object": "chat.completion",
                        "model": "qwen4",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "ok"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 12, "completion_tokens": 6, "total_tokens": 18}
                    }))
                },
            ),
        )
        .route(
            "/v1/embeddings",
            post(
                |AxumState(log): AxumState<RecordedRequests>, Json(body): Json<Value>| async move {
                    log.lock()
                        .unwrap()
                        .push(("/v1/embeddings".to_string(), body));
                    Json(json!({
                        "object": "list",
                        "model": "qwen4",
                        "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2]}],
                        "usage": {"prompt_tokens": 4, "total_tokens": 4}
                    }))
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

async fn spawn_gateway(
    state_dir: &Path,
    config_json: &Value,
) -> (String, tokio::task::JoinHandle<()>) {
    let cfg_path = state_dir.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(config_json).unwrap(),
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
    let app = crate::router(app_state);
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

fn base_config(upstream_url: &str) -> Value {
    json!({
        "schema_version": 1,
        "runtime": "static",
        "slots": [
            {"name": "slot1", "role": "general", "memory_gib": 24.0, "max_concurrency": 2}
        ],
        "models": {
            "qwen4": {
                "url": upstream_url,
                "memory_gib": 16.0,
                "roles": ["general", "code"],
                "tier": "large"
            }
        }
    })
}

#[tokio::test]
async fn proxy_applies_profiles_across_protocols_and_skips_embeddings_and_bypass() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-profiles-proxy");
    let (upstream, seen, up_h) = spawn_mock_upstream().await;
    let (gw, gw_h) = spawn_gateway(&dir, &base_config(&upstream)).await;

    // 1. OpenAI chat completions without max_tokens gets qwen4 catalog defaults + header.
    let (s1, h1, _) = http_call(
        Method::POST,
        &format!("{gw}/v1/chat/completions"),
        &[],
        Some(&json!({
            "model": "qwen4",
            "messages": [{"role": "user", "content": "Say hi"}]
        })),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    let hdr1 = h1
        .get("x-locaility-profile")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        hdr1.contains("qwen4"),
        "expected profile header, got: {hdr1}"
    );
    let body1 = seen.lock().unwrap().last().unwrap().1.clone();
    assert!(body1["max_tokens"].as_u64().unwrap() >= 8192);
    assert!(body1.get("temperature").is_some());

    // 2. X-LOCAILITY-Profile: off bypasses profile injection and echoes "off".
    let (s2, h2, _) = http_call(
        Method::POST,
        &format!("{gw}/v1/chat/completions"),
        &[("X-LOCAILITY-Profile", "off")],
        Some(&json!({
            "model": "qwen4",
            "messages": [{"role": "user", "content": "Say hi"}]
        })),
    )
    .await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(
        h2.get("x-locaility-profile").and_then(|v| v.to_str().ok()),
        Some("off")
    );
    let body2 = seen.lock().unwrap().last().unwrap().1.clone();
    assert!(body2.get("max_tokens").is_none());

    // 3. Clamp policy protects tiny probe (max_tokens=64) while raising 4096 to >= 8192.
    let (s3p, _, _) = http_call(
        Method::POST,
        &format!("{gw}/v1/chat/completions"),
        &[("X-LOCAILITY-Profile", "balanced:clamp")],
        Some(&json!({
            "model": "qwen4",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "Ping"}]
        })),
    )
    .await;
    assert_eq!(s3p, StatusCode::OK);
    assert_eq!(
        seen.lock().unwrap().last().unwrap().1["max_tokens"],
        json!(64)
    );

    let (s3b, _, _) = http_call(
        Method::POST,
        &format!("{gw}/v1/chat/completions"),
        &[("X-LOCAILITY-Profile", "balanced:clamp")],
        Some(&json!({
            "model": "qwen4",
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "Solve algorithm"}]
        })),
    )
    .await;
    assert_eq!(s3b, StatusCode::OK);
    assert!(
        seen.lock().unwrap().last().unwrap().1["max_tokens"]
            .as_u64()
            .unwrap()
            >= 8192
    );

    // 4. /v1/embeddings is never mutated by profiles and emits no profile header.
    let (s4, h4, _) = http_call(
        Method::POST,
        &format!("{gw}/v1/embeddings"),
        &[],
        Some(&json!({"model": "qwen4", "input": "hello"})),
    )
    .await;
    assert_eq!(s4, StatusCode::OK);
    assert!(h4.get("x-locaility-profile").is_none());
    let body4 = seen.lock().unwrap().last().unwrap().1.clone();
    assert!(body4.get("max_tokens").is_none());
    assert!(body4.get("temperature").is_none());

    // 5. Anthropic /v1/messages applies profile and stamps X-LOCAILITY-Profile.
    let (s5, h5, _) = http_call(
        Method::POST,
        &format!("{gw}/v1/messages"),
        &[("X-LOCAILITY-Profile", "balanced:clamp")],
        Some(&json!({
            "model": "qwen4",
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "Explain mutex"}]
        })),
    )
    .await;
    assert_eq!(s5, StatusCode::OK);
    assert!(h5.get("x-locaility-profile").is_some());
    assert!(
        seen.lock().unwrap().last().unwrap().1["max_tokens"]
            .as_u64()
            .unwrap()
            >= 8192
    );

    // 6. OpenAI /v1/responses applies profile when max_output_tokens omitted
    // (and automatic task inference tunes triage/summary vs coding budgets).
    let (s6, h6, _) = http_call(
        Method::POST,
        &format!("{gw}/v1/responses"),
        &[],
        Some(&json!({
            "model": "qwen4",
            "input": "Implement a concurrent lock-free ring buffer in Rust"
        })),
    )
    .await;
    assert_eq!(s6, StatusCode::OK);
    assert!(h6.get("x-locaility-profile").is_some());
    assert!(
        seen.lock().unwrap().last().unwrap().1["max_tokens"]
            .as_u64()
            .unwrap()
            >= 8192
    );

    gw_h.abort();
    up_h.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn admin_profiles_get_post_hot_reloads_and_respects_auth() {
    let _lock = crate::kit::test_env::lock_env();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-profiles-admin");
        let (upstream, _seen, up_h) = spawn_mock_upstream().await;
        let (gw, gw_h) = spawn_gateway(&dir, &base_config(&upstream)).await;

        // GET /admin/profiles returns posture, local models, and cloud catalog.
        let (s_get, _, list) =
            http_call(Method::GET, &format!("{gw}/admin/profiles"), &[], None).await;
        assert_eq!(s_get, StatusCode::OK);
        assert_eq!(list["posture"], json!("balanced"));
        assert_eq!(list["local"].as_array().unwrap().len(), 1);
        assert_eq!(list["local"][0]["name"], json!("qwen4"));
        assert!(!list["cloud"].as_array().unwrap().is_empty());

        // POST /admin/profiles writes override to config.json and hot-reloads live config.
        let (s_post, _, updated) = http_call(
            Method::POST,
            &format!("{gw}/admin/profiles"),
            &[],
            Some(&json!({
                "model": "qwen4",
                "policy": "clamp",
                "max_tokens": 12288,
                "max_rounds": 3
            })),
        )
        .await;
        assert_eq!(s_post, StatusCode::OK);
        assert_eq!(updated["ok"], json!(true));
        assert_eq!(updated["model"], json!("qwen4"));

        // Verify hot-reloaded GET reflects new policy and max_tokens immediately.
        let (s_after, _, after) = http_call(
            Method::GET,
            &format!("{gw}/admin/profiles?model=qwen4"),
            &[],
            None,
        )
        .await;
        assert_eq!(s_after, StatusCode::OK);
        assert_eq!(after["profile"]["policy"], json!("clamp"));
        assert_eq!(after["profile"]["params"]["max_tokens"], json!(12288));

        // Admin bearer auth gate when LOCAILITY_ADMIN_TOKEN is set.
        let _tok =
            crate::kit::test_env::EnvGuard::set("LOCAILITY_ADMIN_TOKEN", "secret-admin-token-123");
        let (s_unauth, _, _) =
            http_call(Method::GET, &format!("{gw}/admin/profiles"), &[], None).await;
        assert_eq!(s_unauth, StatusCode::UNAUTHORIZED);
        let (s_auth, _, _) = http_call(
            Method::GET,
            &format!("{gw}/admin/profiles"),
            &[("Authorization", "Bearer secret-admin-token-123")],
            None,
        )
        .await;
        assert_eq!(s_auth, StatusCode::OK);

        gw_h.abort();
        up_h.abort();
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[tokio::test]
async fn usage_roi_applies_per_model_cloud_pricing_while_keeping_baseline_savings() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-profiles-roi");
    let db = UsageDb::new(&dir).unwrap();

    // 1M local first-pass tokens (500K in, 500K out) priced on baseline ($3/$15):
    // 0.5 * 3 + 0.5 * 15 = $9.00 gross avoided.
    let mut local = UsageRecord {
        kind: "local".into(),
        agent: Some("tester".into()),
        model: Some("qwen4".into()),
        endpoint: Some("/v1/chat/completions".into()),
        outcome: Some("ok".into()),
        task_id: Some("t-local".into()),
        prompt_tokens: Some(500_000),
        completion_tokens: Some(500_000),
        latency_ms: Some(500),
        queue_ms: Some(10),
        ..Default::default()
    };
    assert!(db.append_record_sync(&mut local));

    // 1M input + 1M output on deepseek/deepseek-v4.1-flash-1214 ($0.02 / $0.10) => $0.12.
    db.append_cloud(CloudUsageRecord {
        agent: Some("tester".into()),
        task_id: Some("t-ds".into()),
        model: Some("deepseek/deepseek-v4.1-flash-1214".into()),
        tokens_in: 1_000_000,
        tokens_out: 1_000_000,
        ..Default::default()
    })
    .await;

    // 1M input + 1M output on claude-opus-5-6 ($4.00 / $20.00) => $24.00.
    db.append_cloud(CloudUsageRecord {
        agent: Some("tester".into()),
        task_id: Some("t-opus".into()),
        model: Some("claude-opus-5-6".into()),
        tokens_in: 1_000_000,
        tokens_out: 1_000_000,
        ..Default::default()
    })
    .await;

    let report = db.report_with_rates(None, "model", 3.0, 15.0).await;
    assert!((report["est_cloud_saved_usd"].as_f64().unwrap() - 9.0).abs() < 1e-6);
    // Exact per-model cloud spend: $0.12 + $24.00 = $24.12 (vs $36.00 naive global rate).
    let spend = report["est_cloud_spend_usd"].as_f64().unwrap();
    assert!(
        (spend - 24.12).abs() < 1e-4,
        "expected per-model cloud spend ~$24.12, got {spend}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn strategy_plan_attaches_profile_hint_to_steps() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-profiles-plan");
    let cfg_path = dir.join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&base_config("http://127.0.0.1:18999")).unwrap(),
    )
    .unwrap();
    let cfg = Config::load(&cfg_path).unwrap();
    let req = PlanRequest {
        prompt: "implement complex lock-free cache".to_string(),
        task: Some("hard".to_string()),
        allow_swap: true,
        ..Default::default()
    };
    let plan = select_plan(&cfg, &[], &|_| true, &req).unwrap();
    assert!(!plan.steps.is_empty());
    let hint = plan.steps[0]
        .profile_hint
        .as_ref()
        .expect("profile_hint attached to PlanStep");
    assert!(hint.thinking_model);
    assert!(hint.max_tokens.unwrap_or(0) >= 8192);
    assert!(hint.max_rounds >= 1);
    let _ = std::fs::remove_dir_all(&dir);
}
