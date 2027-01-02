// crates/locaility-core/src/queue_store/tests_ttl_override.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for `completed_ttl_hours` / `completed_ttl_s` independent auto-pruning.

use std::sync::Arc;

use rusqlite::params;
use serde_json::json;

use super::*;
use crate::kit::test_env::unique_temp_dir;

fn make_rec(id: &str, task: &str, prompt: &str) -> QueuedPromptRecord {
    QueuedPromptRecord::new(
        id.to_string(),
        "qwen3-4b".to_string(),
        "/v1/chat/completions".to_string(),
        "agent-ttl".to_string(),
        Some(task.to_string()),
        Some(1),
        Some(1),
        prompt.to_string(),
        prompt.to_string(),
    )
}

#[test]
fn completed_ttl_hours_prunes_aged_complete_rows_while_keeping_incomplete_across_backends() {
    // Reject negative completed_ttl_hours fail-closed.
    let bad = json!({
        "queue_store": {
            "completed_ttl_hours": -2
        }
    });
    assert!(
        QueueStoreConfig::from_value(&bad).is_err(),
        "negative completed_ttl_hours must fail config parsing"
    );

    // Keep incomplete rows indefinitely (interrupted_ttl_s: 0), auto-prune complete rows after 1h.
    let cfg_val = json!({
        "queue_store": {
            "backend": "sqlite",
            "interrupted_ttl_s": 0,
            "completed_ttl_hours": 1
        }
    });
    let sqlite_cfg = QueueStoreConfig::from_value(&cfg_val).unwrap();
    let dir = unique_temp_dir("locaility-completed-ttl");

    let store = Arc::new(QueueStore::open(&sqlite_cfg, &dir).unwrap());
    store
        .enqueue_guarded(make_rec("req-inc", "task-inc", "user: still incomplete"))
        .leak_for_crash_test();
    store
        .enqueue_guarded(make_rec("req-done", "task-done", "user: already completed"))
        .leak_for_crash_test();
    store.recover_interrupted().unwrap();
    store.mark_interrupted_completed_ids(&["req-done".to_string()]);

    // Age both rows by 2 hours in SQLite.
    let two_hours_ago = now_ms() - 2 * 3_600 * 1_000;
    {
        let conn = rusqlite::Connection::open(dir.join(DB_FILENAME)).unwrap();
        conn.execute(
            "UPDATE queue_entries SET updated_at_ms = ?1, enqueued_at_ms = ?1",
            params![two_hours_ago],
        )
        .unwrap();
    }

    let remaining = store.list_interrupted();
    assert_eq!(
        remaining.len(),
        1,
        "aged complete row must be pruned while aged incomplete row remains: {remaining:?}"
    );
    assert_eq!(remaining[0].request_id, "req-inc");

    // Memory backend must honor the exact same completed_ttl_hours contract.
    let mem_cfg = QueueStoreConfig::from_value(&json!({
        "gateway": { "persist_queued_prompts": false },
        "queue_store": {
            "backend": "memory",
            "interrupted_ttl_s": 0,
            "completed_ttl_hours": 1
        }
    }))
    .unwrap();
    let mem_store = Arc::new(QueueStore::with_backend(
        Arc::new(MemoryBackend::new(mem_cfg.clone())),
        mem_cfg,
    ));
    let mut r_inc = make_rec("m-inc", "mt-1", "user: mem inc");
    r_inc.status = PromptStatus::Interrupted;
    r_inc.enqueued_at_ms = two_hours_ago;
    r_inc.updated_at_ms = two_hours_ago;

    let mut r_done = make_rec("m-done", "mt-2", "user: mem done");
    r_done.status = PromptStatus::InterruptedComplete;
    r_done.enqueued_at_ms = two_hours_ago;
    r_done.updated_at_ms = two_hours_ago;

    mem_store.backend.enqueue_or_attach_retry(&r_inc).unwrap();
    mem_store.backend.enqueue_or_attach_retry(&r_done).unwrap();

    let mem_remaining = mem_store.list_interrupted();
    assert_eq!(mem_remaining.len(), 1);
    assert_eq!(mem_remaining[0].request_id, "m-inc");

    let _ = std::fs::remove_dir_all(&dir);
}
