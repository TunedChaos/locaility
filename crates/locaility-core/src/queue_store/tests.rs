// crates/locaility-core/src/queue_store/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for crash-durable `QueueStore` (SQLite WAL, memory, and Valkey RESP2).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::json;

use super::*;
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

fn sample_record(id: &str, model: &str, prompt: &str) -> QueuedPromptRecord {
    QueuedPromptRecord::new(
        id.to_string(),
        model.to_string(),
        "/v1/chat/completions".to_string(),
        "test-agent".to_string(),
        Some("task-1".to_string()),
        Some(1),
        Some(3),
        prompt.chars().take(80).collect(),
        prompt.to_string(),
    )
}

#[test]
fn config_rejects_embedded_url_credentials_and_validates_bounds() {
    let bad_cred = json!({
        "queue_store": {
            "backend": "valkey",
            "url": "valkey://:secretpass@127.0.0.1:6379/0"
        }
    });
    assert!(QueueStoreConfig::from_value(&bad_cred).is_err());

    let bad_bounds = json!({
        "queue_store": {
            "max_entries": 0
        }
    });
    assert!(QueueStoreConfig::from_value(&bad_bounds).is_err());

    let good = json!({
        "gateway": { "persist_queued_prompts": false },
        "queue_store": {
            "backend": "valkey",
            "url": "valkeys://cache.example.local:6379/2",
            "auth_token_env": "LOCAILITY_VALKEY_TOKEN",
            "interrupted_ttl_s": 1200,
            "max_entries": 64,
            "max_prompt_bytes": 4096
        }
    });
    let cfg = QueueStoreConfig::from_value(&good).unwrap();
    assert!(!cfg.persist_queued_prompts);
    assert_eq!(cfg.backend, QueueBackendKind::Valkey);
    assert_eq!(cfg.max_entries, 64);
    assert_eq!(cfg.max_prompt_bytes, 4096);
}

#[test]
fn sqlite_wal_permissions_raii_cleanup_and_crash_recovery() {
    let dir = unique_temp_dir("locaility-queue-sqlite");
    let cfg = QueueStoreConfig {
        max_entries: 4,
        max_prompt_bytes: 256,
        interrupted_ttl_s: 3600,
        ..QueueStoreConfig::default()
    };

    {
        let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
        assert_eq!(store.backend_name(), "sqlite");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(dir.join(DB_FILENAME)).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }

        // Normal RAII drop removes the row cleanly.
        {
            let g1 = store.enqueue_guarded(sample_record("req-clean", "qwen", "hello world"));
            assert_eq!(store.list_upcoming().len(), 1);
            g1.mark_running("slot1", "local");
            assert_eq!(store.list_upcoming().len(), 0);
        }
        assert_eq!(store.list_upcoming().len(), 0);
        assert_eq!(store.list_interrupted().len(), 0);

        // Simulate crash while one request is queued and one is running.
        let long_prompt = "a".repeat(600);
        let g_queued = store.enqueue_guarded(sample_record("req-q", "qwen", &long_prompt));
        let g_running = store.enqueue_guarded(sample_record("req-r", "llama", "running prompt"));
        g_running.mark_running("slot1", "local");
        g_queued.leak_for_crash_test();
        g_running.leak_for_crash_test();
    }

    // Reopen simulates gateway restart: both leftover rows recover as interrupted.
    let reopened = QueueStore::open(&cfg, &dir).unwrap();
    assert_eq!(reopened.list_upcoming().len(), 0);
    let interrupted = reopened.list_interrupted();
    assert_eq!(interrupted.len(), 2);
    let q_rec = interrupted
        .iter()
        .find(|r| r.request_id == "req-q")
        .unwrap();
    assert_eq!(q_rec.status, PromptStatus::Interrupted);
    assert!(q_rec.prompt_full.len() <= 256);

    assert!(reopened.dismiss_interrupted("req-q").unwrap());
    assert!(!reopened.dismiss_interrupted("req-q").unwrap());
    assert_eq!(reopened.list_interrupted().len(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn memory_only_mode_does_not_create_queue_db() {
    let dir = unique_temp_dir("locaility-queue-mem");
    let cfg = QueueStoreConfig {
        persist_queued_prompts: false,
        ..QueueStoreConfig::default()
    };
    let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
    assert_eq!(store.backend_name(), "memory");
    let _g = store.enqueue_guarded(sample_record("req-mem", "qwen", "ephemeral"));
    assert_eq!(store.list_upcoming().len(), 1);
    assert!(!dir.join(DB_FILENAME).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Minimal in-process mock RESP2 server for testing `ValkeyQueueStore`.
fn spawn_mock_valkey(expected_auth: Option<&str>) -> (u16, Arc<Mutex<HashMap<String, String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hashes: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let store_ref = Arc::clone(&hashes);
    let auth_req = expected_auth.map(str::to_string);

    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let store = Arc::clone(&store_ref);
            let expected = auth_req.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                let mut authed = expected.is_none();
                while let Some(args) = read_resp_cmd(&mut reader) {
                    if args.is_empty() {
                        break;
                    }
                    let cmd = args[0].to_ascii_uppercase();
                    if cmd == "AUTH" {
                        if expected.as_deref() == args.get(1).map(String::as_str) {
                            authed = true;
                            let _ = writer.write_all(b"+OK\r\n");
                        } else {
                            let _ = writer.write_all(b"-ERR invalid password\r\n");
                        }
                        continue;
                    }
                    if !authed {
                        let _ = writer.write_all(b"-NOAUTH Authentication required\r\n");
                        continue;
                    }
                    match cmd.as_str() {
                        "SELECT" => {
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                        "HSET" if args.len() >= 4 => {
                            let mut map = store.lock().unwrap();
                            map.insert(args[2].clone(), args[3].clone());
                            let _ = writer.write_all(b":1\r\n");
                        }
                        "HGET" if args.len() >= 3 => {
                            let map = store.lock().unwrap();
                            match map.get(&args[2]) {
                                Some(v) => {
                                    let _ = write!(writer, "${}\r\n{}\r\n", v.len(), v);
                                }
                                None => {
                                    let _ = writer.write_all(b"$-1\r\n");
                                }
                            }
                        }
                        "HDEL" if args.len() >= 3 => {
                            let mut map = store.lock().unwrap();
                            let mut removed = 0;
                            for k in &args[2..] {
                                if map.remove(k).is_some() {
                                    removed += 1;
                                }
                            }
                            let _ = write!(writer, ":{removed}\r\n");
                        }
                        "HGETALL" => {
                            let map = store.lock().unwrap();
                            let _ = write!(writer, "*{}\r\n", map.len() * 2);
                            for (k, v) in map.iter() {
                                let _ = write!(writer, "${}\r\n{}\r\n", k.len(), k);
                                let _ = write!(writer, "${}\r\n{}\r\n", v.len(), v);
                            }
                        }
                        _ => {
                            let _ = writer.write_all(b"-ERR unknown command\r\n");
                        }
                    }
                }
            });
        }
    });
    (port, hashes)
}

fn read_resp_cmd(r: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
    let mut line = String::new();
    if r.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        let mut len_line = String::new();
        r.read_line(&mut len_line).ok()?;
        let n: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
        let mut buf = vec![0u8; n];
        r.read_exact(&mut buf).ok()?;
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf).ok()?;
        args.push(String::from_utf8_lossy(&buf).into_owned());
    }
    Some(args)
}

#[test]
fn valkey_backend_auth_lifecycle_and_recovery() {
    let _lock = lock_env();
    let (port, _raw) = spawn_mock_valkey(Some("test-valkey-secret"));
    let _env = EnvGuard::set("LOCAILITY_TEST_VALKEY_TOKEN", "test-valkey-secret");

    let cfg = QueueStoreConfig {
        persist_queued_prompts: true,
        backend: QueueBackendKind::Valkey,
        url: Some(format!("valkey://127.0.0.1:{port}/1")),
        auth_token_env: Some("LOCAILITY_TEST_VALKEY_TOKEN".to_string()),
        max_entries: 16,
        max_prompt_bytes: 512,
        ..QueueStoreConfig::default()
    };
    let dir = unique_temp_dir("locaility-queue-valkey");
    let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
    assert_eq!(store.backend_name(), "valkey");

    let g1 = store.enqueue_guarded(sample_record("vk-1", "qwen", "queued on valkey"));
    assert_eq!(store.list_upcoming().len(), 1);
    g1.mark_running("slot1", "local");
    assert_eq!(store.list_upcoming().len(), 0);
    g1.leak_for_crash_test();

    // Restart recovers running Valkey row as interrupted.
    let reopened = QueueStore::open(&cfg, &dir).unwrap();
    let interrupted = reopened.list_interrupted();
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0].request_id, "vk-1");
    assert!(reopened.dismiss_interrupted("vk-1").unwrap());
    assert!(reopened.list_interrupted().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zero_token_prompt_uuid_deduplicates_retries_and_fix_rounds_across_crashes() {
    let dir = unique_temp_dir("locaility-queue-uuid-dedup");
    let cfg = QueueStoreConfig::default();

    // 1. Untracked prompt crashes on attempt 1.
    let mut r1 = QueuedPromptRecord::new(
        "req-u1".into(),
        "qwen3-coder".into(),
        "/v1/chat/completions".into(),
        "unknown".into(),
        None,
        None,
        None,
        "Classify ticket".into(),
        "user: Classify this support ticket as bug or billing.".into(),
    );
    r1.prompt_uuid = completion::derive_prompt_uuid(
        None,
        &r1.agent,
        &r1.endpoint,
        r1.task_id.as_deref(),
        r1.step,
        &r1.prompt_full,
        &r1.prompt_preview,
    );
    let expected_untracked_uuid = r1.prompt_uuid.clone();
    assert!(crate::slot_identity::is_valid_uuid(
        &expected_untracked_uuid
    ));

    // Task-tracked round 1 crashes too.
    let mut t1 = QueuedPromptRecord::new(
        "req-t1".into(),
        "qwen3-4b".into(),
        "/v1/chat/completions".into(),
        "bench-cloud".into(),
        Some("bench-code-json-escape".into()),
        None,
        None,
        "Implement escape_json".into(),
        "user: Implement escape_json in Rust.".into(),
    );
    t1.prompt_uuid = completion::derive_prompt_uuid(
        None,
        &t1.agent,
        &t1.endpoint,
        t1.task_id.as_deref(),
        t1.step,
        &t1.prompt_full,
        &t1.prompt_preview,
    );
    let expected_task_uuid = t1.prompt_uuid.clone();

    {
        let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
        let g1 = store.enqueue_guarded(r1);
        let g2 = store.enqueue_guarded(t1);
        g1.leak_for_crash_test();
        g2.leak_for_crash_test();
    }

    // 2. Restart #1 recovers 2 distinct interrupted rows; client retries both and crashes again.
    {
        let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
        assert_eq!(store.list_interrupted().len(), 2);

        // Untracked retry (routed to stepped-up model, whitespace variance).
        let mut r2 = QueuedPromptRecord::new(
            "req-u2".into(),
            "qwen3-32b".into(),
            "/v1/chat/completions".into(),
            "unknown".into(),
            None,
            None,
            None,
            "Classify ticket".into(),
            "user:   Classify this support ticket   as bug or billing. ".into(),
        );
        r2.prompt_uuid = completion::derive_prompt_uuid(
            None,
            &r2.agent,
            &r2.endpoint,
            r2.task_id.as_deref(),
            r2.step,
            &r2.prompt_full,
            &r2.prompt_preview,
        );
        assert_eq!(r2.prompt_uuid, expected_untracked_uuid);

        // Task-tracked fix-loop round 2 appends assistant + Verification failed.
        let mut t2 = QueuedPromptRecord::new(
            "req-t2".into(),
            "qwen3-4b".into(),
            "/v1/chat/completions".into(),
            "bench-cloud".into(),
            Some("bench-code-json-escape".into()),
            None,
            None,
            "Verification failed: empty Rust output".into(),
            "user: Implement escape_json in Rust.\nassistant: // empty\nuser: Verification failed: empty Rust output".into(),
        );
        t2.prompt_uuid = completion::derive_prompt_uuid(
            None,
            &t2.agent,
            &t2.endpoint,
            t2.task_id.as_deref(),
            t2.step,
            &t2.prompt_full,
            &t2.prompt_preview,
        );
        assert_eq!(t2.prompt_uuid, expected_task_uuid);

        let gu2 = store.enqueue_guarded(r2);
        let gt2 = store.enqueue_guarded(t2);

        // While retries are active, both rows report status = InterruptedRetrying (still only 2 rows!).
        let active_int = store.list_interrupted();
        assert_eq!(active_int.len(), 2);
        assert!(active_int
            .iter()
            .all(|r| r.status == PromptStatus::InterruptedRetrying && r.retry_count == 1));

        // Untracked retry finishes OK -> becomes InterruptedComplete; task retry crashes again!
        let mut gu2 = gu2;
        gu2.finish_with_outcome(true, Some("{\"category\":\"bug\"}"));
        gt2.leak_for_crash_test();
    }

    // 3. Restart #2: still exactly 2 rows! Untracked stays InterruptedComplete, crashed retry resets to Interrupted.
    let final_store = QueueStore::open(&cfg, &dir).unwrap();
    let rows = final_store.list_interrupted();
    assert_eq!(rows.len(), 2);
    let u_row = rows
        .iter()
        .find(|r| r.prompt_uuid == expected_untracked_uuid)
        .unwrap();
    assert_eq!(u_row.status, PromptStatus::InterruptedComplete);
    assert_eq!(u_row.retry_count, 1);
    assert_eq!(u_row.model, "qwen3-32b");
    assert_eq!(
        u_row.retry_output.as_deref(),
        Some("{\"category\":\"bug\"}")
    );

    let t_row = rows
        .iter()
        .find(|r| r.prompt_uuid == expected_task_uuid)
        .unwrap();
    assert_eq!(t_row.status, PromptStatus::Interrupted);
    assert_eq!(t_row.retry_count, 1);
    assert!(t_row.prompt_preview.contains("Verification failed"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn three_state_lifecycle_locks_dismissal_while_retrying_and_supports_batch_dismiss() {
    let dir = unique_temp_dir("locaility-queue-3state");
    let cfg = QueueStoreConfig::default();

    {
        let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
        for (id, task, prompt) in [
            ("req-a", "task-a", "user: prompt alpha"),
            ("req-b", "task-b", "user: prompt beta"),
            ("req-c", "task-c", "user: prompt gamma"),
        ] {
            let mut rec = sample_record(id, "qwen", prompt);
            rec.task_id = Some(task.to_string());
            rec.replay_body = Some(
                json!({"model": "qwen", "messages": [{"role": "user", "content": prompt}]})
                    .to_string(),
            );
            store.enqueue_guarded(rec).leak_for_crash_test();
        }
    }

    let store = Arc::new(QueueStore::open(&cfg, &dir).unwrap());
    // Mark req-c complete via task cycle completion.
    assert_eq!(store.mark_interrupted_task_complete("task-c"), 1);

    // Claim req-a for forced retry -> becomes InterruptedRetrying.
    let claimed = store.claim_for_forced_retry("req-a").unwrap();
    assert!(matches!(claimed, completion::ClaimRetryOutcome::Claimed(_)));
    assert!(matches!(
        store.claim_for_forced_retry("req-a").unwrap(),
        completion::ClaimRetryOutcome::AlreadyRetrying
    ));
    assert!(matches!(
        store.claim_for_forced_retry("req-c").unwrap(),
        completion::ClaimRetryOutcome::AlreadyComplete
    ));

    // Single dismiss on retrying row is blocked with CurrentlyRetrying.
    assert_eq!(
        store.dismiss_interrupted_checked("req-a").unwrap(),
        completion::DismissSingleOutcome::CurrentlyRetrying
    );

    // Batch Dismiss All skips req-a (retrying) and dismisses req-b (incomplete) + req-c (complete).
    let batch_res = store
        .dismiss_interrupted_batch(&completion::BulkDismissTarget::All)
        .unwrap();
    assert_eq!(batch_res.dismissed_ids.len(), 2);
    assert_eq!(batch_res.skipped_retrying, 1);
    assert_eq!(store.list_interrupted().len(), 1);
    assert_eq!(store.list_interrupted()[0].request_id, "req-a");

    // Failed forced retry reverts req-a back to Interrupted (incomplete).
    store
        .finish_interrupted_retry("req-a", false, None)
        .unwrap();
    assert_eq!(
        store.list_interrupted()[0].status,
        PromptStatus::Interrupted
    );

    // Retry again and succeed -> InterruptedComplete with retry_output, now dismissable!
    assert!(matches!(
        store.claim_for_forced_retry("req-a").unwrap(),
        completion::ClaimRetryOutcome::Claimed(_)
    ));
    store
        .finish_interrupted_retry("req-a", true, Some("solved alpha"))
        .unwrap();
    let snap = store.snapshot_json().1;
    assert_eq!(snap[0]["retry_state"], json!("complete"));
    assert_eq!(snap[0]["completed"], json!(true));
    assert_eq!(snap[0]["retrying"], json!(false));
    assert_eq!(snap[0]["retry_output"], json!("solved alpha"));

    assert_eq!(
        store.dismiss_interrupted_checked("req-a").unwrap(),
        completion::DismissSingleOutcome::Dismissed
    );
    assert!(store.list_interrupted().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sqlite_migrates_legacy_14_column_queue_db_additively_at_v1() {
    let dir = unique_temp_dir("locaility-queue-legacy-v1");
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join(DB_FILENAME);
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version (id INTEGER PRIMARY KEY CHECK (id = 1), version INTEGER NOT NULL);
             INSERT INTO schema_version (id, version) VALUES (1, 1);
             CREATE TABLE queue_entries (
               request_id TEXT PRIMARY KEY, model TEXT NOT NULL, endpoint TEXT NOT NULL DEFAULT '',
               agent TEXT NOT NULL DEFAULT '', task_id TEXT, step INTEGER, steps_declared INTEGER,
               prompt_preview TEXT NOT NULL DEFAULT '', prompt_full TEXT NOT NULL DEFAULT '',
               status TEXT NOT NULL, enqueued_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL,
               slot TEXT, node TEXT
             );
             INSERT INTO queue_entries VALUES (
               'legacy-1', 'qwen', '/v1/chat/completions', 'legacy-agent', NULL, NULL, NULL,
               'hi', 'user: hi', 'interrupted', 1000, 2000, NULL, NULL
             );",
        )
        .unwrap();
    }

    let cfg = QueueStoreConfig {
        interrupted_ttl_s: 0,
        ..QueueStoreConfig::default()
    };
    let store = QueueStore::open(&cfg, &dir).unwrap();
    let rows = store.list_interrupted();
    assert_eq!(rows.len(), 1);
    assert!(crate::slot_identity::is_valid_uuid(&rows[0].prompt_uuid));
    assert_eq!(rows[0].retry_count, 0);

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let ver: i64 = conn
        .query_row("SELECT version FROM schema_version WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(ver, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn max_entries_evicts_oldest_interrupted_in_memory_and_oversized_replay_body_drops_to_none() {
    let cfg = QueueStoreConfig {
        persist_queued_prompts: false,
        backend: QueueBackendKind::Memory,
        max_entries: 2,
        max_prompt_bytes: 256,
        interrupted_ttl_s: 0,
        ..QueueStoreConfig::default()
    };
    let store = Arc::new(QueueStore::with_backend(
        Arc::new(MemoryBackend::new(cfg.clone())),
        cfg,
    ));

    let mut big = sample_record("req-1", "qwen", "user: oldest");
    big.task_id = Some("t-1".into());
    big.enqueued_at_ms = 1_000;
    big.updated_at_ms = 1_000;
    big.replay_body = Some(format!(
        "{{\"messages\":[{{\"content\":\"{}\"}}]}}",
        "x".repeat(400)
    ));
    assert!(
        big.bounded(256).replay_body.is_none(),
        "oversized replay_body must not be sliced mid-JSON"
    );

    let mut r2 = sample_record("req-2", "qwen", "user: middle");
    r2.task_id = Some("t-2".into());
    r2.enqueued_at_ms = 2_000;
    r2.updated_at_ms = 2_000;

    let mut r3 = sample_record("req-3", "qwen", "user: newest");
    r3.task_id = Some("t-3".into());
    r3.enqueued_at_ms = 3_000;
    r3.updated_at_ms = 3_000;

    store.enqueue_guarded(big).leak_for_crash_test();
    store.enqueue_guarded(r2).leak_for_crash_test();
    store.recover_interrupted().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.enqueue_guarded(r3).leak_for_crash_test();
    store.recover_interrupted().unwrap();

    let kept: Vec<String> = store
        .list_interrupted()
        .into_iter()
        .map(|r| r.request_id)
        .collect();
    assert_eq!(kept, vec!["req-3".to_string(), "req-2".to_string()]);
}

#[test]
fn step_distinct_pipeline_prompts_do_not_cross_complete_each_other() {
    let store = Arc::new(QueueStore::in_memory());
    let mut step2 = QueuedPromptRecord::new(
        "req-step2".into(),
        "qwen".into(),
        "/v1/chat/completions".into(),
        "llm-ask".into(),
        Some("chain-task".into()),
        Some(2),
        Some(3),
        "Critique draft".into(),
        "user: Critique the draft".into(),
    );
    step2.enqueued_at_ms = 1_000;
    store.enqueue_guarded(step2).leak_for_crash_test();
    store.recover_interrupted().unwrap();

    let mut step1_retry = QueuedPromptRecord::new(
        "req-step1-retry".into(),
        "qwen".into(),
        "/v1/chat/completions".into(),
        "llm-ask".into(),
        Some("chain-task".into()),
        Some(1),
        Some(3),
        "Write draft".into(),
        "user: Write initial draft".into(),
    );
    step1_retry.enqueued_at_ms = 2_000;
    let mut g1 = store.enqueue_guarded(step1_retry);
    g1.finish_with_outcome(true, None);

    let rows = store.list_interrupted();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].status,
        PromptStatus::Interrupted,
        "completing step 1 must not mark step 2 complete"
    );
}
