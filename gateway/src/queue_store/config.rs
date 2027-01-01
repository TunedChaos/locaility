// gateway/src/queue_store/config.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Configuration and error types for `QueueStore` (`queue.db`, Valkey, or memory).

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use super::{
    DEFAULT_INTERRUPTED_TTL_S, DEFAULT_KEY_PREFIX, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_PROMPT_BYTES,
};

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
