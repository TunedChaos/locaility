// gateway/src/control/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Control plane lock classifier and staged-for-idle mutation coordinator.

pub mod locks;
pub mod staged;

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

#[allow(unused_imports)]
pub use locks::{
    classify_config_path, compute_locks, matching_locks, ExecutionLock, LockScope, MutabilityTier,
};
use staged::StagedItem;
pub use staged::{apply_staged_action, AppliedRecord, StagedAction, StagedItemSummary};

use crate::clock;
use crate::events::{CONTROL_STAGED, CONTROL_STAGED_APPLIED, CONTROL_STAGED_FAILED};
use crate::state::AppState;

const RECENT_OUTCOMES_CAP: usize = 16;
const IDLE_WORKER_INTERVAL: Duration = Duration::from_secs(1);

struct ControlInner {
    next_seq: u64,
    pending: VecDeque<StagedItem>,
    recent_outcomes: VecDeque<AppliedRecord>,
    restart_required: bool,
}

/// Coordinates staged-for-idle mutations and recent apply outcomes.
///
/// Lock hierarchy: `drain_lock` (async, serializes drain passes) -> `inner`
/// (sync `std::sync::Mutex`, never held across `.await` or event emission).
pub struct ControlCoordinator {
    inner: Mutex<ControlInner>,
    drain_lock: tokio::sync::Mutex<()>,
}

impl ControlCoordinator {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ControlInner {
                next_seq: 1,
                pending: VecDeque::new(),
                recent_outcomes: VecDeque::new(),
                restart_required: false,
            }),
            drain_lock: tokio::sync::Mutex::new(()),
        })
    }

    // TODO(task-3): wired into /admin/control/* staging endpoints.
    #[allow(dead_code)]
    pub fn enqueue(
        &self,
        state: &AppState,
        summary: String,
        scopes: Vec<LockScope>,
        restart_needed: bool,
        action: StagedAction,
    ) -> StagedItemSummary {
        let item_summary = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let seq = inner.next_seq;
            inner.next_seq = inner.next_seq.saturating_add(1);
            let item_summary = StagedItemSummary {
                id: format!("stg-{seq}"),
                created_at: clock::utc_now_iso(),
                kind: action.kind_str().to_string(),
                summary,
                scopes,
                restart_needed,
            };
            inner.pending.push_back(StagedItem {
                summary: item_summary.clone(),
                action,
            });
            item_summary
        };
        state.events.emit(
            CONTROL_STAGED,
            json!({
                "op": "enqueued",
                "id": item_summary.id,
                "kind": item_summary.kind,
                "summary": item_summary.summary,
                "restart_needed": item_summary.restart_needed,
            }),
        );
        item_summary
    }

    // TODO(task-3): wired into DELETE /admin/control/staged/{id}.
    #[allow(dead_code)]
    pub fn cancel(&self, state: &AppState, id: &str) -> bool {
        let removed = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match inner.pending.iter().position(|item| item.summary.id == id) {
                Some(idx) => {
                    inner.pending.remove(idx);
                    true
                }
                None => false,
            }
        };
        if removed {
            state.events.emit(
                CONTROL_STAGED,
                json!({
                    "op": "cancelled",
                    "id": id,
                }),
            );
        }
        removed
    }

    pub fn snapshot_staged(&self) -> Vec<StagedItemSummary> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .pending
            .iter()
            .map(|item| item.summary.clone())
            .collect()
    }

    pub fn recent_outcomes(&self) -> Vec<AppliedRecord> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.recent_outcomes.iter().cloned().collect()
    }

    pub fn restart_pending(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.restart_required
    }

    pub fn mark_restart_required(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.restart_required = true;
    }

    fn has_pending(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        !inner.pending.is_empty()
    }

    fn pop_next_unlocked(&self, locks: &[ExecutionLock]) -> Option<StagedItem> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = inner
            .pending
            .iter()
            .position(|item| matching_locks(&item.summary.scopes, locks).is_empty())?;
        inner.pending.remove(idx)
    }

    fn record_outcome(&self, record: AppliedRecord) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if record.ok && record.restart_needed {
            inner.restart_required = true;
        }
        inner.recent_outcomes.push_back(record);
        while inner.recent_outcomes.len() > RECENT_OUTCOMES_CAP {
            inner.recent_outcomes.pop_front();
        }
    }

    pub async fn drain_unlocked(&self, state: &AppState) -> usize {
        if !self.has_pending() {
            return 0;
        }
        let _drain_guard = self.drain_lock.lock().await;
        if !self.has_pending() {
            return 0;
        }

        let mut processed = 0usize;
        loop {
            let locks = compute_locks(state).await;
            let Some(item) = self.pop_next_unlocked(&locks) else {
                break;
            };
            processed += 1;
            let outcome = apply_staged_action(state, &item.action).await;
            let finished_at = clock::utc_now_iso();
            match outcome {
                Ok(reload_restart_needed) => {
                    let restart_needed = item.summary.restart_needed || reload_restart_needed;
                    if restart_needed {
                        self.mark_restart_required();
                    }
                    let rec = AppliedRecord {
                        id: item.summary.id,
                        finished_at,
                        summary: item.summary.summary,
                        ok: true,
                        restart_needed,
                        error: None,
                    };
                    self.record_outcome(rec.clone());
                    state.events.emit(
                        CONTROL_STAGED_APPLIED,
                        json!({
                            "id": rec.id,
                            "summary": rec.summary,
                            "restart_needed": rec.restart_needed,
                        }),
                    );
                }
                Err(err) => {
                    let rec = AppliedRecord {
                        id: item.summary.id,
                        finished_at,
                        summary: item.summary.summary,
                        ok: false,
                        restart_needed: item.summary.restart_needed,
                        error: Some(err),
                    };
                    self.record_outcome(rec.clone());
                    state.events.emit(
                        CONTROL_STAGED_FAILED,
                        json!({
                            "id": rec.id,
                            "summary": rec.summary,
                            "error": rec.error,
                        }),
                    );
                }
            }
        }
        processed
    }

    pub fn spawn_idle_worker(self: &Arc<Self>, state: AppState) -> tokio::task::JoinHandle<()> {
        let coord = Arc::clone(self);
        let mut rx = state.events.subscribe();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(IDLE_WORKER_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            tick.tick().await;
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        if coord.has_pending() {
                            let _ = coord.drain_unlocked(&state).await;
                        }
                    }
                    ev = rx.recv() => {
                        match ev {
                            Ok(event) => {
                                if event.event_type != CONTROL_STAGED_APPLIED
                                    && event.event_type != CONTROL_STAGED_FAILED
                                    && coord.has_pending()
                                {
                                    let _ = coord.drain_unlocked(&state).await;
                                }
                            }
                            Err(RecvError::Lagged(_)) => {
                                if coord.has_pending() {
                                    let _ = coord.drain_unlocked(&state).await;
                                }
                            }
                            Err(RecvError::Closed) => break,
                        }
                    }
                }
            }
        })
    }
}
