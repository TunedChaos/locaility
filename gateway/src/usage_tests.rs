// gateway/src/usage_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

fn temp_state(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("locaility-gateway-usage-{}", name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn report_groups_by_model_and_agent() {
    let state = temp_state("groups");
    let db = UsageDb::new(&state).unwrap();
    db.append(UsageRecord {
        kind: "local".into(),
        agent: Some("tester".into()),
        model: Some("alpha".into()),
        outcome: Some("ok".into()),
        prompt_tokens: Some(10),
        completion_tokens: Some(3),
        queue_ms: Some(100),
        latency_ms: Some(200),
        ..Default::default()
    })
    .await;
    db.append(UsageRecord {
        kind: "local".into(),
        agent: Some("other".into()),
        model: Some("alpha".into()),
        outcome: Some("ok".into()),
        prompt_tokens: Some(4),
        completion_tokens: Some(1),
        queue_ms: Some(300),
        latency_ms: Some(400),
        ..Default::default()
    })
    .await;
    db.append(UsageRecord {
        kind: "skip".into(),
        agent: Some("tester".into()),
        reason: Some("cloud".into()),
        ..Default::default()
    })
    .await;

    let report = db.report(None, "model").await;
    assert_eq!(report["local_requests"], 2);
    assert_eq!(report["skipped"], 1);
    assert!((report["local_ratio"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-9);
    let groups = report["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["key"], "alpha");
    assert_eq!(groups[0]["requests"], 2);
    assert_eq!(groups[0]["prompt_tokens"], 14);
    assert_eq!(groups[0]["completion_tokens"], 4);
    assert_eq!(groups[0]["avg_queue_ms"], 200);
    assert_eq!(groups[0]["avg_latency_ms"], 300);

    let report = db.report(None, "agent").await;
    let groups = report["groups"].as_array().unwrap();
    let keys: Vec<&str> = groups.iter().map(|g| g["key"].as_str().unwrap()).collect();
    assert_eq!(keys, vec!["other", "tester"]);

    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn failed_outcomes_are_not_local_requests() {
    let state = temp_state("failed");
    let db = UsageDb::new(&state).unwrap();
    db.append(UsageRecord {
        kind: "local".into(),
        model: Some("alpha".into()),
        outcome: Some("backend_error".into()),
        status: Some(502),
        ..Default::default()
    })
    .await;
    let report = db.report(None, "model").await;
    assert_eq!(report["local_requests"], 0);
    assert_eq!(report["groups"].as_array().unwrap().len(), 0);
    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn imports_legacy_jsonl_once() {
    let state = temp_state("jsonl");
    std::fs::write(
        state.join("usage.jsonl"),
        "{\"ts\": \"2026-01-02T03:04:05Z\", \"agent\": \"old\", \"model\": \"alpha\", \"seconds\": 1.5}\n\
         not json\n",
    )
    .unwrap();
    let db = UsageDb::new(&state).unwrap();
    let report = db.report(None, "model").await;
    assert_eq!(report["local_requests"], 1);
    assert_eq!(report["groups"].as_array().unwrap()[0]["prompt_tokens"], 0);
    assert!(!state.join("usage.jsonl").exists());
    assert!(state.join("usage.jsonl.imported").exists());
    // A second open must not import again.
    let db2 = UsageDb::new(&state).unwrap();
    let report = db2.report(None, "model").await;
    assert_eq!(report["local_requests"], 1);
    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn roi_fields_aggregate_over_ok_local_rows() {
    let state = temp_state("roi");
    let db = UsageDb::new(&state).unwrap();
    // Two ok local rows: 1000 prompt + 500 completion tokens, 2000ms total
    // latency, one warm (queue 100) and one cold (queue 900).
    db.append(UsageRecord {
        kind: "local".into(),
        model: Some("alpha".into()),
        outcome: Some("ok".into()),
        prompt_tokens: Some(600),
        completion_tokens: Some(300),
        queue_ms: Some(100),
        latency_ms: Some(1000),
        ..Default::default()
    })
    .await;
    db.append(UsageRecord {
        kind: "local".into(),
        model: Some("alpha".into()),
        outcome: None,
        prompt_tokens: Some(400),
        completion_tokens: Some(200),
        queue_ms: Some(900),
        latency_ms: Some(1000),
        ..Default::default()
    })
    .await;
    // A failed local row and a skip must not affect ROI.
    db.append(UsageRecord {
        kind: "local".into(),
        outcome: Some("backend_error".into()),
        prompt_tokens: Some(9999),
        completion_tokens: Some(9999),
        latency_ms: Some(5000),
        ..Default::default()
    })
    .await;
    db.append(UsageRecord {
        kind: "skip".into(),
        reason: Some("trivial".into()),
        ..Default::default()
    })
    .await;

    let report = db.report_with_rates(None, "model", 3.0, 15.0).await;
    assert_eq!(report["prompt_tokens"], 1000);
    assert_eq!(report["completion_tokens"], 500);
    // 500 completion / 2.0s = 250 tok/s.
    assert!((report["avg_tok_s"].as_f64().unwrap() - 250.0).abs() < 1e-9);
    // 1 of 2 ok rows had queue_ms < 500.
    assert!((report["warm_hit_pct"].as_f64().unwrap() - 50.0).abs() < 1e-9);
    // (1000/1e6)*3 + (500/1e6)*15 = 0.003 + 0.0075 = 0.0105
    assert!((report["est_cloud_saved_usd"].as_f64().unwrap() - 0.0105).abs() < 1e-9);
    // Existing keys unchanged.
    assert_eq!(report["local_requests"], 2);
    assert_eq!(report["skipped"], 1);

    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn roi_zeroes_without_latency_and_empty_db() {
    let state = temp_state("roi-empty");
    let db = UsageDb::new(&state).unwrap();
    let report = db.report(None, "model").await;
    assert_eq!(report["prompt_tokens"], 0);
    assert_eq!(report["avg_tok_s"].as_f64().unwrap(), 0.0);
    assert_eq!(report["warm_hit_pct"].as_f64().unwrap(), 0.0);
    assert_eq!(report["est_cloud_saved_usd"].as_f64().unwrap(), 0.0);
    assert_eq!(report["groups"].as_array().unwrap().len(), 0);

    // Ok local rows with no latency data yield avg_tok_s 0 but still cost.
    db.append(UsageRecord {
        kind: "local".into(),
        prompt_tokens: Some(1_000_000),
        completion_tokens: Some(1_000_000),
        ..Default::default()
    })
    .await;
    let report = db.report(None, "model").await;
    assert_eq!(report["avg_tok_s"].as_f64().unwrap(), 0.0);
    // (1e6/1e6)*3 + (1e6/1e6)*15 = 18
    assert!((report["est_cloud_saved_usd"].as_f64().unwrap() - 18.0).abs() < 1e-9);
    // queue_ms NULL is not a warm hit.
    assert_eq!(report["warm_hit_pct"].as_f64().unwrap(), 0.0);
    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn successful_local_gets_rounds_task_and_effort_row() {
    let state = temp_state("rounds");
    let db = UsageDb::new(&state).unwrap();
    // Two rounds of one task, then a headerless request.
    let mut first = UsageRecord {
        kind: "local".into(),
        agent: Some("tester".into()),
        model: Some("alpha".into()),
        endpoint: Some("/v1/chat/completions".into()),
        outcome: Some("ok".into()),
        task_id: Some("task-a".into()),
        prompt_tokens: Some(10),
        completion_tokens: Some(5),
        latency_ms: Some(100),
        ..Default::default()
    };
    assert!(db.append_record_sync(&mut first));
    assert_eq!(first.rounds, Some(1));
    assert_eq!(first.clean_first_pass, Some(1));
    // Non-stream ttft falls back to latency when unset.
    assert_eq!(first.ttft_ms, Some(100));

    let mut second = UsageRecord {
        kind: "local".into(),
        agent: Some("tester".into()),
        model: Some("alpha".into()),
        endpoint: Some("/v1/chat/completions".into()),
        outcome: Some("ok".into()),
        task_id: Some("task-a".into()),
        prompt_tokens: Some(20),
        completion_tokens: Some(5),
        latency_ms: Some(200),
        ttft_ms: Some(30),
        ..Default::default()
    };
    assert!(db.append_record_sync(&mut second));
    assert_eq!(second.rounds, Some(2));
    assert_eq!(second.clean_first_pass, Some(0));
    // A measured ttft is kept, not overwritten.
    assert_eq!(second.ttft_ms, Some(30));

    // No header: a generated per-request task id, its own single round.
    let mut alone = UsageRecord {
        kind: "local".into(),
        endpoint: Some("/v1/chat/completions".into()),
        outcome: Some("ok".into()),
        latency_ms: Some(50),
        ..Default::default()
    };
    assert!(db.append_record_sync(&mut alone));
    assert_eq!(alone.rounds, Some(1));
    assert_eq!(alone.clean_first_pass, Some(1));
    let alone_task = alone.task_id.clone().expect("generated task id");
    assert_ne!(alone_task, "task-a");

    // The effort row of task-a aggregates both rounds.
    let conn = db.conn.lock().unwrap();
    let (rounds, tokens, agent, clean): (i64, i64, String, i64) = conn
        .query_row(
            "SELECT rounds, tokens, agent, clean_first_pass FROM effort_events WHERE task_id = 'task-a'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        (rounds, tokens, agent.as_str(), clean),
        (2, 40, "tester", 0)
    );
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM effort_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 2);
    drop(conn);
    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn failed_skips_and_embeddings_get_no_rounds_or_effort() {
    let state = temp_state("no-rounds");
    let db = UsageDb::new(&state).unwrap();
    db.append_record(UsageRecord {
        kind: "local".into(),
        outcome: Some("backend_error".into()),
        latency_ms: Some(10),
        ..Default::default()
    })
    .await;
    db.append_record(UsageRecord {
        kind: "skip".into(),
        reason: Some("trivial".into()),
        ..Default::default()
    })
    .await;
    db.append_record(UsageRecord {
        kind: "local".into(),
        endpoint: Some("/v1/embeddings".into()),
        outcome: Some("ok".into()),
        latency_ms: Some(10),
        ..Default::default()
    })
    .await;
    let conn = db.conn.lock().unwrap();
    let effort_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM effort_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(effort_rows, 0);
    let plain: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM usage WHERE rounds IS NULL AND task_id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(plain, 3);
    drop(conn);
    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn new_db_has_effort_table_and_columns() {
    let state = temp_state("fresh");
    let db = UsageDb::new(&state).unwrap();
    let conn = db.conn.lock().unwrap();
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'effort_events'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 1);
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(usage)")
        .unwrap()
        .query_map([], |r| r.get(1))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    for col in ["ttft_ms", "rounds", "task_id", "clean_first_pass"] {
        assert!(cols.iter().any(|c| c == col), "missing column {col}");
    }
    drop(conn);
    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn cached_prompt_tokens_split_and_discount_pricing() {
    let state = temp_state("cached");
    let db = UsageDb::new(&state).unwrap();
    // 2000 prompt tokens, 1000 of them cache hits, 1000 completion tokens.
    db.append(UsageRecord {
        kind: "local".into(),
        model: Some("alpha".into()),
        outcome: Some("ok".into()),
        prompt_tokens: Some(2000),
        completion_tokens: Some(1000),
        cached_prompt_tokens: Some(1000),
        ..Default::default()
    })
    .await;
    let report = db.report_with_rates(None, "model", 3.0, 15.0).await;
    assert_eq!(report["prompt_tokens"], 2000);
    assert_eq!(report["new_prompt_tokens"], 1000);
    assert_eq!(report["cached_prompt_tokens"], 1000);
    assert_eq!(report["is_estimate"], true);
    // (1000/1e6)*3 + (1000/1e6)*3*0.1 + (1000/1e6)*15
    // = 0.003 + 0.0003 + 0.015 = 0.0183 (exact under round4)
    assert!((report["est_cloud_saved_usd"].as_f64().unwrap() - 0.0183).abs() < 1e-9);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn cached_tokens_above_prompt_total_are_clamped() {
    let totals = RoiTotals {
        ok: 1,
        prompt: 10,
        cached: 99,
        ..Default::default()
    };
    let fields = roi_fields(&totals, 3.0, 15.0);
    assert_eq!(fields["cached_prompt_tokens"], 10);
    assert_eq!(fields["new_prompt_tokens"], 0);
}

#[tokio::test]
async fn cloud_usage_rows_aggregate_into_report() {
    let state = temp_state("cloud");
    let db = UsageDb::new(&state).unwrap();
    // Empty cloud_usage: the aggregate keys exist and are zero.
    let report = db.report(None, "model").await;
    assert_eq!(report["cloud_requests"], 0);
    assert_eq!(report["cloud_tokens_in"], 0);
    assert_eq!(report["cloud_tokens_out"], 0);
    assert_eq!(report["cloud_cached_tokens"], 0);

    db.append_cloud(CloudUsageRecord {
        agent: Some("tester".into()),
        task_id: Some("task-a".into()),
        model: Some("cloud-model".into()),
        tokens_in: 1200,
        tokens_out: 300,
        cached_tokens: 200,
        reason: Some("current-facts".into()),
        ..Default::default()
    })
    .await;
    db.append_cloud(CloudUsageRecord {
        agent: Some("tester".into()),
        task_id: Some("task-b".into()),
        tokens_in: 800,
        tokens_out: 100,
        ..Default::default()
    })
    .await;
    let report = db.report(None, "model").await;
    assert_eq!(report["cloud_requests"], 2);
    assert_eq!(report["cloud_tokens_in"], 2000);
    assert_eq!(report["cloud_tokens_out"], 400);
    assert_eq!(report["cloud_cached_tokens"], 200);
    // Local ROI is untouched by cloud rows, while net saved reflects cloud spend.
    assert_eq!(report["est_cloud_saved_usd"].as_f64().unwrap(), 0.0);
    assert!(report["est_cloud_spend_usd"].as_f64().unwrap() > 0.0);
    assert_eq!(report["escalation_requests"], 0);
    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test]
async fn separates_first_pass_from_retry_churn_and_cloud_escalations() {
    let state = temp_state("roi-retry-esc");
    let db = UsageDb::new(&state).unwrap();

    // Round 1 of task-fix: first-pass local work (1000 prompt, 500 completion).
    let mut r1 = UsageRecord {
        kind: "local".into(),
        agent: Some("coder".into()),
        model: Some("qwen4".into()),
        endpoint: Some("/v1/chat/completions".into()),
        outcome: Some("ok".into()),
        task_id: Some("task-fix".into()),
        prompt_tokens: Some(1000),
        completion_tokens: Some(500),
        latency_ms: Some(1000),
        queue_ms: Some(100),
        ..Default::default()
    };
    assert!(db.append_record_sync(&mut r1));
    assert_eq!(r1.is_retry, Some(0));

    // Round 2 of task-fix: fix-loop retry churn (3000 prompt, 1500 completion).
    // Must NOT inflate est_cloud_saved_usd!
    let mut r2 = UsageRecord {
        kind: "local".into(),
        agent: Some("coder".into()),
        model: Some("qwen4".into()),
        endpoint: Some("/v1/chat/completions".into()),
        outcome: Some("ok".into()),
        task_id: Some("task-fix".into()),
        prompt_tokens: Some(3000),
        completion_tokens: Some(1500),
        latency_ms: Some(2000),
        queue_ms: Some(100),
        ..Default::default()
    };
    assert!(db.append_record_sync(&mut r2));
    assert_eq!(r2.rounds, Some(2));
    assert_eq!(r2.is_retry, Some(1));

    // Escalation cloud call on the same task_id (detected automatically via task_id)
    // plus one standalone non-escalation cloud call on a different task.
    db.append_cloud(CloudUsageRecord {
        agent: Some("coder".into()),
        task_id: Some("task-fix".into()),
        tokens_in: 1000,
        tokens_out: 200,
        reason: Some("fix-loop-cap".into()),
        ..Default::default()
    })
    .await;
    db.append_cloud(CloudUsageRecord {
        agent: Some("coder".into()),
        task_id: Some("task-web".into()),
        tokens_in: 500,
        tokens_out: 100,
        reason: Some("current-facts".into()),
        ..Default::default()
    })
    .await;

    let report = db.report_with_rates(None, "model", 3.0, 15.0).await;
    assert_eq!(report["first_pass_requests"], 1);
    assert_eq!(report["retry_requests"], 1);
    assert_eq!(report["first_pass_prompt_tokens"], 1000);
    assert_eq!(report["first_pass_completion_tokens"], 500);
    assert_eq!(report["retry_prompt_tokens"], 3000);
    assert_eq!(report["retry_completion_tokens"], 1500);
    assert!((report["retry_ratio"].as_f64().unwrap() - 0.5).abs() < 1e-9);
    assert!((report["retry_pct"].as_f64().unwrap() - 50.0).abs() < 1e-9);
    // First-pass only: (1000/1e6)*3 + (500/1e6)*15 = 0.0105.
    assert!((report["est_cloud_saved_usd"].as_f64().unwrap() - 0.0105).abs() < 1e-9);
    assert!((report["est_gross_cloud_saved_usd"].as_f64().unwrap() - 0.0105).abs() < 1e-9);
    // Retry churn priced separately: (3000/1e6)*3 + (1500/1e6)*15 = 0.0315.
    assert!((report["est_retry_churn_usd"].as_f64().unwrap() - 0.0315).abs() < 1e-9);
    // Cloud spend total: (1500/1e6)*3 + (300/1e6)*15 = 0.0045 + 0.0045 = 0.009.
    assert!((report["est_cloud_spend_usd"].as_f64().unwrap() - 0.009).abs() < 1e-9);
    // Escalation subset: task-fix only: (1000/1e6)*3 + (200/1e6)*15 = 0.006.
    assert_eq!(report["escalation_requests"], 1);
    assert_eq!(report["escalation_tokens_in"], 1000);
    assert_eq!(report["escalation_tokens_out"], 200);
    assert!((report["est_escalation_spend_usd"].as_f64().unwrap() - 0.006).abs() < 1e-9);
    // Net saved: 0.0105 - 0.009 = 0.0015.
    assert!((report["est_net_saved_usd"].as_f64().unwrap() - 0.0015).abs() < 1e-9);
    assert_eq!(report["savings_basis"], "gross_upper_bound_first_pass");
    let _ = std::fs::remove_dir_all(&state);
}
