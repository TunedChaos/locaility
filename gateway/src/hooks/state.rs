// gateway/src/hooks/state.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Persistent per-session hook state (`<state-dir>/hook-state.json`) tracking
//! routing consultations, local passes, `cloud_bypass` recommendations, local
//! retry counts, and deduplicated fail-open / warn notices.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::kit;

const MAX_STORED_SESSIONS: usize = 32;
pub(super) const GLOBAL_PICK_TTL_SECS: u64 = 1800;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionState {
    #[serde(default)]
    pub pick_consulted: bool,
    #[serde(default)]
    pub local_pass_ran: bool,
    #[serde(default)]
    pub local_pass_kind: Option<String>,
    #[serde(default)]
    pub active_model: Option<String>,
    #[serde(default)]
    pub cloud_bypass: bool,
    #[serde(default)]
    pub local_exec_attempts: u32,
    #[serde(default)]
    pub warned_offline: bool,
    #[serde(default)]
    pub warned_rules: Vec<String>,
    #[serde(default)]
    pub dirty_code_files: Vec<String>,
    #[serde(default)]
    pub dirty_code_lines: usize,
    #[serde(default)]
    pub reminded_major_change: bool,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct HookStore {
    #[serde(default)]
    pub sessions: BTreeMap<String, SessionState>,
    #[serde(default)]
    pub last_global_pick_at: u64,
    #[serde(default)]
    pub last_global_cloud_bypass: bool,
}

pub(super) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn session_id_from(payload: &Value) -> String {
    payload
        .get("session_id")
        .or_else(|| payload.get("sessionId"))
        .or_else(|| payload.get("conversation_id"))
        .or_else(|| payload.get("conversationId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string()
}

pub(super) fn load_store(state_dir: &Path) -> HookStore {
    let path = state_dir.join("hook-state.json");
    fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<HookStore>(&s).ok())
        .unwrap_or_default()
}

pub(super) fn save_store(state_dir: &Path, store: &mut HookStore) {
    while store.sessions.len() > MAX_STORED_SESSIONS {
        let oldest = store
            .sessions
            .iter()
            .min_by_key(|(_, v)| v.updated_at)
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            store.sessions.remove(&k);
        } else {
            break;
        }
    }
    let _ = fs::create_dir_all(state_dir);
    let path = state_dir.join("hook-state.json");
    if let Ok(text) = serde_json::to_string_pretty(store) {
        let _ = kit::atomic_write(&path, text.as_bytes(), None);
    }
}

/// Record an MCP `locaility_pick` / `locaility_plan` consultation (and optional
/// `cloud_bypass: true` recommendation) directly in `hook-state.json` so hooks
/// honor routing consultations even when a client omits `PostToolUse` on MCP.
pub fn record_pick_consultation(state_dir: &Path, cloud_bypass: bool) {
    let mut store = load_store(state_dir);
    let now = now_unix();
    store.last_global_pick_at = now;
    store.last_global_cloud_bypass = cloud_bypass;
    for sess in store.sessions.values_mut() {
        sess.pick_consulted = true;
        if cloud_bypass {
            sess.cloud_bypass = true;
        }
        sess.updated_at = now;
    }
    save_store(state_dir, &mut store);
}
