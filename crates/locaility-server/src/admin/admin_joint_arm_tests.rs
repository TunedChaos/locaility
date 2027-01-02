// crates/locaility-server/src/admin/admin_joint_arm_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and integration tests for `joint_arm_scorecards`: additive SQLite v4
//! migration, facet lineage updates, 4-level Empirical-Bayes shrinkage in
//! `bandit_joint::rank_joint_arms_for_facet`, and passive proxy telemetry.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde_json::json;
use tokio::net::TcpListener;

use crate::bandit_joint::rank_joint_arms_for_facet;
use crate::config::{Config, ModelSpec, SlotConfig};
use crate::facets::extract::extract_prompt_facets;
use crate::harness::auto_select::AutoHarnessIntent;
use crate::kit::test_env::unique_temp_dir;
use crate::schema::migrate_usage_db;
use crate::scorecard::joint_arm_store::{
    get_joint_arm_scorecard, record_joint_arm_lineage_outcome, JointArmScorecardKey,
};
use crate::scorecard::store::open_readwrite;
use crate::selector::{SlotSnapshot, Tier};
use crate::state::AppState;

#[test]
fn joint_arm_scorecards_migrates_idempotently_and_records_facet_lineage() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    assert_eq!(migrate_usage_db(&conn).unwrap(), 4);
    assert_eq!(migrate_usage_db(&conn).unwrap(), 4);

    record_joint_arm_lineage_outcome(
        &conn,
        "local",
        "fp1",
        "qwen3-coder",
        "goose",
        "blender-mcp",
        Some("spatial-3d/dcc/blender"),
        Tier::Large,
        true,
        false,
        Some(850.0),
        Some(48.0),
        Some(0.05),
        0.2,
    )
    .unwrap();

    let leaf = get_joint_arm_scorecard(
        &conn,
        &JointArmScorecardKey::new(
            "local",
            "fp1",
            "qwen3-coder",
            "goose",
            "blender-mcp",
            "spatial-3d/dcc/blender",
            Tier::Large,
        ),
    )
    .unwrap()
    .expect("leaf joint scorecard row");
    let parent = get_joint_arm_scorecard(
        &conn,
        &JointArmScorecardKey::new(
            "local",
            "fp1",
            "qwen3-coder",
            "goose",
            "blender-mcp",
            "spatial-3d/dcc",
            Tier::Large,
        ),
    )
    .unwrap()
    .expect("parent subdomain joint scorecard row");
    let domain = get_joint_arm_scorecard(
        &conn,
        &JointArmScorecardKey::new(
            "local",
            "fp1",
            "qwen3-coder",
            "goose",
            "blender-mcp",
            "spatial-3d",
            Tier::Large,
        ),
    )
    .unwrap()
    .expect("domain joint scorecard row");

    assert_eq!(leaf.total_runs, 1);
    assert!(leaf.alpha > parent.alpha);
    assert!(parent.alpha > domain.alpha);
    assert!(domain.alpha > 2.0);
}

#[test]
fn four_level_shrinkage_shifts_rank_joint_arms_from_cold_leader_to_empirical_joint_winner() {
    let dir = unique_temp_dir("locaility-joint-arm-shrinkage");
    let mut models = BTreeMap::new();
    models.insert(
        "qwen3-coder".to_string(),
        ModelSpec {
            url: Some("http://127.0.0.1:19991".to_string()),
            memory_gib: 16.0,
            roles: vec!["code".to_string()],
            modalities: vec!["text".to_string(), "tool_calling".to_string()],
            facets: vec!["spatial-3d/dcc/blender".to_string()],
            ..ModelSpec::default()
        },
    );
    let cfg = Config {
        runtime: "static".to_string(),
        slots: vec![SlotConfig {
            name: "gpu0".to_string(),
            device: Some("gpu".to_string()),
            memory_gib: 24.0,
            ..SlotConfig::default()
        }],
        models,
        ..Config::default()
    };
    let slots = vec![SlotSnapshot {
        name: "gpu0".to_string(),
        memory_gib: 24.0,
        model: Some("qwen3-coder".to_string()),
        ready: true,
        device: "gpu".to_string(),
        node: "local".to_string(),
        in_flight: 0,
        max_concurrency: 1,
        node_healthy: true,
        node_tags: Vec::new(),
    }];

    let all_harnesses = crate::harness::load_harnesses(&dir).unwrap();
    let pool: Vec<_> = all_harnesses
        .into_iter()
        .filter(|h| matches!(h.id.as_str(), "opencode" | "goose"))
        .collect();
    assert_eq!(pool.len(), 2);

    let fa_blender = extract_prompt_facets(
        "Write a Blender Python Geometry Nodes procedural rock script",
        None,
        None,
    );
    let cold_ranked = rank_joint_arms_for_facet(
        &cfg,
        &slots,
        &pool,
        &dir,
        AutoHarnessIntent::General,
        Tier::Large,
        Some("code"),
        Some(&fa_blender),
        false,
        Some(42),
    );
    assert_eq!(cold_ranked.len(), 2);
    let cold_leader = cold_ranked[0].harness.clone();
    let cold_challenger = cold_ranked[1].harness.clone();

    let fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&cfg, &slots);
    let conn = open_readwrite(&dir).unwrap();
    let bridge = cold_ranked[0]
        .bridge_id
        .clone()
        .unwrap_or_else(|| "blender-mcp".to_string());
    for _ in 0..5 {
        record_joint_arm_lineage_outcome(
            &conn,
            "local",
            &fp,
            "qwen3-coder",
            &cold_leader,
            &bridge,
            Some("spatial-3d/dcc/blender"),
            Tier::Large,
            false,
            true,
            Some(4200.0),
            Some(25.0),
            Some(0.20),
            0.2,
        )
        .unwrap();
        record_joint_arm_lineage_outcome(
            &conn,
            "local",
            &fp,
            "qwen3-coder",
            &cold_challenger,
            &bridge,
            Some("spatial-3d/dcc/blender"),
            Tier::Large,
            true,
            false,
            Some(1500.0),
            Some(55.0),
            Some(0.08),
            0.2,
        )
        .unwrap();
    }
    crate::scorecard::cache::invalidate_state_dir(&dir);

    let warm_ranked = rank_joint_arms_for_facet(
        &cfg,
        &slots,
        &pool,
        &dir,
        AutoHarnessIntent::General,
        Tier::Large,
        Some("code"),
        Some(&fa_blender),
        false,
        Some(42),
    );
    assert_eq!(
        warm_ranked[0].harness, cold_challenger,
        "4-level empirical joint scorecard outcomes must promote {cold_challenger} over {cold_leader}: {warm_ranked:?}"
    );
    assert!(warm_ranked[0].mean_p_success > warm_ranked[1].mean_p_success);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn passive_proxy_records_joint_arm_for_agent_plus_bridge_tools_and_skips_plain_chat_and_bench(
) {
    let mock_backend = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(json!({
                "id": "chatcmpl-1",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "done"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 24, "completion_tokens": 12}
            }))
        }),
    );
    let bl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_url = format!("http://{}", bl.local_addr().unwrap());
    let bsrv = tokio::spawn(async move {
        let _ = axum::serve(bl, mock_backend).await;
    });

    let dir = unique_temp_dir("locaility-passive-joint-proxy");
    let mut models = BTreeMap::new();
    models.insert(
        "qwen3-coder".to_string(),
        ModelSpec {
            url: Some(backend_url),
            memory_gib: 8.0,
            roles: vec!["code".to_string()],
            modalities: vec!["text".to_string(), "tool_calling".to_string()],
            ..ModelSpec::default()
        },
    );
    let cfg = Config {
        runtime: "static".to_string(),
        slots: vec![SlotConfig {
            name: "slot1".to_string(),
            memory_gib: 24.0,
            ..SlotConfig::default()
        }],
        models,
        ..Config::default()
    };
    std::fs::write(
        dir.join("config.json"),
        json!({
            "schema_version": 1,
            "runtime": "static",
            "slots": [{"name": "slot1", "memory_gib": 24.0}],
            "models": {"qwen3-coder": {"memory_gib": 8.0}}
        })
        .to_string(),
    )
    .unwrap();

    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = crate::scheduler::Scheduler::new(
        Arc::clone(&cfg_arc),
        crate::controller::Controller::Static,
    );
    let usage = Arc::new(crate::usage::UsageDb::new(&dir).unwrap());
    let holds =
        crate::task_holds::TaskHolds::new(&dir.join("holds.db"), 3600, 60, 120, 300, 5).unwrap();
    let state = AppState::new(
        cfg_arc,
        sched,
        crate::controller::Controller::Static,
        usage,
        holds,
        None,
    );
    let app = crate::router(state);
    let gl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_base = format!("http://{}", gl.local_addr().unwrap());
    let gsrv = tokio::spawn(async move {
        let _ = axum::serve(gl, app).await;
    });
    let client = crate::state::build_backend_client();

    // 1. Canonical harness (`opencode`) + `blender_*` MCP tool definition -> records `(qwen3-coder, opencode, blender-mcp, spatial-3d/dcc/blender)`.
    let r1 = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/chat/completions"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .header("X-LOCAILITY-Agent", "opencode")
                .body(Full::new(Bytes::from(
                    json!({
                        "model": "qwen3-coder",
                        "messages": [{"role": "user", "content": "Add bevel modifier in Blender"}],
                        "tools": [{"type": "function", "function": {"name": "blender_execute_code"}}]
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let _ = r1.into_body().collect().await;

    // 2. Platform alias (`claude` -> `claude-code` via platforms.json) + explicit `X-LOCAILITY-Bridge: kicad-mcp` -> records `(qwen3-coder, claude-code, kicad-mcp, ...)`.
    let r2 = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/chat/completions"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .header("X-LOCAILITY-Agent", "claude")
                .header("X-LOCAILITY-Bridge", "kicad-mcp")
                .body(Full::new(Bytes::from(
                    json!({
                        "model": "qwen3-coder",
                        "messages": [{"role": "user", "content": "Check PCB clearance"}]
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    let _ = r2.into_body().collect().await;

    // 3. Plain chat without bridge tools or agent -> MUST NOT pollute `joint_arm_scorecards`.
    let r3 = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/chat/completions"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(
                    json!({
                        "model": "qwen3-coder",
                        "messages": [{"role": "user", "content": "Hello world"}]
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    let _ = r3.into_body().collect().await;

    // 4. Benchmark traffic (`locaility-bench`) -> MUST NOT pollute `joint_arm_scorecards`.
    let r4 = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/chat/completions"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .header("X-LOCAILITY-Agent", "locaility-bench")
                .body(Full::new(Bytes::from(
                    json!({
                        "model": "qwen3-coder",
                        "messages": [{"role": "user", "content": "Bench blender"}],
                        "tools": [{"type": "function", "function": {"name": "blender_execute_code"}}]
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r4.status(), StatusCode::OK);
    let _ = r4.into_body().collect().await;

    let conn = crate::scorecard::store::open_readonly(&dir)
        .unwrap()
        .unwrap();
    let opencode_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM joint_arm_scorecards WHERE harness_id = 'opencode' AND bridge_id = 'blender-mcp' AND facet = 'spatial-3d/dcc/blender'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    assert_eq!(
        opencode_cnt, 1,
        "expected passive opencode + blender-mcp joint row"
    );

    let claude_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM joint_arm_scorecards WHERE harness_id = 'claude-code' AND bridge_id = 'kicad-mcp'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    assert!(
        claude_cnt >= 1,
        "expected passive claude->claude-code + kicad-mcp joint row"
    );

    let unknown_or_bench: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM joint_arm_scorecards WHERE harness_id IN ('unknown', 'locaility-bench') OR bridge_id = ''",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    assert_eq!(
        unknown_or_bench, 0,
        "plain chat and locaility-bench traffic must never write passive joint_arm_scorecards rows"
    );

    gsrv.abort();
    bsrv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn retroactive_cloud_escalation_penalizes_joint_arm_and_unknown_bridge_header_is_rejected() {
    let mock_backend = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(json!({
                "id": "chatcmpl-esc",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "partial"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 20, "completion_tokens": 10}
            }))
        }),
    );
    let bl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend_url = format!("http://{}", bl.local_addr().unwrap());
    let bsrv = tokio::spawn(async move {
        let _ = axum::serve(bl, mock_backend).await;
    });

    let dir = unique_temp_dir("locaility-joint-cloud-esc");
    let mut models = BTreeMap::new();
    models.insert(
        "qwen3-coder".to_string(),
        ModelSpec {
            url: Some(backend_url),
            memory_gib: 8.0,
            roles: vec!["code".to_string()],
            modalities: vec!["text".to_string(), "tool_calling".to_string()],
            ..ModelSpec::default()
        },
    );
    let cfg = Config {
        runtime: "static".to_string(),
        slots: vec![SlotConfig {
            name: "slot1".to_string(),
            memory_gib: 24.0,
            ..SlotConfig::default()
        }],
        models,
        ..Config::default()
    };
    std::fs::write(
        dir.join("config.json"),
        json!({
            "schema_version": 1,
            "runtime": "static",
            "slots": [{"name": "slot1", "memory_gib": 24.0}],
            "models": {"qwen3-coder": {"memory_gib": 8.0}}
        })
        .to_string(),
    )
    .unwrap();

    let cfg_arc = Arc::new(RwLock::new(cfg));
    let sched = crate::scheduler::Scheduler::new(
        Arc::clone(&cfg_arc),
        crate::controller::Controller::Static,
    );
    let usage = Arc::new(crate::usage::UsageDb::new(&dir).unwrap());
    let holds =
        crate::task_holds::TaskHolds::new(&dir.join("holds.db"), 3600, 60, 120, 300, 5).unwrap();
    let state = AppState::new(
        cfg_arc,
        sched,
        crate::controller::Controller::Static,
        Arc::clone(&usage),
        holds,
        None,
    );
    let app = crate::router(state);
    let gl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_base = format!("http://{}", gl.local_addr().unwrap());
    let gsrv = tokio::spawn(async move {
        let _ = axum::serve(gl, app).await;
    });
    let client = crate::state::build_backend_client();

    // 1. Untrusted arbitrary `X-LOCAILITY-Bridge` value must be rejected (zero SQLite bloat).
    let r_bogus = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/chat/completions"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .header("X-LOCAILITY-Agent", "opencode")
                .header("X-LOCAILITY-Facet", "spatial-3d/dcc/blender")
                .header("X-LOCAILITY-Bridge", "bogus-injected-bridge-999")
                .body(Full::new(Bytes::from(
                    json!({
                        "model": "qwen3-coder",
                        "messages": [{"role": "user", "content": "Mesh bevel"}]
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_bogus.status(), StatusCode::OK);
    let _ = r_bogus.into_body().collect().await;

    // 2. Valid local request with task_id = "task-blender-esc-1", followed by cloud escalation.
    let r_local = client
        .request(
            Request::builder()
                .method("POST")
                .uri(format!("{gw_base}/v1/chat/completions"))
                .header("host", "127.0.0.1")
                .header("content-type", "application/json")
                .header("X-LOCAILITY-Agent", "opencode")
                .header("X-LOCAILITY-Task", "task-blender-esc-1")
                .header("X-LOCAILITY-Facet", "spatial-3d/dcc/blender")
                .header("X-LOCAILITY-Bridge", "blender-mcp")
                .body(Full::new(Bytes::from(
                    json!({
                        "model": "qwen3-coder",
                        "messages": [{"role": "user", "content": "Create Geometry Nodes tree"}]
                    })
                    .to_string(),
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r_local.status(), StatusCode::OK);
    let _ = r_local.into_body().collect().await;

    usage
        .append_cloud(crate::usage::CloudUsageRecord {
            ts: None,
            agent: Some("opencode".to_string()),
            task_id: Some("task-blender-esc-1".to_string()),
            model: Some("claude-sonnet".to_string()),
            tag: Some("spatial-3d/dcc/blender".to_string()),
            tokens_in: 500,
            tokens_out: 300,
            cached_tokens: 0,
            reason: Some("escalation".to_string()),
            escalation: true,
        })
        .await;

    let conn = crate::scorecard::store::open_readonly(&dir)
        .unwrap()
        .unwrap();
    let bogus_cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM joint_arm_scorecards WHERE bridge_id = 'bogus-injected-bridge-999'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    assert_eq!(
        bogus_cnt, 0,
        "unknown X-LOCAILITY-Bridge values must be rejected"
    );

    let (beta_after, esc_after): (f64, i64) = conn
        .query_row(
            "SELECT beta, escalations FROM joint_arm_scorecards WHERE harness_id = 'opencode' AND bridge_id = 'blender-mcp' AND facet = 'spatial-3d/dcc/blender'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("opencode + blender-mcp joint row");
    assert!(
        esc_after >= 1 && beta_after > 2.0,
        "retroactive cloud escalation must increment escalations and beta on joint_arm_scorecards (got beta={beta_after}, esc={esc_after})"
    );

    gsrv.abort();
    bsrv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
