// crates/locaility-core/src/queue_store/guard.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! RAII cleanup and retry-lifecycle guard for `QueueStore` entries.

use std::sync::Arc;

use super::{CompletionMatchMeta, QueueStore};

/// RAII cleanup guard for a tracked prompt in `QueueStore`.
///
/// Modes:
/// - Standard queued request (`attached_retry = false`, `forced_observer = false`):
///   transitions `queued -> running`, removes row on completion/drop, and marks
///   matching interrupted rows complete on `finish_with_outcome(true, ...)`.
/// - Attached external retry (`attached_retry = true`): updates the existing
///   interrupted row in place (`InterruptedRetrying -> InterruptedComplete` on
///   success, or back to `Interrupted` on error/drop).
/// - Forced dashboard retry observer (`forced_observer = true`): updates live
///   `slot` and `node` on `mark_running`, leaving final outcome + `retry_output`
///   to `admin_queue_retry`'s `ForcedRetryFinalizer`.
pub struct QueueGuard {
    store: Arc<QueueStore>,
    request_id: String,
    prompt_uuid: String,
    attached_retry: bool,
    forced_observer: bool,
    match_meta: Option<CompletionMatchMeta>,
    active: bool,
}

impl QueueGuard {
    pub(super) fn inactive(store: Arc<QueueStore>, prompt_uuid: String) -> Self {
        Self {
            store,
            request_id: String::new(),
            prompt_uuid,
            attached_retry: false,
            forced_observer: false,
            match_meta: None,
            active: false,
        }
    }

    pub(super) fn standard_or_attached(
        store: Arc<QueueStore>,
        request_id: String,
        prompt_uuid: String,
        attached_retry: bool,
        match_meta: CompletionMatchMeta,
    ) -> Self {
        Self {
            store,
            request_id,
            prompt_uuid,
            attached_retry,
            forced_observer: false,
            match_meta: Some(match_meta),
            active: true,
        }
    }

    pub(super) fn forced_observer(
        store: Arc<QueueStore>,
        request_id: String,
        prompt_uuid: String,
    ) -> Self {
        Self {
            store,
            request_id,
            prompt_uuid,
            attached_retry: true,
            forced_observer: true,
            match_meta: None,
            active: true,
        }
    }

    pub fn prompt_uuid(&self) -> &str {
        &self.prompt_uuid
    }

    pub fn mark_running(&self, slot: &str, node: &str) {
        if self.active && !self.request_id.is_empty() {
            self.store
                .mark_running(&self.request_id, slot, node, self.attached_retry);
        }
    }

    pub fn finish(&mut self) {
        self.finish_with_outcome(false, None);
    }

    pub fn finish_with_outcome(&mut self, succeeded: bool, output: Option<&str>) {
        if !self.active || self.request_id.is_empty() {
            return;
        }
        self.active = false;
        if self.forced_observer {
            return;
        }
        if self.attached_retry {
            let _ = self
                .store
                .finish_interrupted_retry(&self.request_id, succeeded, output);
            if succeeded {
                if let Some(ref meta) = self.match_meta {
                    self.store.mark_completed_by_meta(meta, None);
                }
            }
        } else {
            if succeeded {
                if let Some(ref meta) = self.match_meta {
                    self.store.mark_completed_by_meta(meta, output);
                }
            }
            self.store.remove(&self.request_id);
        }
    }

    /// Disarm without removing the row (used in crash-recovery tests to simulate
    /// abrupt process termination).
    #[doc(hidden)]
    pub fn leak_for_crash_test(mut self) {
        self.active = false;
    }
}

impl Drop for QueueGuard {
    fn drop(&mut self) {
        if self.active && !self.request_id.is_empty() {
            self.active = false;
            if self.forced_observer {
                return;
            }
            if self.attached_retry {
                let _ = self
                    .store
                    .finish_interrupted_retry(&self.request_id, false, None);
            } else {
                self.store.remove(&self.request_id);
            }
        }
    }
}
