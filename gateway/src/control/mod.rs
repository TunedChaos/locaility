// gateway/src/control/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Control plane lock classifier, host-privilege guards, `/admin/control/*`
//! API modules, and staged-for-idle mutation coordinator.

pub mod config_api;
pub(crate) mod config_diff;
pub mod db_api;
pub mod host_priv;
pub mod locks;
pub mod models_api;
pub mod nodes_api;
pub mod remote_node_api;
pub mod remote_node_exec;
pub mod staged;
pub mod system_api;
pub mod system_bridges;
pub mod system_harness;

#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod remote_node_prune_tests;
#[cfg(test)]
mod remote_node_tests;
#[cfg(test)]
mod review_fixes_tests;
#[cfg(test)]
mod router_mcp_tests;
#[cfg(test)]
mod system_bridges_tests;
#[cfg(test)]
mod system_harness_tests;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

#[cfg(test)]
pub use locks::{classify_config_path, MutabilityTier};
pub use locks::{compute_locks, matching_locks, ExecutionLock, LockScope};
pub use staged::{apply_staged_action, AppliedRecord, StagedAction, StagedItemSummary};
use staged::{StagedApplyOutcome, StagedItem};

use crate::clock;
use crate::error::{json_response, GatewayError};
use crate::events::{CONTROL_STAGED, CONTROL_STAGED_APPLIED, CONTROL_STAGED_FAILED};
use crate::state::AppState;

const RECENT_OUTCOMES_CAP: usize = 16;
const IDLE_WORKER_INTERVAL: Duration = Duration::from_secs(1);

/// Enforce host-privilege escalation safety on `/admin/control/system`,
/// SSH-backed `/admin/control/nodes`, and local/remote downloads:
/// - When an admin token is configured, requires a valid `Authorization: Bearer` token.
/// - When no admin token is configured (loopback default OR `--allow-insecure-lan`),
///   requires `peer.ip().is_loopback()`.
pub fn is_host_privilege_allowed(state: &AppState, headers: &HeaderMap, peer: SocketAddr) -> bool {
    if crate::admin::token_required(state) {
        crate::admin::has_valid_admin_token(state, headers)
    } else {
        peer.ip().is_loopback()
    }
}

pub(crate) fn host_forbidden_response(message: &str) -> Response {
    json_response(
        StatusCode::FORBIDDEN,
        &json!({
            "error": {
                "message": message,
                "type": "gateway",
                "code": "control_host_forbidden",
            }
        }),
    )
}

pub(crate) fn config_and_state_dir_for(state: &AppState) -> Result<(PathBuf, PathBuf), Response> {
    let Some(cfg_path) = state.config_path.clone() else {
        return Err(
            GatewayError::invalid_request("gateway was started without a config file")
                .into_response(),
        );
    };
    let Some(state_dir) = cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
    else {
        return Err(
            GatewayError::invalid_request("cannot determine gateway state directory")
                .into_response(),
        );
    };
    Ok((cfg_path, state_dir))
}

pub(crate) fn state_dir_for(state: &AppState) -> Result<PathBuf, Response> {
    config_and_state_dir_for(state).map(|(_, dir)| dir)
}

const MAX_CONTROL_BODY_BYTES: usize = 256 * 1024;

pub(crate) fn parse_json_object(body: &Bytes, allow_empty: bool) -> Result<Value, Response> {
    if body.is_empty() {
        if allow_empty {
            return Ok(json!({}));
        }
        return Err(GatewayError::invalid_request("empty request body").into_response());
    }
    crate::safe_json::parse_bounded_json_object(body, MAX_CONTROL_BODY_BYTES)
        .map_err(|msg| GatewayError::invalid_request(msg).into_response())
}

/// Resolve `dry_run` with fail-safe default `true` (`dry_run` takes precedence;
/// `apply` is accepted as an alias for `!dry_run`).
pub(crate) fn resolve_dry_run(body: &Value) -> bool {
    if let Some(d) = body.get("dry_run").and_then(Value::as_bool) {
        return d;
    }
    if let Some(a) = body.get("apply").and_then(Value::as_bool) {
        return !a;
    }
    true
}

pub(crate) fn parse_apply_mode(body: &Value) -> Result<&'static str, Response> {
    match body.get("mode").and_then(Value::as_str) {
        None | Some("immediate") => Ok("immediate"),
        Some("stage_when_idle") => Ok("stage_when_idle"),
        Some(other) => Err(GatewayError::invalid_request(format!(
            "invalid mode '{other}' (expected 'immediate' or 'stage_when_idle')"
        ))
        .into_response()),
    }
}

pub(crate) fn execution_locked_response(
    blocking_locks: &[ExecutionLock],
    extra: Option<(&str, Value)>,
) -> Response {
    let mut payload = json!({
        "error": {
            "message": "active execution locks prevent immediate apply; retry once idle or use mode='stage_when_idle'",
            "type": "gateway",
            "code": "execution_in_progress",
        },
        "blocking_locks": blocking_locks,
    });
    if let (Some((k, v)), Some(obj)) = (extra, payload.as_object_mut()) {
        obj.insert(k.to_string(), v);
    }
    json_response(StatusCode::CONFLICT, &payload)
}

fn home_dir_prefix() -> Option<String> {
    let raw = std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })?;
    let trimmed = raw.trim().trim_end_matches(['/', '\\']).to_string();
    if trimmed.len() <= 1 {
        return None;
    }
    Some(trimmed)
}

fn scrub_home_in_str(raw: &str, home: &str) -> Option<String> {
    if raw.starts_with("http://") || raw.starts_with("https://") || !raw.contains(home) {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut changed = false;
    while let Some(idx) = rest.find(home) {
        let before_ok = idx == 0
            || matches!(
                rest.as_bytes()[idx - 1],
                b' ' | b'(' | b'"' | b'\'' | b':' | b'='
            );
        let after_idx = idx + home.len();
        let after_ok = after_idx == rest.len()
            || matches!(
                rest.as_bytes()[after_idx],
                b'/' | b'\\' | b' ' | b')' | b'"' | b'\'' | b',' | b';'
            );
        if before_ok && after_ok {
            out.push_str(&rest[..idx]);
            out.push('~');
            rest = &rest[after_idx..];
            changed = true;
        } else {
            out.push_str(&rest[..after_idx]);
            rest = &rest[after_idx..];
        }
    }
    if changed {
        out.push_str(rest);
        Some(out)
    } else {
        None
    }
}

/// Scrub the current user's `$HOME` / `USERPROFILE` directory prefix to `~`
/// on component boundaries across a JSON payload so display paths never leak
/// host usernames over HTTP.
pub(crate) fn scrub_home_paths(val: &mut Value) {
    let Some(home) = home_dir_prefix() else {
        return;
    };
    let mut stack = vec![val];
    while let Some(node) = stack.pop() {
        match node {
            Value::String(s) => {
                if let Some(clean) = scrub_home_in_str(s, &home) {
                    *s = clean;
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    stack.push(item);
                }
            }
            Value::Object(map) => {
                for child in map.values_mut() {
                    stack.push(child);
                }
            }
            _ => {}
        }
    }
}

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

fn is_full_snapshot(action: &StagedAction) -> bool {
    matches!(
        action,
        StagedAction::ConfigWrite { .. } | StagedAction::RestoreBackup { .. }
    )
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
                target_node: action.target_node().map(str::to_string),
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

    fn pop_next_unlocked(
        &self,
        locks: &[ExecutionLock],
        deferred_ids: &BTreeSet<String>,
    ) -> Option<StagedItem> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut saw_locked_config_mutation = false;
        let mut saw_locked_full_snapshot = false;
        let mut found_idx = None;
        for (idx, item) in inner.pending.iter().enumerate() {
            if saw_locked_full_snapshot {
                break;
            }
            if is_full_snapshot(&item.action) && saw_locked_config_mutation {
                saw_locked_full_snapshot = true;
                continue;
            }
            if !deferred_ids.contains(&item.summary.id)
                && matching_locks(&item.summary.scopes, locks).is_empty()
            {
                found_idx = Some(idx);
                break;
            }
            if item.action.affects_local_coordinator() {
                saw_locked_config_mutation = true;
                if is_full_snapshot(&item.action) {
                    saw_locked_full_snapshot = true;
                }
            }
        }
        found_idx.and_then(|idx| inner.pending.remove(idx))
    }

    fn requeue_front(&self, item: StagedItem) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.pending.push_front(item);
    }

    fn record_outcome(&self, record: AppliedRecord) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if record.ok && record.restart_needed && record.target_node.is_none() {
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
        let mut deferred_ids: BTreeSet<String> = BTreeSet::new();
        loop {
            let locks = compute_locks(state).await;
            let Some(item) = self.pop_next_unlocked(&locks, &deferred_ids) else {
                break;
            };
            let outcome = apply_staged_action(state, &item.action).await;
            if matches!(outcome, Ok(StagedApplyOutcome::DeferredLocked)) {
                deferred_ids.insert(item.summary.id.clone());
                self.requeue_front(item);
                continue;
            }
            processed += 1;
            let affects_local = item.action.affects_local_coordinator();
            let target_node = item.summary.target_node.clone();
            let finished_at = clock::utc_now_iso();
            match outcome {
                Ok(StagedApplyOutcome::Applied {
                    restart_needed: reload_restart_needed,
                }) => {
                    let restart_needed = item.summary.restart_needed || reload_restart_needed;
                    if restart_needed && affects_local {
                        self.mark_restart_required();
                    }
                    let rec = AppliedRecord {
                        id: item.summary.id,
                        finished_at,
                        summary: item.summary.summary,
                        ok: true,
                        restart_needed,
                        error: None,
                        target_node,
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
                Ok(StagedApplyOutcome::DeferredLocked) => unreachable!(),
                Err(err) => {
                    let rec = AppliedRecord {
                        id: item.summary.id,
                        finished_at,
                        summary: item.summary.summary,
                        ok: false,
                        restart_needed: item.summary.restart_needed,
                        error: Some(err),
                        target_node,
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
