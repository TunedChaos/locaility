// gateway/src/queue_store/memory.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! In-memory `QueueStoreBackend` implementation used when prompt persistence is disabled.

use std::collections::HashMap;
use std::sync::Mutex;

use super::{
    now_ms, PromptStatus, QueueStoreBackend, QueueStoreConfig, QueueStoreError, QueuedPromptRecord,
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
        if self.cfg.interrupted_ttl_s > 0 {
            let cutoff = now_ms().saturating_sub((self.cfg.interrupted_ttl_s * 1000) as i64);
            map.retain(|_, r| r.status != PromptStatus::Interrupted || r.updated_at_ms >= cutoff);
        }
        let queued_count = map
            .values()
            .filter(|r| r.status == PromptStatus::Queued)
            .count();
        if queued_count > self.cfg.max_entries {
            let mut queued: Vec<(i64, String)> = map
                .values()
                .filter(|r| r.status == PromptStatus::Queued)
                .map(|r| (r.enqueued_at_ms, r.request_id.clone()))
                .collect();
            queued.sort();
            let drop_n = queued_count - self.cfg.max_entries;
            for (_, id) in queued.into_iter().rev().take(drop_n) {
                map.remove(&id);
            }
        }
    }
}

impl QueueStoreBackend for MemoryBackend {
    fn enqueue(&self, record: &QueuedPromptRecord) -> Result<(), QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let rec = record.bounded(self.cfg.max_prompt_bytes);
        map.insert(rec.request_id.clone(), rec);
        self.prune_locked(&mut map);
        Ok(())
    }

    fn mark_running(
        &self,
        request_id: &str,
        slot: &str,
        node: &str,
    ) -> Result<(), QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = map.get_mut(request_id) {
            rec.status = PromptStatus::Running;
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
            .filter(|r| r.status == PromptStatus::Interrupted)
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
            if matches!(rec.status, PromptStatus::Queued | PromptStatus::Running) {
                rec.status = PromptStatus::Interrupted;
                rec.updated_at_ms = now;
                changed += 1;
            }
        }
        self.prune_locked(&mut map);
        Ok(changed)
    }

    fn dismiss_interrupted(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(request_id)
            .is_some_and(|r| r.status == PromptStatus::Interrupted)
        {
            map.remove(request_id);
            return Ok(true);
        }
        Ok(false)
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
