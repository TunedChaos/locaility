// crates/locaility-core/src/queue_store/memory.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! In-memory `QueueStoreBackend` implementation used when prompt persistence is disabled.

use std::collections::HashMap;
use std::sync::Mutex;

use super::completion::{
    apply_attach_retry, claim_retry_in_map, collapse_duplicate_interrupted, dismiss_batch_in_map,
    dismiss_single_in_map, ensure_record_uuid, finish_retry_in_map, is_record_ttl_expired,
    BulkDismissResult, BulkDismissTarget, ClaimRetryOutcome, DismissSingleOutcome,
};
use super::{
    now_ms, truncate_utf8, PromptStatus, QueueStoreBackend, QueueStoreConfig, QueueStoreError,
    QueuedPromptRecord,
};

pub(super) struct MemoryBackend {
    cfg: QueueStoreConfig,
    entries: Mutex<HashMap<String, QueuedPromptRecord>>,
}

impl MemoryBackend {
    pub(super) fn new(cfg: QueueStoreConfig) -> Self {
        Self {
            cfg,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn prune_locked(&self, map: &mut HashMap<String, QueuedPromptRecord>) {
        let now = now_ms();
        let completed_ttl_s = self.cfg.effective_completed_ttl_s();
        if self.cfg.interrupted_ttl_s > 0 || completed_ttl_s > 0 {
            map.retain(|_, r| {
                !is_record_ttl_expired(
                    r.status,
                    r.updated_at_ms,
                    now,
                    self.cfg.interrupted_ttl_s,
                    completed_ttl_s,
                )
            });
        }
        for is_interrupted in [false, true] {
            let matching: Vec<((i64, i64), String)> = map
                .values()
                .filter(|r| {
                    if is_interrupted {
                        matches!(
                            r.status,
                            PromptStatus::Interrupted | PromptStatus::InterruptedComplete
                        )
                    } else {
                        r.status == PromptStatus::Queued
                    }
                })
                .map(|r| {
                    let key_ts = if is_interrupted {
                        (r.updated_at_ms, r.enqueued_at_ms)
                    } else {
                        (r.enqueued_at_ms, r.updated_at_ms)
                    };
                    (key_ts, r.request_id.clone())
                })
                .collect();
            if matching.len() > self.cfg.max_entries {
                let mut sorted = matching;
                if is_interrupted {
                    sorted.sort_by(|a, b| b.cmp(a));
                } else {
                    sorted.sort();
                }
                for (_, id) in sorted.into_iter().skip(self.cfg.max_entries) {
                    map.remove(&id);
                }
            }
        }
    }
}

impl QueueStoreBackend for MemoryBackend {
    fn enqueue_or_attach_retry(
        &self,
        record: &QueuedPromptRecord,
    ) -> Result<(String, bool), QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut rec = record.bounded(self.cfg.max_prompt_bytes);
        ensure_record_uuid(&mut rec);
        let existing_id = map
            .values()
            .find(|r| {
                r.prompt_uuid == rec.prompt_uuid
                    && matches!(
                        r.status,
                        PromptStatus::Interrupted | PromptStatus::InterruptedComplete
                    )
            })
            .map(|r| r.request_id.clone());
        if let Some(eid) = existing_id {
            if let Some(existing) = map.get_mut(&eid) {
                apply_attach_retry(existing, &rec, now_ms());
                return Ok((eid, true));
            }
        }
        let id = rec.request_id.clone();
        map.insert(id.clone(), rec);
        self.prune_locked(&mut map);
        Ok((id, false))
    }

    fn mark_running(
        &self,
        request_id: &str,
        slot: &str,
        node: &str,
        preserve_retrying: bool,
    ) -> Result<(), QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = map.get_mut(request_id) {
            if !preserve_retrying || !rec.status.is_interrupted_family() {
                rec.status = PromptStatus::Running;
            }
            rec.slot = Some(slot.to_string());
            rec.node = Some(node.to_string());
            rec.updated_at_ms = now_ms();
        }
        Ok(())
    }

    fn remove(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        Ok(map.remove(request_id).is_some())
    }

    fn list_upcoming(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_locked(&mut map);
        let mut out: Vec<QueuedPromptRecord> = map
            .values()
            .filter(|r| r.status == PromptStatus::Queued)
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            a.enqueued_at_ms
                .cmp(&b.enqueued_at_ms)
                .then_with(|| a.request_id.cmp(&b.request_id))
        });
        Ok(out)
    }

    fn list_interrupted(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_locked(&mut map);
        let mut out: Vec<QueuedPromptRecord> = map
            .values()
            .filter(|r| r.status.is_interrupted_family())
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.request_id.cmp(&b.request_id))
        });
        Ok(out)
    }

    fn recover_interrupted(&self) -> Result<usize, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let mut changed = 0;
        for rec in map.values_mut() {
            ensure_record_uuid(rec);
            if matches!(
                rec.status,
                PromptStatus::Queued | PromptStatus::Running | PromptStatus::InterruptedRetrying
            ) {
                rec.status = PromptStatus::Interrupted;
                rec.updated_at_ms = now;
                changed += 1;
            }
        }
        let all_int: Vec<QueuedPromptRecord> = map
            .values()
            .filter(|r| r.status.is_interrupted_family())
            .cloned()
            .collect();
        let (winners, dropped) = collapse_duplicate_interrupted(all_int);
        for id in dropped {
            map.remove(&id);
        }
        for w in winners {
            map.insert(w.request_id.clone(), w);
        }
        self.prune_locked(&mut map);
        Ok(changed)
    }

    fn dismiss_interrupted_checked(
        &self,
        request_id: &str,
    ) -> Result<DismissSingleOutcome, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        Ok(dismiss_single_in_map(&mut map, request_id))
    }

    fn dismiss_interrupted_batch(
        &self,
        target: &BulkDismissTarget,
    ) -> Result<BulkDismissResult, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        Ok(dismiss_batch_in_map(&mut map, target))
    }

    fn mark_interrupted_complete(
        &self,
        request_ids: &[String],
        output: Option<&str>,
    ) -> Result<usize, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let bounded_out = output
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, self.cfg.max_prompt_bytes));
        let now = now_ms();
        let mut count = 0usize;
        for id in request_ids {
            if let Some(rec) = map.get_mut(id) {
                if rec.status == PromptStatus::Interrupted {
                    rec.status = PromptStatus::InterruptedComplete;
                    rec.updated_at_ms = now;
                    if bounded_out.is_some() {
                        rec.retry_output = bounded_out.clone();
                    }
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    fn claim_for_forced_retry(
        &self,
        request_id: &str,
        model_override: Option<&str>,
    ) -> Result<ClaimRetryOutcome, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        Ok(claim_retry_in_map(
            &mut map,
            request_id,
            model_override,
            now_ms(),
        ))
    }

    fn finish_interrupted_retry(
        &self,
        request_id: &str,
        succeeded: bool,
        output: Option<&str>,
    ) -> Result<bool, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        Ok(finish_retry_in_map(
            &mut map,
            request_id,
            succeeded,
            output,
            self.cfg.max_prompt_bytes,
            now_ms(),
        )
        .is_some())
    }

    fn reset_all(&self) -> Result<usize, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let n = map.len();
        map.clear();
        Ok(n)
    }

    fn backend_name(&self) -> &'static str {
        "memory"
    }
}
