// crates/locaility-domain/src/db/usage_interrupted.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Retroactive reconciliation of crash-recovered `Interrupted` tasks against
//! finished `usage` and `cloud_usage` rows in `locaility.db`.

use rusqlite::params;

use crate::clock;
use crate::queue_store::QueueStore;
use crate::usage::UsageDb;

impl UsageDb {
    /// Promote any unresolved crash-recovered `Interrupted` rows that carry a
    /// `task_id` to `InterruptedComplete` when `locaility.db` already recorded a
    /// finished post-enqueue local generation (`outcome = "ok"`) or a post-enqueue
    /// cloud fallback/escalation (`cloud_usage`) for that `task_id`.
    ///
    /// Fast path: returns immediately without acquiring the SQLite mutex when
    /// `queue_store` has no unresolved `task_id`-bearing interrupted entries.
    pub fn reconcile_interrupted_completions(&self, queue_store: &QueueStore) -> usize {
        let pending = queue_store.unresolved_interrupted_tasks();
        if pending.is_empty() {
            return 0;
        }
        let matched_ids: Vec<String> = {
            let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let mut matched = Vec::new();
            for (req_id, task_id, enqueued_ms) in pending {
                let since_epoch = enqueued_ms.saturating_add(999).div_euclid(1_000);
                let since_iso = clock::epoch_to_utc_iso(since_epoch);
                let local_done = conn
                    .query_row(
                        "SELECT 1 FROM usage
                         WHERE task_id = ?1 AND ts >= ?2
                           AND kind = 'local' AND (outcome IS NULL OR outcome = 'ok')
                         LIMIT 1",
                        params![task_id, since_iso],
                        |_| Ok(()),
                    )
                    .is_ok();
                if local_done {
                    matched.push(req_id);
                    continue;
                }
                let cloud_done = conn
                    .query_row(
                        "SELECT 1 FROM cloud_usage
                         WHERE task_id = ?1 AND ts >= ?2
                         LIMIT 1",
                        params![task_id, since_iso],
                        |_| Ok(()),
                    )
                    .is_ok();
                if cloud_done {
                    matched.push(req_id);
                }
            }
            matched
        };
        queue_store.mark_interrupted_completed_ids(&matched_ids)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::clock;
    use crate::kit::test_env::unique_temp_dir;
    use crate::queue_store::{PromptStatus, QueueStore, QueueStoreConfig, QueuedPromptRecord};
    use crate::usage::{CloudUsageRecord, UsageDb, UsageRecord};

    fn interrupted_task_rec(id: &str, task: &str, enqueued_ms: i64) -> QueuedPromptRecord {
        let mut r = QueuedPromptRecord::new(
            id.to_string(),
            "qwen".to_string(),
            "/v1/chat/completions".to_string(),
            "bench-cloud".to_string(),
            Some(task.to_string()),
            None,
            None,
            "prompt".to_string(),
            format!("user: prompt for {task}"),
        );
        r.enqueued_at_ms = enqueued_ms;
        r.updated_at_ms = enqueued_ms + 500;
        r
    }

    #[tokio::test]
    async fn reconciles_post_enqueue_local_ok_and_cloud_escalation_only() {
        let dir = unique_temp_dir("locaility-usage-reconcile");
        std::fs::create_dir_all(&dir).unwrap();
        let usage = UsageDb::new(&dir.join("locaility.db")).unwrap();
        let qcfg = QueueStoreConfig {
            interrupted_ttl_s: 0,
            ..QueueStoreConfig::default()
        };

        let base_epoch_s: i64 = 1_767_225_600; // 2026-01-01T00:00:00+00:00
        let base_ms = base_epoch_s * 1_000;

        {
            let qstore = Arc::new(QueueStore::open(&qcfg, &dir).unwrap());
            for (id, task) in [
                ("req-ok", "task-local-ok"),
                ("req-cloud", "task-cloud-esc"),
                ("req-fail", "task-failed-only"),
                ("req-old", "task-before-crash"),
            ] {
                qstore
                    .enqueue_guarded(interrupted_task_rec(id, task, base_ms))
                    .leak_for_crash_test();
            }
        }
        let qstore = QueueStore::open(&qcfg, &dir).unwrap();

        // 1. Post-enqueue successful local run -> should mark req-ok complete.
        usage
            .append_record(UsageRecord {
                ts: Some(clock::epoch_to_utc_iso(base_epoch_s + 5)),
                kind: "local".into(),
                agent: Some("bench-cloud".into()),
                model: Some("qwen".into()),
                endpoint: Some("/v1/chat/completions".into()),
                status: Some(200),
                outcome: Some("ok".into()),
                task_id: Some("task-local-ok".into()),
                ..UsageRecord::default()
            })
            .await;

        // 2. Post-enqueue cloud escalation -> should mark req-cloud complete.
        usage
            .append_cloud(CloudUsageRecord {
                ts: Some(clock::epoch_to_utc_iso(base_epoch_s + 10)),
                agent: Some("bench-cloud".into()),
                task_id: Some("task-cloud-esc".into()),
                model: Some("claude".into()),
                tokens_in: 120,
                tokens_out: 80,
                escalation: true,
                ..CloudUsageRecord::default()
            })
            .await;

        // 3. Post-enqueue failed local run -> must remain incomplete.
        usage
            .append_record(UsageRecord {
                ts: Some(clock::epoch_to_utc_iso(base_epoch_s + 5)),
                kind: "local".into(),
                agent: Some("bench-cloud".into()),
                model: Some("qwen".into()),
                endpoint: Some("/v1/chat/completions".into()),
                status: Some(502),
                outcome: Some("backend_error".into()),
                task_id: Some("task-failed-only".into()),
                ..UsageRecord::default()
            })
            .await;

        // 4. Pre-enqueue historical run (10s earlier) -> must remain incomplete.
        usage
            .append_record(UsageRecord {
                ts: Some(clock::epoch_to_utc_iso(base_epoch_s - 10)),
                kind: "local".into(),
                agent: Some("bench-cloud".into()),
                model: Some("qwen".into()),
                endpoint: Some("/v1/chat/completions".into()),
                status: Some(200),
                outcome: Some("ok".into()),
                task_id: Some("task-before-crash".into()),
                ..UsageRecord::default()
            })
            .await;

        let promoted = usage.reconcile_interrupted_completions(&qstore);
        assert_eq!(promoted, 2);

        let rows = qstore.list_interrupted();
        let status_of = |id: &str| {
            rows.iter()
                .find(|r| r.request_id == id)
                .map(|r| r.status)
                .unwrap()
        };
        assert_eq!(status_of("req-ok"), PromptStatus::InterruptedComplete);
        assert_eq!(status_of("req-cloud"), PromptStatus::InterruptedComplete);
        assert_eq!(status_of("req-fail"), PromptStatus::Interrupted);
        assert_eq!(status_of("req-old"), PromptStatus::Interrupted);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn pre_crash_round1_within_one_second_does_not_falsely_complete_crashed_round2() {
        let dir = unique_temp_dir("locaility-usage-subsecond");
        std::fs::create_dir_all(&dir).unwrap();
        let usage = UsageDb::new(&dir.join("locaility.db")).unwrap();
        let qcfg = QueueStoreConfig {
            interrupted_ttl_s: 0,
            ..QueueStoreConfig::default()
        };

        let round1_epoch_s: i64 = 1_767_225_700;
        // Round 1 completed at t = 100s; Round 2 enqueued 400ms later and crashed; restart recovered at t = 102s.
        usage
            .append_record(UsageRecord {
                ts: Some(clock::epoch_to_utc_iso(round1_epoch_s)),
                kind: "local".into(),
                agent: Some("bench-cloud".into()),
                model: Some("qwen".into()),
                endpoint: Some("/v1/chat/completions".into()),
                status: Some(200),
                outcome: Some("ok".into()),
                task_id: Some("task-fast-rounds".into()),
                ..UsageRecord::default()
            })
            .await;

        {
            let qstore = Arc::new(QueueStore::open(&qcfg, &dir).unwrap());
            let mut r2 =
                interrupted_task_rec("req-r2", "task-fast-rounds", round1_epoch_s * 1_000 + 400);
            r2.updated_at_ms = (round1_epoch_s + 2) * 1_000;
            qstore.enqueue_guarded(r2).leak_for_crash_test();
        }
        // Simulate recovery timestamp at t = 102s (> round1_epoch_s = 100s).
        let conn = rusqlite::Connection::open(dir.join("queue.db")).unwrap();
        conn.execute(
            "UPDATE queue_entries SET status = 'interrupted', updated_at_ms = ?1 WHERE request_id = 'req-r2'",
            rusqlite::params![(round1_epoch_s + 2) * 1_000],
        )
        .unwrap();
        drop(conn);

        let qstore = QueueStore::with_backend(
            Arc::new(crate::queue_store::sqlite::SqliteQueueStore::open(&dir, &qcfg).unwrap()),
            qcfg,
        );
        assert_eq!(usage.reconcile_interrupted_completions(&qstore), 0);
        assert_eq!(
            qstore.list_interrupted()[0].status,
            PromptStatus::Interrupted
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
