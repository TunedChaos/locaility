// crates/locaility-core/src/queue_store/completion.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zero-token prompt UUID derivation, 3-state interrupted lifecycle types,
//! replayability checks, and shared deduplication/completion helpers.

use std::collections::HashMap;

use super::{PromptStatus, QueuedPromptRecord};

/// Collapse runs of ASCII whitespace into single spaces for resilient prompt matching.
pub fn normalize_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Canonical whitespace-normalized prompt key using `prompt_full` when present,
/// falling back to `prompt_preview`.
pub fn normalize_prompt_key(prompt_full: &str, prompt_preview: &str) -> String {
    let primary = if !prompt_full.trim().is_empty() {
        prompt_full
    } else {
        prompt_preview
    };
    normalize_whitespace(primary)
}

/// Extract the initial Round-1 root prompt key before any `\nassistant: ` fix-loop
/// turns, so multi-round retries of the same task share one UUID while distinct
/// parallel prompts under the same `task_id` remain separate.
pub fn extract_root_prompt_key(prompt_full: &str, prompt_preview: &str) -> String {
    let base = if !prompt_full.trim().is_empty() {
        match prompt_full.split_once("\nassistant: ") {
            Some((head, _)) => head,
            None => prompt_full,
        }
    } else {
        prompt_preview
    };
    normalize_whitespace(base)
}

/// Normalize auto-generated per-invocation CLI task IDs (`ask-<pid>-<nanos>`,
/// `mcp-<pid>-<nanos>`, `batch-<pid>-<nanos>:<subtask>`) by stripping the volatile
/// `<pid>-<nanos>` segment while keeping user-supplied semantic task names and
/// `:subtask` suffixes intact.
pub fn canonical_task_key_for_uuid(task: &str) -> String {
    let (base, suffix) = match task.split_once(':') {
        Some((b, s)) => (b, Some(s)),
        None => (task, None),
    };
    let mut parts = base.rsplitn(3, '-');
    let p_nanos = parts.next();
    let p_pid = parts.next();
    let p_prefix = parts.next();
    let is_auto = match (p_prefix, p_pid, p_nanos) {
        (Some(pref), Some(pid), Some(nanos)) => {
            !pref.is_empty()
                && !pid.is_empty()
                && nanos.len() >= 10
                && pid.bytes().all(|b| b.is_ascii_digit())
                && nanos.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    };
    if is_auto {
        let prefix = p_prefix.unwrap_or("task");
        match suffix {
            Some(sub) => format!("{prefix}-auto:{sub}"),
            None => format!("{prefix}-auto"),
        }
    } else {
        task.to_string()
    }
}

/// Derive a stable RFC 4122 UUID for a prompt with zero LLM token overhead:
/// 1. Explicit `X-LOCAILITY-Prompt-Id` or `Idempotency-Key` header (passthrough if
///    already a valid UUID, otherwise deterministic SHA-256 UUID).
/// 2. Deterministic SHA-256 UUID over `(agent, canonical_task, step, root_prompt_key)`
///    when `X-LOCAILITY-Task` is set.
/// 3. Deterministic SHA-256 UUID over `(endpoint, normalized_prompt)` when untracked.
pub fn derive_prompt_uuid(
    explicit_header: Option<&str>,
    agent: &str,
    endpoint: &str,
    task_id: Option<&str>,
    step: Option<i64>,
    prompt_full: &str,
    prompt_preview: &str,
) -> String {
    if let Some(hdr) = explicit_header.map(str::trim).filter(|s| !s.is_empty()) {
        if crate::slot_identity::is_valid_uuid(hdr) {
            return hdr.to_ascii_lowercase();
        }
        return crate::slot_identity::deterministic_uuid("prompt-header", hdr);
    }
    if let Some(task) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
        let canonical_task = canonical_task_key_for_uuid(task);
        let root_key = extract_root_prompt_key(prompt_full, prompt_preview);
        let material = format!(
            "{}\0{}\0{}\0{}",
            agent.trim(),
            canonical_task,
            step.unwrap_or(0),
            root_key
        );
        return crate::slot_identity::deterministic_uuid("prompt-task", &material);
    }
    let key = normalize_prompt_key(prompt_full, prompt_preview);
    let material = format!("{}\0{}", endpoint.trim(), key);
    crate::slot_identity::deterministic_uuid("prompt-body", &material)
}

/// Populate `rec.prompt_uuid` deterministically when empty or not yet a valid UUID.
pub fn ensure_record_uuid(rec: &mut QueuedPromptRecord) {
    if !crate::slot_identity::is_valid_uuid(&rec.prompt_uuid) {
        rec.prompt_uuid = derive_prompt_uuid(
            None,
            &rec.agent,
            &rec.endpoint,
            rec.task_id.as_deref(),
            rec.step,
            &rec.prompt_full,
            &rec.prompt_preview,
        );
    }
}

/// True when an interrupted entry can be replayed internally by the gateway.
/// Multipart binary media uploads (`/v1/audio/transcriptions`, `/v1/audio/translations`,
/// `/v1/3d/generations`, `/v1/videos/generations`) cannot be replayed unless a JSON
/// `replay_body` was captured.
pub fn is_endpoint_replayable(endpoint: &str, has_replay_body: bool) -> bool {
    if matches!(
        endpoint.trim(),
        "/v1/audio/transcriptions"
            | "/v1/audio/translations"
            | "/v1/3d/generations"
            | "/v1/videos/generations"
    ) {
        return has_replay_body;
    }
    true
}

#[derive(Clone, Debug)]
pub struct CompletionMatchMeta {
    pub prompt_uuid: String,
    pub endpoint: String,
    pub task_id: Option<String>,
    pub step: Option<i64>,
    pub prompt_key: String,
}

impl CompletionMatchMeta {
    pub fn from_record(rec: &QueuedPromptRecord) -> Self {
        let uuid = if crate::slot_identity::is_valid_uuid(&rec.prompt_uuid) {
            rec.prompt_uuid.clone()
        } else {
            derive_prompt_uuid(
                None,
                &rec.agent,
                &rec.endpoint,
                rec.task_id.as_deref(),
                rec.step,
                &rec.prompt_full,
                &rec.prompt_preview,
            )
        };
        Self {
            prompt_uuid: uuid,
            endpoint: rec.endpoint.clone(),
            task_id: rec
                .task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            step: rec.step,
            prompt_key: normalize_prompt_key(&rec.prompt_full, &rec.prompt_preview),
        }
    }
}

pub fn record_matches_completion(
    rec: &QueuedPromptRecord,
    meta: &CompletionMatchMeta,
    completed_at_ms: i64,
) -> bool {
    if rec.status != PromptStatus::Interrupted || completed_at_ms < rec.enqueued_at_ms {
        return false;
    }
    if !rec.prompt_uuid.is_empty() && rec.prompt_uuid == meta.prompt_uuid {
        return true;
    }
    if let (Some(rt), Some(mt)) = (
        rec.task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        meta.task_id.as_deref(),
    ) {
        let steps_compatible = !matches!((rec.step, meta.step), (Some(a), Some(b)) if a != b);
        if rt == mt && steps_compatible {
            return true;
        }
    }
    rec.endpoint == meta.endpoint
        && !meta.prompt_key.is_empty()
        && normalize_prompt_key(&rec.prompt_full, &rec.prompt_preview) == meta.prompt_key
}

#[derive(Clone, Debug)]
pub enum BulkDismissTarget {
    All,
    Ids(Vec<String>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BulkDismissResult {
    pub dismissed_ids: Vec<String>,
    pub skipped_retrying: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DismissSingleOutcome {
    Dismissed,
    CurrentlyRetrying,
    NotFound,
}

#[derive(Clone, Debug)]
pub enum ClaimRetryOutcome {
    Claimed(Box<QueuedPromptRecord>),
    AlreadyRetrying,
    AlreadyComplete,
    NonReplayable,
    NotFound,
}

/// Merge a newly arriving retry record into an existing interrupted-family record
/// sharing the same `prompt_uuid`, transitioning it to `InterruptedRetrying`.
pub fn apply_attach_retry(
    existing: &mut QueuedPromptRecord,
    incoming: &QueuedPromptRecord,
    now: i64,
) {
    existing.model = incoming.model.clone();
    existing.endpoint = incoming.endpoint.clone();
    existing.agent = incoming.agent.clone();
    if incoming.task_id.is_some() {
        existing.task_id = incoming.task_id.clone();
    }
    if incoming.step.is_some() {
        existing.step = incoming.step;
    }
    if incoming.steps_declared.is_some() {
        existing.steps_declared = incoming.steps_declared;
    }
    existing.prompt_preview = incoming.prompt_preview.clone();
    existing.prompt_full = incoming.prompt_full.clone();
    if incoming.replay_body.is_some() {
        existing.replay_body = incoming.replay_body.clone();
    }
    existing.status = PromptStatus::InterruptedRetrying;
    existing.retry_count = existing.retry_count.saturating_add(1);
    existing.updated_at_ms = now;
}

/// Collapse duplicate interrupted-family records that share a `prompt_uuid`
/// (for instance when multiple concurrent retries were queued before an abrupt crash),
/// returning `(merged_winners, loser_request_ids)`.
pub fn collapse_duplicate_interrupted(
    records: Vec<QueuedPromptRecord>,
) -> (Vec<QueuedPromptRecord>, Vec<String>) {
    let mut by_uuid: HashMap<String, QueuedPromptRecord> = HashMap::new();
    let mut dropped_ids: Vec<String> = Vec::new();
    for mut rec in records {
        ensure_record_uuid(&mut rec);
        match by_uuid.get_mut(&rec.prompt_uuid) {
            None => {
                by_uuid.insert(rec.prompt_uuid.clone(), rec);
            }
            Some(cur) => {
                let rec_newer = (rec.updated_at_ms, rec.enqueued_at_ms, &rec.request_id)
                    > (cur.updated_at_ms, cur.enqueued_at_ms, &cur.request_id);
                let combined_retries = cur
                    .retry_count
                    .saturating_add(rec.retry_count)
                    .saturating_add(1);
                let any_complete = cur.status == PromptStatus::InterruptedComplete
                    || rec.status == PromptStatus::InterruptedComplete;
                if rec_newer {
                    dropped_ids.push(cur.request_id.clone());
                    rec.retry_count = combined_retries;
                    if any_complete {
                        rec.status = PromptStatus::InterruptedComplete;
                    }
                    if rec.retry_output.is_none() {
                        rec.retry_output = cur.retry_output.take();
                    }
                    if rec.replay_body.is_none() {
                        rec.replay_body = cur.replay_body.take();
                    }
                    *cur = rec;
                } else {
                    dropped_ids.push(rec.request_id);
                    cur.retry_count = combined_retries;
                    if any_complete {
                        cur.status = PromptStatus::InterruptedComplete;
                    }
                    if cur.retry_output.is_none() {
                        cur.retry_output = rec.retry_output;
                    }
                    if cur.replay_body.is_none() {
                        cur.replay_body = rec.replay_body;
                    }
                }
            }
        }
    }
    (by_uuid.into_values().collect(), dropped_ids)
}

/// Evaluate single-row dismissal against a record map, blocking `InterruptedRetrying`.
pub fn dismiss_single_in_map(
    map: &mut HashMap<String, QueuedPromptRecord>,
    request_id: &str,
) -> DismissSingleOutcome {
    match map.get(request_id).map(|r| r.status) {
        Some(PromptStatus::InterruptedRetrying) => DismissSingleOutcome::CurrentlyRetrying,
        Some(PromptStatus::Interrupted | PromptStatus::InterruptedComplete) => {
            map.remove(request_id);
            DismissSingleOutcome::Dismissed
        }
        _ => DismissSingleOutcome::NotFound,
    }
}

/// Evaluate batch dismissal against a record map, skipping active `InterruptedRetrying` rows.
pub fn dismiss_batch_in_map(
    map: &mut HashMap<String, QueuedPromptRecord>,
    target: &BulkDismissTarget,
) -> BulkDismissResult {
    let mut res = BulkDismissResult::default();
    let candidate_ids: Vec<String> = match target {
        BulkDismissTarget::All => map
            .values()
            .filter(|r| r.status.is_interrupted_family())
            .map(|r| r.request_id.clone())
            .collect(),
        BulkDismissTarget::Ids(ids) => ids.clone(),
    };
    for id in candidate_ids {
        match map.get(&id).map(|r| r.status) {
            Some(PromptStatus::InterruptedRetrying) => {
                res.skipped_retrying += 1;
            }
            Some(PromptStatus::Interrupted | PromptStatus::InterruptedComplete) => {
                if map.remove(&id).is_some() {
                    res.dismissed_ids.push(id);
                }
            }
            _ => {}
        }
    }
    res
}

/// True when an `Interrupted` (`incomplete`) or `InterruptedComplete` (`complete`)
/// entry has aged past its respective configured TTL (`0` disables that state's TTL).
pub fn is_record_ttl_expired(
    status: PromptStatus,
    updated_at_ms: i64,
    now_ms: i64,
    interrupted_ttl_s: u64,
    completed_ttl_s: u64,
) -> bool {
    let ttl_s = match status {
        PromptStatus::Interrupted => interrupted_ttl_s,
        PromptStatus::InterruptedComplete => completed_ttl_s,
        PromptStatus::Queued | PromptStatus::Running | PromptStatus::InterruptedRetrying => 0,
    };
    ttl_s > 0 && updated_at_ms < now_ms.saturating_sub((ttl_s.saturating_mul(1_000)) as i64)
}

/// Claim a single interrupted row for dashboard-forced retry in a record map.
pub fn claim_retry_in_map(
    map: &mut HashMap<String, QueuedPromptRecord>,
    request_id: &str,
    model_override: Option<&str>,
    now: i64,
) -> ClaimRetryOutcome {
    let Some(rec) = map.get_mut(request_id) else {
        return ClaimRetryOutcome::NotFound;
    };
    match rec.status {
        PromptStatus::InterruptedRetrying => ClaimRetryOutcome::AlreadyRetrying,
        PromptStatus::InterruptedComplete => ClaimRetryOutcome::AlreadyComplete,
        PromptStatus::Interrupted => {
            if !is_endpoint_replayable(&rec.endpoint, rec.replay_body.is_some()) {
                return ClaimRetryOutcome::NonReplayable;
            }
            ensure_record_uuid(rec);
            if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
                rec.model = m.to_string();
            }
            rec.status = PromptStatus::InterruptedRetrying;
            rec.retry_count = rec.retry_count.saturating_add(1);
            rec.updated_at_ms = now;
            ClaimRetryOutcome::Claimed(Box::new(rec.clone()))
        }
        PromptStatus::Queued | PromptStatus::Running => ClaimRetryOutcome::NotFound,
    }
}

/// Finalize an `InterruptedRetrying` row in a record map to `InterruptedComplete` or `Interrupted`.
pub fn finish_retry_in_map(
    map: &mut HashMap<String, QueuedPromptRecord>,
    request_id: &str,
    succeeded: bool,
    output: Option<&str>,
    max_prompt_bytes: usize,
    now: i64,
) -> Option<QueuedPromptRecord> {
    let rec = map.get_mut(request_id)?;
    if !rec.status.is_interrupted_family() {
        return None;
    }
    rec.status = if succeeded {
        PromptStatus::InterruptedComplete
    } else {
        PromptStatus::Interrupted
    };
    if let Some(out) = output.filter(|s| !s.is_empty()) {
        rec.retry_output = Some(super::truncate_utf8(out, max_prompt_bytes));
    }
    rec.updated_at_ms = now;
    Some(rec.clone())
}
