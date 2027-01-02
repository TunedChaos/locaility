// crates/locaility-domain/src/hooks/state.rs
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
const MAX_AUDITED_TREES: usize = 32;
pub(super) const GLOBAL_PICK_TTL_SECS: u64 = 1800;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditedTreeRecord {
    pub fingerprint: String,
    pub critic_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_model: Option<String>,
    pub recorded_at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedSubagentStep {
    pub model: String,
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub slot: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
}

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
    pub is_subagent: bool,
    #[serde(default)]
    pub local_run_ran: bool,
    #[serde(default)]
    pub subagent_stop_reminded: bool,
    #[serde(default)]
    pub incapable_defined_subagents: Vec<String>,
    #[serde(default)]
    pub planned_steps: Vec<PlannedSubagentStep>,
    #[serde(default)]
    pub spawned_subagent_seq: usize,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct HookStore {
    #[serde(default)]
    pub sessions: BTreeMap<String, SessionState>,
    #[serde(default)]
    pub audited_trees: BTreeMap<String, AuditedTreeRecord>,
    #[serde(default)]
    pub last_global_pick_at: u64,
    #[serde(default)]
    pub last_global_cloud_bypass: bool,
    #[serde(default)]
    pub last_global_pick_claimed_by: Option<String>,
    #[serde(default)]
    pub last_global_planned_steps: Vec<PlannedSubagentStep>,
}

pub(super) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn session_id_from(payload: &Value) -> String {
    let base = payload
        .get("session_id")
        .or_else(|| payload.get("sessionId"))
        .or_else(|| payload.get("conversation_id"))
        .or_else(|| payload.get("conversationId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    let sub = payload
        .get("agent_id")
        .or_else(|| payload.get("subagent_id"))
        .or_else(|| payload.get("agentId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match sub {
        Some(aid) => format!("{base}::agent:{aid}"),
        None => base.to_string(),
    }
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
    while store.audited_trees.len() > MAX_AUDITED_TREES {
        let oldest = store
            .audited_trees
            .iter()
            .min_by_key(|(_, v)| v.recorded_at)
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            store.audited_trees.remove(&k);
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

/// Extract ordered `(model, node, slot, role)` placement targets from a
/// serialized `locaility_pick` / `locaility_plan` / `/admin/plan` JSON payload.
pub fn extract_planned_steps(val: &Value) -> Vec<PlannedSubagentStep> {
    for arr_key in ["steps", "placements"] {
        if let Some(arr) = val.get(arr_key).and_then(Value::as_array) {
            let steps: Vec<PlannedSubagentStep> = arr
                .iter()
                .filter_map(|item| {
                    let model = item
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?
                        .to_string();
                    let node = item
                        .get("node")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let slot = item
                        .get("slot")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let role = item
                        .get("role")
                        .or_else(|| item.get("subtask"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    Some(PlannedSubagentStep {
                        model,
                        node,
                        slot,
                        role,
                    })
                })
                .collect();
            if !steps.is_empty() {
                return steps;
            }
        }
    }
    if let Some(model) = val
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return vec![PlannedSubagentStep {
            model: model.to_string(),
            node: val
                .get("node")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            slot: val
                .get("slot")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            role: None,
        }];
    }
    Vec::new()
}

/// Record an MCP `locaility_pick` / `locaility_plan` consultation alongside
/// optional planned multi-node step placements.
pub fn record_pick_plan(
    state_dir: &Path,
    cloud_bypass: bool,
    planned_steps: Vec<PlannedSubagentStep>,
) {
    let mut store = load_store(state_dir);
    let now = now_unix();
    store.last_global_pick_at = now;
    store.last_global_cloud_bypass = cloud_bypass;
    store.last_global_pick_claimed_by = None;
    store.last_global_planned_steps = planned_steps;
    save_store(state_dir, &mut store);
}

/// Record an MCP `locaility_pick` / `locaility_plan` consultation (and optional
/// `cloud_bypass: true` recommendation) directly in `hook-state.json` so hooks
/// honor routing consultations even when a client omits `PostToolUse` on MCP,
/// without leaking a free pass across distinct sessions or spawned subagents.
#[cfg(test)]
pub fn record_pick_consultation(state_dir: &Path, cloud_bypass: bool) {
    record_pick_plan(state_dir, cloud_bypass, Vec::new());
}

/// Bind an unclaimed recent MCP `record_pick_consultation` to the single active
/// non-subagent session `sid`, preventing spawned subagents or unrelated
/// sessions from inheriting the parent's routing check or `cloud_bypass`.
pub(super) fn claim_unclaimed_global_pick(
    store: &mut HookStore,
    sid: &str,
    is_subagent: bool,
    now: u64,
) -> (bool, bool, bool) {
    if is_subagent
        || store.last_global_pick_at == 0
        || now.saturating_sub(store.last_global_pick_at) > GLOBAL_PICK_TTL_SECS
    {
        return (false, false, false);
    }
    match store.last_global_pick_claimed_by.as_deref() {
        None => {
            store.last_global_pick_claimed_by = Some(sid.to_string());
            let bypass = store.last_global_cloud_bypass;
            let steps = store.last_global_planned_steps.clone();
            let entry = store.sessions.entry(sid.to_string()).or_default();
            entry.pick_consulted = true;
            if bypass {
                entry.cloud_bypass = true;
            }
            if !steps.is_empty() {
                entry.planned_steps = steps;
                entry.spawned_subagent_seq = 0;
            }
            entry.updated_at = now;
            (true, bypass, true)
        }
        Some(owner) if owner == sid => (true, store.last_global_cloud_bypass, false),
        Some(_) => (false, false, false),
    }
}

/// Return the most recently updated non-empty `active_model` across tracked hook sessions.
pub fn latest_active_author_model(state_dir: &Path) -> Option<String> {
    let store = load_store(state_dir);
    store
        .sessions
        .values()
        .filter_map(|s| {
            let m = s.active_model.as_deref()?.trim();
            (!m.is_empty()).then(|| (s.updated_at, m.to_string()))
        })
        .max_by_key(|(ts, _)| *ts)
        .map(|(_, m)| m)
}

fn canonical_repo_key(repo_root: &Path) -> String {
    let raw = fs::canonicalize(repo_root)
        .unwrap_or_else(|_| repo_root.to_path_buf())
        .to_string_lossy()
        .into_owned();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    }
}

/// Look up a prior local critic audit matching `repo_root` and exact `fingerprint`.
pub fn lookup_audited_tree(
    state_dir: &Path,
    repo_root: &Path,
    fingerprint: &str,
) -> Option<AuditedTreeRecord> {
    if fingerprint.trim().is_empty() {
        return None;
    }
    let store = load_store(state_dir);
    let key = canonical_repo_key(repo_root);
    store
        .audited_trees
        .get(&key)
        .filter(|rec| rec.fingerprint == fingerprint)
        .cloned()
}

/// Record that `critic_model` audited `repo_root` at exact code-tree `fingerprint`.
pub fn record_critic_audit(
    state_dir: &Path,
    repo_root: &Path,
    fingerprint: &str,
    critic_model: &str,
    author_model: Option<&str>,
) {
    if fingerprint.trim().is_empty() || critic_model.trim().is_empty() {
        return;
    }
    let mut store = load_store(state_dir);
    let key = canonical_repo_key(repo_root);
    store.audited_trees.insert(
        key,
        AuditedTreeRecord {
            fingerprint: fingerprint.trim().to_string(),
            critic_model: critic_model.trim().to_string(),
            author_model: author_model
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            recorded_at: now_unix(),
        },
    );
    save_store(state_dir, &mut store);
}

/// Best-effort helper: resolve `cwd`'s git toplevel + effective code-tree
/// fingerprint and record that `critic_model` audited it.
pub fn record_cwd_critic_audit(
    state_dir: &Path,
    cwd: &Path,
    critic_model: &str,
    author_model: Option<&str>,
) {
    let Some(repo_root) = crate::verify_receipt::resolve_git_toplevel(cwd) else {
        return;
    };
    let Some(fp) = crate::verify_receipt::compute_repo_code_fingerprint(&repo_root) else {
        return;
    };
    record_critic_audit(state_dir, &repo_root, &fp, critic_model, author_model);
}
