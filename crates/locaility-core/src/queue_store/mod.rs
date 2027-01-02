// crates/locaility-core/src/queue_store/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Crash-durable queued and in-flight prompt store (issue #45).
//!
//! Default backend: isolated SQLite WAL database (`<state_dir>/queue.db`, mode
//! `0600`) separate from `locaility.db`. Optional backend: BSD-3-Clause Valkey
//! (`valkey://` or `valkeys://` with auth token read from an environment
//! variable, never plaintext in config). Set `gateway.persist_queued_prompts`
//! to `false` for strict memory-only operation.

pub mod completion;
mod config;
mod guard;
mod memory;
pub mod sqlite;
pub mod valkey;

pub use completion::{
    BulkDismissResult, BulkDismissTarget, ClaimRetryOutcome, CompletionMatchMeta,
    DismissSingleOutcome,
};
pub(crate) use config::validate_url;
pub use config::{QueueBackendKind, QueueStoreConfig, QueueStoreError};
pub use guard::QueueGuard;
use memory::MemoryBackend;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;

pub const DEFAULT_KEY_PREFIX: &str = "locaility:queue:";
pub const DEFAULT_INTERRUPTED_TTL_S: u64 = 86_400;
pub const DEFAULT_MAX_ENTRIES: usize = 256;
pub const DEFAULT_MAX_PROMPT_BYTES: usize = 131_072;
pub const PREVIEW_MAX_BYTES: usize = 400;
pub const DB_FILENAME: &str = "queue.db";
const BROADCAST_CAP: usize = 256;

tokio::task_local! {
    /// Scoped exclusively around in-process dashboard-forced retries so
    /// `enqueue_guarded` attaches as a non-mutating `forced_observer` and
    /// external TCP requests can never steal or spoof forced-retry claims.
    pub static FORCED_RETRY_CLAIM_ID: String;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptStatus {
    Queued,
    Running,
    Interrupted,
    InterruptedRetrying,
    InterruptedComplete,
}

impl PromptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Interrupted => "interrupted",
            Self::InterruptedRetrying => "interrupted_retrying",
            Self::InterruptedComplete => "interrupted_complete",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "interrupted" => Self::Interrupted,
            "interrupted_retrying" => Self::InterruptedRetrying,
            "interrupted_complete" => Self::InterruptedComplete,
            _ => Self::Queued,
        }
    }

    pub fn is_interrupted_family(self) -> bool {
        matches!(
            self,
            Self::Interrupted | Self::InterruptedRetrying | Self::InterruptedComplete
        )
    }

    pub fn retry_state_label(self) -> Option<&'static str> {
        match self {
            Self::Interrupted => Some("incomplete"),
            Self::InterruptedRetrying => Some("retrying"),
            Self::InterruptedComplete => Some("complete"),
            Self::Queued | Self::Running => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueuedPromptRecord {
    pub request_id: String,
    pub model: String,
    pub endpoint: String,
    pub agent: String,
    pub task_id: Option<String>,
    pub step: Option<i64>,
    pub steps_declared: Option<i64>,
    pub prompt_preview: String,
    pub prompt_full: String,
    pub status: PromptStatus,
    pub enqueued_at_ms: i64,
    pub updated_at_ms: i64,
    pub slot: Option<String>,
    pub node: Option<String>,
    #[serde(default)]
    pub prompt_uuid: String,
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default)]
    pub replay_body: Option<String>,
    #[serde(default)]
    pub retry_output: Option<String>,
}

impl QueuedPromptRecord {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        request_id: String,
        model: String,
        endpoint: String,
        agent: String,
        task_id: Option<String>,
        step: Option<i64>,
        steps_declared: Option<i64>,
        prompt_preview: String,
        prompt_full: String,
    ) -> Self {
        let now = now_ms();
        let prompt_uuid = completion::derive_prompt_uuid(
            None,
            &agent,
            &endpoint,
            task_id.as_deref(),
            step,
            &prompt_full,
            &prompt_preview,
        );
        Self {
            request_id,
            model,
            endpoint,
            agent,
            task_id,
            step,
            steps_declared,
            prompt_preview,
            prompt_full,
            status: PromptStatus::Queued,
            enqueued_at_ms: now,
            updated_at_ms: now,
            slot: None,
            node: None,
            prompt_uuid,
            retry_count: 0,
            replay_body: None,
            retry_output: None,
        }
    }

    pub fn bounded(&self, max_prompt_bytes: usize) -> Self {
        let mut out = self.clone();
        completion::ensure_record_uuid(&mut out);
        out.prompt_preview = truncate_utf8(&out.prompt_preview, PREVIEW_MAX_BYTES);
        out.prompt_full = truncate_utf8(&out.prompt_full, max_prompt_bytes);
        // Never slice JSON mid-payload: oversized bodies fall back to transcript reconstruction.
        out.replay_body = out
            .replay_body
            .filter(|b| !b.is_empty() && b.len() <= max_prompt_bytes);
        out.retry_output = out
            .retry_output
            .map(|b| truncate_utf8(&b, max_prompt_bytes))
            .filter(|b| !b.is_empty());
        out
    }

    /// Dashboard/API JSON representation including computed wait_ms and queue position.
    pub fn to_api_json(&self, position: Option<usize>, now: i64) -> Value {
        let wait_ms = now.saturating_sub(self.enqueued_at_ms).max(0);
        let api_status = if self.status.is_interrupted_family() {
            "interrupted"
        } else {
            self.status.as_str()
        };
        let uuid = if crate::slot_identity::is_valid_uuid(&self.prompt_uuid) {
            self.prompt_uuid.clone()
        } else {
            completion::derive_prompt_uuid(
                None,
                &self.agent,
                &self.endpoint,
                self.task_id.as_deref(),
                self.step,
                &self.prompt_full,
                &self.prompt_preview,
            )
        };
        let replayable =
            completion::is_endpoint_replayable(&self.endpoint, self.replay_body.is_some());
        let mut obj = serde_json::Map::new();
        obj.insert("request_id".into(), json!(self.request_id));
        obj.insert("prompt_uuid".into(), json!(uuid));
        obj.insert("retry_count".into(), json!(self.retry_count));
        obj.insert("replayable".into(), json!(replayable));
        obj.insert("model".into(), json!(self.model));
        obj.insert("endpoint".into(), json!(self.endpoint));
        obj.insert("agent".into(), json!(self.agent));
        obj.insert("task".into(), json!(self.task_id));
        obj.insert("step".into(), json!(self.step));
        obj.insert("steps_declared".into(), json!(self.steps_declared));
        obj.insert("prompt_preview".into(), json!(self.prompt_preview));
        obj.insert("prompt".into(), json!(self.prompt_full));
        obj.insert("status".into(), json!(api_status));
        obj.insert("enqueued_at_ms".into(), json!(self.enqueued_at_ms));
        obj.insert("updated_at_ms".into(), json!(self.updated_at_ms));
        obj.insert("wait_ms".into(), json!(wait_ms));
        obj.insert("slot".into(), json!(self.slot));
        obj.insert("node".into(), json!(self.node));
        if let Some(state_label) = self.status.retry_state_label() {
            obj.insert("retry_state".into(), json!(state_label));
            obj.insert(
                "retrying".into(),
                json!(self.status == PromptStatus::InterruptedRetrying),
            );
            obj.insert(
                "completed".into(),
                json!(self.status == PromptStatus::InterruptedComplete),
            );
            obj.insert("retry_output".into(), json!(self.retry_output));
        }
        if let Some(pos) = position {
            obj.insert("position".into(), json!(pos));
        }
        Value::Object(obj)
    }
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub trait QueueStoreBackend: Send + Sync {
    fn enqueue_or_attach_retry(
        &self,
        record: &QueuedPromptRecord,
    ) -> Result<(String, bool), QueueStoreError>;
    fn mark_running(
        &self,
        request_id: &str,
        slot: &str,
        node: &str,
        preserve_retrying: bool,
    ) -> Result<(), QueueStoreError>;
    fn remove(&self, request_id: &str) -> Result<bool, QueueStoreError>;
    fn list_upcoming(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError>;
    fn list_interrupted(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError>;
    fn recover_interrupted(&self) -> Result<usize, QueueStoreError>;
    fn dismiss_interrupted_checked(
        &self,
        request_id: &str,
    ) -> Result<DismissSingleOutcome, QueueStoreError>;
    fn dismiss_interrupted_batch(
        &self,
        target: &BulkDismissTarget,
    ) -> Result<BulkDismissResult, QueueStoreError>;
    fn mark_interrupted_complete(
        &self,
        request_ids: &[String],
        output: Option<&str>,
    ) -> Result<usize, QueueStoreError>;
    fn claim_for_forced_retry(
        &self,
        request_id: &str,
        model_override: Option<&str>,
    ) -> Result<ClaimRetryOutcome, QueueStoreError>;
    fn finish_interrupted_retry(
        &self,
        request_id: &str,
        succeeded: bool,
        output: Option<&str>,
    ) -> Result<bool, QueueStoreError>;
    fn compact(&self) -> Result<(), QueueStoreError> {
        Ok(())
    }
    fn reset_all(&self) -> Result<usize, QueueStoreError>;
    fn backup_sqlite_to(&self, dest: &Path) -> Result<bool, QueueStoreError> {
        let _ = dest;
        Ok(false)
    }
    fn backend_name(&self) -> &'static str;
}

pub struct QueueStore {
    backend: Arc<dyn QueueStoreBackend>,
    tx: broadcast::Sender<()>,
    cfg: QueueStoreConfig,
    urgencies: Mutex<HashMap<String, String>>,
}

impl QueueStore {
    pub fn with_backend(backend: Arc<dyn QueueStoreBackend>, cfg: QueueStoreConfig) -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAP);
        Self {
            backend,
            tx,
            cfg,
            urgencies: Mutex::new(HashMap::new()),
        }
    }

    pub fn in_memory() -> Self {
        let cfg = QueueStoreConfig {
            persist_queued_prompts: false,
            backend: QueueBackendKind::Memory,
            ..QueueStoreConfig::default()
        };
        Self::with_backend(Arc::new(MemoryBackend::new(cfg.clone())), cfg)
    }

    /// Open the configured backend and run startup crash recovery.
    pub fn open(cfg: &QueueStoreConfig, state_dir: &Path) -> Result<Self, QueueStoreError> {
        let backend: Arc<dyn QueueStoreBackend> = if !cfg.persist_queued_prompts {
            Arc::new(MemoryBackend::new(cfg.clone()))
        } else {
            match cfg.backend {
                QueueBackendKind::Sqlite => {
                    Arc::new(sqlite::SqliteQueueStore::open(state_dir, cfg)?)
                }
                QueueBackendKind::Valkey => Arc::new(valkey::ValkeyQueueStore::new(cfg.clone())?),
                QueueBackendKind::Memory => Arc::new(MemoryBackend::new(cfg.clone())),
            }
        };
        let store = Self::with_backend(backend, cfg.clone());
        let _ = store.backend.recover_interrupted();
        Ok(store)
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.backend_name()
    }

    pub fn persist_enabled(&self) -> bool {
        self.cfg.persist_queued_prompts
    }

    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.tx.subscribe()
    }

    fn notify(&self) {
        let _ = self.tx.send(());
    }

    /// Record a queued prompt (or attach in-place to an existing interrupted
    /// record with the same zero-token `prompt_uuid`) and return an RAII guard.
    pub fn enqueue_guarded(self: &Arc<Self>, mut record: QueuedPromptRecord) -> QueueGuard {
        completion::ensure_record_uuid(&mut record);
        let prompt_uuid = record.prompt_uuid.clone();
        if let Ok(claimed_id) = FORCED_RETRY_CLAIM_ID.try_with(|id| id.clone()) {
            return QueueGuard::forced_observer(Arc::clone(self), claimed_id, prompt_uuid);
        }
        let match_meta = CompletionMatchMeta::from_record(&record);
        match self.backend.enqueue_or_attach_retry(&record) {
            Ok((effective_id, attached_retry)) => {
                self.notify();
                QueueGuard::standard_or_attached(
                    Arc::clone(self),
                    effective_id,
                    prompt_uuid,
                    attached_retry,
                    match_meta,
                )
            }
            Err(err) => {
                eprintln!("locaility: queue_store enqueue failed: {err}");
                QueueGuard::inactive(Arc::clone(self), prompt_uuid)
            }
        }
    }

    pub fn mark_running(&self, request_id: &str, slot: &str, node: &str, preserve_retrying: bool) {
        if let Err(err) = self
            .backend
            .mark_running(request_id, slot, node, preserve_retrying)
        {
            eprintln!("locaility: queue_store mark_running failed: {err}");
            return;
        }
        self.notify();
    }

    pub fn record_request_urgency(&self, request_id: &str, urgency: &str) {
        if request_id.is_empty() || urgency.trim().is_empty() {
            return;
        }
        let mut map = self.urgencies.lock().unwrap_or_else(|e| e.into_inner());
        let cap = self.cfg.max_entries.saturating_mul(4).max(64);
        if map.len() >= cap && !map.contains_key(request_id) {
            if let Some(first_key) = map.keys().next().cloned() {
                map.remove(&first_key);
            }
        }
        map.insert(request_id.to_string(), urgency.trim().to_string());
    }

    pub fn remove(&self, request_id: &str) -> bool {
        self.urgencies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(request_id);
        match self.backend.remove(request_id) {
            Ok(removed) => {
                if removed {
                    self.notify();
                }
                removed
            }
            Err(err) => {
                eprintln!("locaility: queue_store remove failed: {err}");
                false
            }
        }
    }

    pub fn dismiss_interrupted_checked(
        &self,
        request_id: &str,
    ) -> Result<DismissSingleOutcome, QueueStoreError> {
        let out = self.backend.dismiss_interrupted_checked(request_id)?;
        if out == DismissSingleOutcome::Dismissed {
            self.urgencies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(request_id);
            self.notify();
        }
        Ok(out)
    }

    pub fn dismiss_interrupted(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        Ok(self.dismiss_interrupted_checked(request_id)? == DismissSingleOutcome::Dismissed)
    }

    pub fn dismiss_interrupted_batch(
        &self,
        target: &BulkDismissTarget,
    ) -> Result<BulkDismissResult, QueueStoreError> {
        let res = self.backend.dismiss_interrupted_batch(target)?;
        if !res.dismissed_ids.is_empty() {
            {
                let mut urg = self.urgencies.lock().unwrap_or_else(|e| e.into_inner());
                for id in &res.dismissed_ids {
                    urg.remove(id);
                }
            }
            self.notify();
        }
        Ok(res)
    }

    pub fn claim_for_forced_retry(
        &self,
        request_id: &str,
    ) -> Result<ClaimRetryOutcome, QueueStoreError> {
        self.claim_for_forced_retry_with_model(request_id, None)
    }

    pub fn claim_for_forced_retry_with_model(
        &self,
        request_id: &str,
        model_override: Option<&str>,
    ) -> Result<ClaimRetryOutcome, QueueStoreError> {
        let out = self
            .backend
            .claim_for_forced_retry(request_id, model_override)?;
        if matches!(out, ClaimRetryOutcome::Claimed(_)) {
            self.notify();
        }
        Ok(out)
    }

    pub fn finish_interrupted_retry(
        &self,
        request_id: &str,
        succeeded: bool,
        output: Option<&str>,
    ) -> Result<bool, QueueStoreError> {
        let changed = self
            .backend
            .finish_interrupted_retry(request_id, succeeded, output)?;
        if changed {
            self.notify();
        }
        Ok(changed)
    }

    pub fn mark_completed_by_meta(
        &self,
        meta: &CompletionMatchMeta,
        output: Option<&str>,
    ) -> usize {
        let now = now_ms();
        let ids: Vec<String> = self
            .list_interrupted()
            .into_iter()
            .filter(|r| completion::record_matches_completion(r, meta, now))
            .map(|r| r.request_id)
            .collect();
        self.mark_interrupted_completed_ids_with_output(&ids, output)
    }

    pub fn mark_interrupted_task_complete(&self, task_id: &str) -> usize {
        let needle = task_id.trim();
        if needle.is_empty() {
            return 0;
        }
        let ids: Vec<String> = self
            .list_interrupted()
            .into_iter()
            .filter(|r| {
                r.status == PromptStatus::Interrupted
                    && r.task_id.as_deref().map(str::trim) == Some(needle)
            })
            .map(|r| r.request_id)
            .collect();
        self.mark_interrupted_completed_ids(&ids)
    }

    pub fn mark_interrupted_task_prefix_complete(&self, task_or_batch: &str) -> usize {
        let needle = task_or_batch.trim();
        if needle.is_empty() {
            return 0;
        }
        let prefix = format!("{needle}:");
        let ids: Vec<String> = self
            .list_interrupted()
            .into_iter()
            .filter(|r| {
                r.status == PromptStatus::Interrupted
                    && r.task_id
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|t| t == needle || t.starts_with(&prefix))
            })
            .map(|r| r.request_id)
            .collect();
        self.mark_interrupted_completed_ids(&ids)
    }

    pub fn unresolved_interrupted_tasks(&self) -> Vec<(String, String, i64)> {
        self.list_interrupted()
            .into_iter()
            .filter_map(|r| {
                if r.status != PromptStatus::Interrupted {
                    return None;
                }
                let t = r.task_id?.trim().to_string();
                if t.is_empty() {
                    return None;
                }
                Some((r.request_id, t, r.enqueued_at_ms))
            })
            .collect()
    }

    pub fn mark_interrupted_completed_ids(&self, request_ids: &[String]) -> usize {
        self.mark_interrupted_completed_ids_with_output(request_ids, None)
    }

    fn mark_interrupted_completed_ids_with_output(
        &self,
        request_ids: &[String],
        output: Option<&str>,
    ) -> usize {
        if request_ids.is_empty() {
            return 0;
        }
        match self.backend.mark_interrupted_complete(request_ids, output) {
            Ok(n) => {
                if n > 0 {
                    self.notify();
                }
                n
            }
            Err(err) => {
                eprintln!("locaility: queue_store mark_interrupted_complete failed: {err}");
                0
            }
        }
    }

    pub fn list_upcoming(&self) -> Vec<QueuedPromptRecord> {
        self.backend.list_upcoming().unwrap_or_default()
    }

    pub fn list_interrupted(&self) -> Vec<QueuedPromptRecord> {
        self.backend.list_interrupted().unwrap_or_default()
    }

    pub fn recover_interrupted(&self) -> Result<usize, QueueStoreError> {
        let n = self.backend.recover_interrupted()?;
        if n > 0 {
            self.notify();
        }
        Ok(n)
    }

    pub fn compact(&self) -> Result<(), QueueStoreError> {
        self.backend.compact()
    }

    pub fn reset_all(&self) -> Result<usize, QueueStoreError> {
        self.urgencies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let n = self.backend.reset_all()?;
        self.notify();
        Ok(n)
    }

    pub fn backup_sqlite_to(&self, dest: &Path) -> Result<bool, QueueStoreError> {
        self.backend.backup_sqlite_to(dest)
    }

    /// Snapshot upcoming and interrupted records formatted for GET /admin/live and /dashboard/ws.
    pub fn snapshot_json(&self) -> (Vec<Value>, Vec<Value>) {
        let now = now_ms();
        let urg_map = self
            .urgencies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let attach_urg = |mut val: Value, req_id: &str| -> Value {
            if let (Some(u), Some(obj)) = (urg_map.get(req_id), val.as_object_mut()) {
                obj.insert("urgency".into(), json!(u));
            }
            val
        };
        let upcoming = self
            .list_upcoming()
            .into_iter()
            .enumerate()
            .map(|(i, rec)| {
                let id = rec.request_id.clone();
                attach_urg(rec.to_api_json(Some(i + 1), now), &id)
            })
            .collect();
        let interrupted = self
            .list_interrupted()
            .into_iter()
            .map(|rec| {
                let id = rec.request_id.clone();
                attach_urg(rec.to_api_json(None, now), &id)
            })
            .collect();
        (upcoming, interrupted)
    }
}

/// RAII cleanup guard for a tracked prompt in `QueueStore`.
/// Transitions `queued -> running` via `mark_running`, and deletes the row
/// automatically when dropped (on completion, error, timeout, disconnect, or cancel).
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_ttl_override;
