// gateway/src/queue_store/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Crash-durable queued and in-flight prompt store (issue #45).
//!
//! Default backend: isolated SQLite WAL database (`<state_dir>/queue.db`, mode
//! `0600`) separate from `locaility.db`. Optional backend: BSD-3-Clause Valkey
//! (`valkey://` or `valkeys://` with auth token read from an environment
//! variable, never plaintext in config). Set `gateway.persist_queued_prompts`
//! to `false` for strict memory-only operation.

pub mod sqlite;
pub mod valkey;

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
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

#[derive(Debug)]
pub enum QueueStoreError {
    Config(String),
    Io(std::io::Error),
    Sql(rusqlite::Error),
    Json(serde_json::Error),
    Backend(String),
}

impl fmt::Display for QueueStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(m) => write!(f, "queue store config: {m}"),
            Self::Io(e) => write!(f, "queue store io: {e}"),
            Self::Sql(e) => write!(f, "queue store sqlite: {e}"),
            Self::Json(e) => write!(f, "queue store json: {e}"),
            Self::Backend(m) => write!(f, "queue store backend: {m}"),
        }
    }
}

impl std::error::Error for QueueStoreError {}

impl From<std::io::Error> for QueueStoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rusqlite::Error> for QueueStoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sql(e)
    }
}

impl From<serde_json::Error> for QueueStoreError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueBackendKind {
    Sqlite,
    Valkey,
    Memory,
}

#[derive(Clone, Debug)]
pub struct QueueStoreConfig {
    pub persist_queued_prompts: bool,
    pub backend: QueueBackendKind,
    pub url: Option<String>,
    pub auth_token_env: Option<String>,
    pub key_prefix: String,
    pub interrupted_ttl_s: u64,
    pub max_entries: usize,
    pub max_prompt_bytes: usize,
    pub ca_cert: Option<PathBuf>,
}

impl Default for QueueStoreConfig {
    fn default() -> Self {
        Self {
            persist_queued_prompts: true,
            backend: QueueBackendKind::Sqlite,
            url: None,
            auth_token_env: None,
            key_prefix: DEFAULT_KEY_PREFIX.to_string(),
            interrupted_ttl_s: DEFAULT_INTERRUPTED_TTL_S,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_prompt_bytes: DEFAULT_MAX_PROMPT_BYTES,
            ca_cert: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct RawQueueStore {
    backend: String,
    url: Option<String>,
    auth_token_env: Option<String>,
    key_prefix: String,
    interrupted_ttl_s: u64,
    max_entries: usize,
    max_prompt_bytes: usize,
    ca_cert: Option<String>,
}

impl Default for RawQueueStore {
    fn default() -> Self {
        Self {
            backend: "sqlite".to_string(),
            url: None,
            auth_token_env: None,
            key_prefix: DEFAULT_KEY_PREFIX.to_string(),
            interrupted_ttl_s: DEFAULT_INTERRUPTED_TTL_S,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_prompt_bytes: DEFAULT_MAX_PROMPT_BYTES,
            ca_cert: None,
        }
    }
}

impl QueueStoreConfig {
    /// Load `gateway.persist_queued_prompts` and `queue_store` from a config file.
    /// Missing files fall back to defaults.
    pub fn from_file(path: &Path) -> Result<Self, QueueStoreError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)?;
        let root: Value = serde_json::from_str(&text)?;
        Self::from_value(&root)
    }

    pub fn from_value(root: &Value) -> Result<Self, QueueStoreError> {
        let persist = root
            .get("gateway")
            .and_then(|g| g.get("persist_queued_prompts"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let raw: RawQueueStore = match root.get("queue_store") {
            Some(v) if !v.is_null() => serde_json::from_value(v.clone())?,
            _ => RawQueueStore::default(),
        };
        if raw.max_entries == 0 || raw.max_prompt_bytes < 160 {
            return Err(QueueStoreError::Config(
                "queue_store.max_entries must be > 0 and max_prompt_bytes >= 160".into(),
            ));
        }
        let mut backend = match raw.backend.trim().to_ascii_lowercase().as_str() {
            "" | "sqlite" => QueueBackendKind::Sqlite,
            "valkey" | "redis" => QueueBackendKind::Valkey,
            "memory" => QueueBackendKind::Memory,
            other => {
                return Err(QueueStoreError::Config(format!(
                    "queue_store.backend must be sqlite, valkey, or memory; got '{other}'"
                )));
            }
        };
        let url = raw
            .url
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty());
        // Allow inferring Valkey when queue_store.url uses valkey:// or valkeys://.
        if let Some(ref u) = url {
            let lower = u.to_ascii_lowercase();
            if lower.starts_with("valkey://")
                || lower.starts_with("valkeys://")
                || lower.starts_with("redis://")
                || lower.starts_with("rediss://")
            {
                backend = QueueBackendKind::Valkey;
            }
            validate_url(backend, u)?;
        } else if backend == QueueBackendKind::Valkey {
            return Err(QueueStoreError::Config(
                "queue_store.url is required when queue_store.backend is valkey".into(),
            ));
        }
        let auth_token_env = raw
            .auth_token_env
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(ref env_name) = auth_token_env {
            if !env_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(QueueStoreError::Config(
                    "queue_store.auth_token_env must be a valid environment variable name".into(),
                ));
            }
        }
        let key_prefix = if raw.key_prefix.trim().is_empty() {
            DEFAULT_KEY_PREFIX.to_string()
        } else {
            raw.key_prefix
        };
        Ok(Self {
            persist_queued_prompts: persist,
            backend,
            url,
            auth_token_env,
            key_prefix,
            interrupted_ttl_s: raw.interrupted_ttl_s,
            max_entries: raw.max_entries,
            max_prompt_bytes: raw.max_prompt_bytes,
            ca_cert: raw
                .ca_cert
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
        })
    }
}

pub(crate) fn validate_url(backend: QueueBackendKind, url: &str) -> Result<(), QueueStoreError> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(QueueStoreError::Config(
            "queue_store.url must include a scheme (e.g. valkey:// or valkeys://)".into(),
        ));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err(QueueStoreError::Config(
            "queue_store.url must not embed credentials; configure queue_store.auth_token_env"
                .into(),
        ));
    }
    match backend {
        QueueBackendKind::Valkey => match scheme.to_ascii_lowercase().as_str() {
            "valkey" | "valkeys" | "redis" | "rediss" => Ok(()),
            other => Err(QueueStoreError::Config(format!(
                "unsupported valkey URL scheme '{other}'"
            ))),
        },
        QueueBackendKind::Sqlite | QueueBackendKind::Memory => Err(QueueStoreError::Config(
            "queue_store.url is only valid when using the valkey backend".into(),
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptStatus {
    Queued,
    Running,
    Interrupted,
}

impl PromptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "interrupted" => Self::Interrupted,
            _ => Self::Queued,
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
        }
    }

    pub fn bounded(&self, max_prompt_bytes: usize) -> Self {
        let mut out = self.clone();
        out.prompt_preview = truncate_utf8(&out.prompt_preview, PREVIEW_MAX_BYTES);
        out.prompt_full = truncate_utf8(&out.prompt_full, max_prompt_bytes);
        out
    }

    /// Dashboard/API JSON representation including computed wait_ms and queue position.
    pub fn to_api_json(&self, position: Option<usize>, now: i64) -> Value {
        let wait_ms = now.saturating_sub(self.enqueued_at_ms).max(0);
        let mut obj = serde_json::Map::new();
        obj.insert("request_id".into(), json!(self.request_id));
        obj.insert("model".into(), json!(self.model));
        obj.insert("endpoint".into(), json!(self.endpoint));
        obj.insert("agent".into(), json!(self.agent));
        obj.insert("task".into(), json!(self.task_id));
        obj.insert("step".into(), json!(self.step));
        obj.insert("steps_declared".into(), json!(self.steps_declared));
        obj.insert("prompt_preview".into(), json!(self.prompt_preview));
        obj.insert("prompt".into(), json!(self.prompt_full));
        obj.insert("status".into(), json!(self.status.as_str()));
        obj.insert("enqueued_at_ms".into(), json!(self.enqueued_at_ms));
        obj.insert("updated_at_ms".into(), json!(self.updated_at_ms));
        obj.insert("wait_ms".into(), json!(wait_ms));
        obj.insert("slot".into(), json!(self.slot));
        obj.insert("node".into(), json!(self.node));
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
    fn enqueue(&self, record: &QueuedPromptRecord) -> Result<(), QueueStoreError>;
    fn mark_running(&self, request_id: &str, slot: &str, node: &str)
        -> Result<(), QueueStoreError>;
    fn remove(&self, request_id: &str) -> Result<bool, QueueStoreError>;
    fn list_upcoming(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError>;
    fn list_interrupted(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError>;
    fn recover_interrupted(&self) -> Result<usize, QueueStoreError>;
    fn dismiss_interrupted(&self, request_id: &str) -> Result<bool, QueueStoreError>;
    fn backend_name(&self) -> &'static str;
}

pub struct QueueStore {
    backend: Arc<dyn QueueStoreBackend>,
    tx: broadcast::Sender<()>,
    cfg: QueueStoreConfig,
}

impl QueueStore {
    pub fn with_backend(backend: Arc<dyn QueueStoreBackend>, cfg: QueueStoreConfig) -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAP);
        Self { backend, tx, cfg }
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

    /// Record a queued prompt and return an RAII guard that removes it on drop.
    pub fn enqueue_guarded(self: &Arc<Self>, record: QueuedPromptRecord) -> QueueGuard {
        if let Err(err) = self.backend.enqueue(&record) {
            eprintln!("locaility: queue_store enqueue failed: {err}");
            return QueueGuard::inactive(Arc::clone(self));
        }
        self.notify();
        QueueGuard {
            store: Arc::clone(self),
            request_id: record.request_id,
            active: true,
        }
    }

    pub fn mark_running(&self, request_id: &str, slot: &str, node: &str) {
        if let Err(err) = self.backend.mark_running(request_id, slot, node) {
            eprintln!("locaility: queue_store mark_running failed: {err}");
            return;
        }
        self.notify();
    }

    pub fn remove(&self, request_id: &str) -> bool {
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

    pub fn dismiss_interrupted(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        let removed = self.backend.dismiss_interrupted(request_id)?;
        if removed {
            self.notify();
        }
        Ok(removed)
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

    /// Snapshot upcoming and interrupted records formatted for GET /admin/live and /dashboard/ws.
    pub fn snapshot_json(&self) -> (Vec<Value>, Vec<Value>) {
        let now = now_ms();
        let upcoming = self
            .list_upcoming()
            .into_iter()
            .enumerate()
            .map(|(i, rec)| rec.to_api_json(Some(i + 1), now))
            .collect();
        let interrupted = self
            .list_interrupted()
            .into_iter()
            .map(|rec| rec.to_api_json(None, now))
            .collect();
        (upcoming, interrupted)
    }
}

/// RAII cleanup guard for a tracked prompt in `QueueStore`.
/// Transitions `queued -> running` via `mark_running`, and deletes the row
/// automatically when dropped (on completion, error, timeout, disconnect, or cancel).
pub struct QueueGuard {
    store: Arc<QueueStore>,
    request_id: String,
    active: bool,
}

impl QueueGuard {
    fn inactive(store: Arc<QueueStore>) -> Self {
        Self {
            store,
            request_id: String::new(),
            active: false,
        }
    }

    pub fn mark_running(&self, slot: &str, node: &str) {
        if self.active && !self.request_id.is_empty() {
            self.store.mark_running(&self.request_id, slot, node);
        }
    }

    pub fn finish(&mut self) {
        if self.active && !self.request_id.is_empty() {
            self.active = false;
            self.store.remove(&self.request_id);
        }
    }

    /// Disarm without removing the row (used in crash-recovery tests to simulate
    /// abrupt process termination).
    #[cfg(test)]
    pub fn leak_for_crash_test(mut self) {
        self.active = false;
    }
}

impl Drop for QueueGuard {
    fn drop(&mut self) {
        if self.active && !self.request_id.is_empty() {
            self.active = false;
            self.store.remove(&self.request_id);
        }
    }
}

struct MemoryBackend {
    cfg: QueueStoreConfig,
    entries: Mutex<HashMap<String, QueuedPromptRecord>>,
}

impl MemoryBackend {
    fn new(cfg: QueueStoreConfig) -> Self {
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

    fn backend_name(&self) -> &'static str {
        "memory"
    }
}

#[cfg(test)]
mod tests;
