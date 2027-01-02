// crates/locaility-core/src/queue_store/valkey.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Optional BSD-3-Clause Valkey (RESP2) backend for `QueueStoreBackend` (issue #45).
//!
//! Zero new Cargo dependencies: speaks RESP2 over `std::net::TcpStream` for
//! `valkey://` (and `redis://`), and over `openssl s_client` with certificate
//! verification for `valkeys://` (and `rediss://`). Credentials are never
//! permitted in the URL; auth tokens are read strictly from `auth_token_env`.

#[path = "valkey_conn.rs"]
mod conn_io;

use std::sync::Mutex;

use super::completion::{
    apply_attach_retry, collapse_duplicate_interrupted, ensure_record_uuid, is_endpoint_replayable,
    is_record_ttl_expired, BulkDismissResult, BulkDismissTarget, ClaimRetryOutcome,
    DismissSingleOutcome,
};
use super::{
    now_ms, truncate_utf8, PromptStatus, QueueStoreBackend, QueueStoreConfig, QueueStoreError,
    QueuedPromptRecord,
};
use conn_io::{connect, parse_valkey_url, ParsedValkeyUrl, ValkeyConn};

pub struct ValkeyQueueStore {
    cfg: QueueStoreConfig,
    parsed: ParsedValkeyUrl,
    conn: Mutex<Option<ValkeyConn>>,
}

impl ValkeyQueueStore {
    pub fn new(cfg: QueueStoreConfig) -> Result<Self, QueueStoreError> {
        let url = cfg
            .url
            .as_deref()
            .ok_or_else(|| QueueStoreError::Config("missing queue_store.url for valkey".into()))?;
        let parsed = parse_valkey_url(url)?;
        // Verify connectivity and auth upfront on startup.
        let initial = connect(&cfg, &parsed)?;
        Ok(Self {
            cfg,
            parsed,
            conn: Mutex::new(Some(initial)),
        })
    }

    fn items_key(&self) -> String {
        format!("{}items", self.cfg.key_prefix)
    }

    fn with_conn<T, F>(&self, mut op: F) -> Result<T, QueueStoreError>
    where
        F: FnMut(&mut ValkeyConn) -> Result<T, QueueStoreError>,
    {
        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(connect(&self.cfg, &self.parsed)?);
        }
        let first = op(guard.as_mut().expect("connected"));
        match first {
            Ok(val) => Ok(val),
            Err(QueueStoreError::Io(_)) | Err(QueueStoreError::Backend(_)) => {
                // Reconnect once on dropped TCP/TLS socket.
                *guard = Some(connect(&self.cfg, &self.parsed)?);
                op(guard.as_mut().expect("reconnected"))
            }
            Err(other) => Err(other),
        }
    }

    fn load_all_and_prune(
        &self,
        conn: &mut ValkeyConn,
    ) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        let key = self.items_key();
        let flat = conn.cmd(&[b"HGETALL", key.as_bytes()])?.into_array()?;
        let mut iter = flat.into_iter();
        let now = now_ms();
        let completed_ttl_s = self.cfg.effective_completed_ttl_s();
        let mut keep = Vec::new();
        let mut expired_ids: Vec<String> = Vec::new();
        while let Some(k) = iter.next() {
            let v = iter
                .next()
                .ok_or_else(|| QueueStoreError::Backend("odd HGETALL array".into()))?;
            let key_id = k.into_text()?.unwrap_or_default();
            let Some(raw) = v.into_text()? else {
                continue;
            };
            let Ok(mut rec) = serde_json::from_str::<QueuedPromptRecord>(&raw) else {
                expired_ids.push(key_id);
                continue;
            };
            ensure_record_uuid(&mut rec);
            if is_record_ttl_expired(
                rec.status,
                rec.updated_at_ms,
                now,
                self.cfg.interrupted_ttl_s,
                completed_ttl_s,
            ) {
                expired_ids.push(rec.request_id);
                continue;
            }
            keep.push(rec);
        }
        if !expired_ids.is_empty() {
            let mut owned: Vec<Vec<u8>> = vec![b"HDEL".to_vec(), key.into_bytes()];
            for id in expired_ids {
                owned.push(id.into_bytes());
            }
            let refs: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
            let _ = conn.cmd(&refs)?;
        }
        Ok(keep)
    }

    fn enforce_bounds(&self, conn: &mut ValkeyConn) -> Result<(), QueueStoreError> {
        let all = self.load_all_and_prune(conn)?;
        let mut to_drop: Vec<String> = Vec::new();
        for is_interrupted in [false, true] {
            let mut group: Vec<&QueuedPromptRecord> = all
                .iter()
                .filter(|r| {
                    if is_interrupted {
                        matches!(
                            r.status,
                            PromptStatus::Interrupted | PromptStatus::InterruptedComplete
                        )
                    } else {
                        r.status == PromptStatus::Queued
                    }
                })
                .collect();
            if group.len() > self.cfg.max_entries {
                if is_interrupted {
                    group.sort_by(|a, b| {
                        b.updated_at_ms
                            .cmp(&a.updated_at_ms)
                            .then_with(|| b.enqueued_at_ms.cmp(&a.enqueued_at_ms))
                            .then_with(|| b.request_id.cmp(&a.request_id))
                    });
                } else {
                    group.sort_by(|a, b| {
                        a.enqueued_at_ms
                            .cmp(&b.enqueued_at_ms)
                            .then_with(|| a.request_id.cmp(&b.request_id))
                    });
                }
                for rec in group.into_iter().skip(self.cfg.max_entries) {
                    to_drop.push(rec.request_id.clone());
                }
            }
        }
        if !to_drop.is_empty() {
            let key = self.items_key();
            let mut owned: Vec<Vec<u8>> = vec![b"HDEL".to_vec(), key.into_bytes()];
            for id in to_drop {
                owned.push(id.into_bytes());
            }
            let refs: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
            let _ = conn.cmd(&refs)?;
        }
        Ok(())
    }
}

impl QueueStoreBackend for ValkeyQueueStore {
    fn enqueue_or_attach_retry(
        &self,
        record: &QueuedPromptRecord,
    ) -> Result<(String, bool), QueueStoreError> {
        let mut bounded = record.bounded(self.cfg.max_prompt_bytes);
        ensure_record_uuid(&mut bounded);
        let key = self.items_key();
        self.with_conn(|conn| {
            let all = self.load_all_and_prune(conn)?;
            if let Some(mut existing) = all.into_iter().find(|r| {
                r.prompt_uuid == bounded.prompt_uuid
                    && matches!(
                        r.status,
                        PromptStatus::Interrupted | PromptStatus::InterruptedComplete
                    )
            }) {
                let eid = existing.request_id.clone();
                apply_attach_retry(&mut existing, &bounded, now_ms());
                let payload = serde_json::to_vec(&existing)?;
                conn.cmd(&[b"HSET", key.as_bytes(), eid.as_bytes(), payload.as_slice()])?
                    .into_int()?;
                return Ok((eid, true));
            }
            let id = bounded.request_id.clone();
            let payload = serde_json::to_vec(&bounded)?;
            conn.cmd(&[b"HSET", key.as_bytes(), id.as_bytes(), payload.as_slice()])?
                .into_int()?;
            self.enforce_bounds(conn)?;
            Ok((id, false))
        })
    }

    fn mark_running(
        &self,
        request_id: &str,
        slot: &str,
        node: &str,
        preserve_retrying: bool,
    ) -> Result<(), QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let Some(raw) = conn
                .cmd(&[b"HGET", key.as_bytes(), request_id.as_bytes()])?
                .into_text()?
            else {
                return Ok(());
            };
            let mut rec: QueuedPromptRecord = serde_json::from_str(&raw)?;
            if !preserve_retrying || !rec.status.is_interrupted_family() {
                rec.status = PromptStatus::Running;
            }
            rec.slot = Some(slot.to_string());
            rec.node = Some(node.to_string());
            rec.updated_at_ms = now_ms();
            let payload = serde_json::to_vec(&rec)?;
            conn.cmd(&[
                b"HSET",
                key.as_bytes(),
                request_id.as_bytes(),
                payload.as_slice(),
            ])?
            .into_int()?;
            Ok(())
        })
    }

    fn remove(&self, request_id: &str) -> Result<bool, QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let n = conn
                .cmd(&[b"HDEL", key.as_bytes(), request_id.as_bytes()])?
                .into_int()?;
            Ok(n > 0)
        })
    }

    fn list_upcoming(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        self.with_conn(|conn| {
            let mut out: Vec<QueuedPromptRecord> = self
                .load_all_and_prune(conn)?
                .into_iter()
                .filter(|r| r.status == PromptStatus::Queued)
                .collect();
            out.sort_by(|a, b| {
                a.enqueued_at_ms
                    .cmp(&b.enqueued_at_ms)
                    .then_with(|| a.request_id.cmp(&b.request_id))
            });
            Ok(out)
        })
    }

    fn list_interrupted(&self) -> Result<Vec<QueuedPromptRecord>, QueueStoreError> {
        self.with_conn(|conn| {
            let mut out: Vec<QueuedPromptRecord> = self
                .load_all_and_prune(conn)?
                .into_iter()
                .filter(|r| r.status.is_interrupted_family())
                .collect();
            out.sort_by(|a, b| {
                b.updated_at_ms
                    .cmp(&a.updated_at_ms)
                    .then_with(|| a.request_id.cmp(&b.request_id))
            });
            Ok(out)
        })
    }

    fn recover_interrupted(&self) -> Result<usize, QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let all = self.load_all_and_prune(conn)?;
            let now = now_ms();
            let mut changed = 0usize;
            let mut int_rows = Vec::new();
            for mut rec in all {
                ensure_record_uuid(&mut rec);
                if matches!(
                    rec.status,
                    PromptStatus::Queued
                        | PromptStatus::Running
                        | PromptStatus::InterruptedRetrying
                ) {
                    rec.status = PromptStatus::Interrupted;
                    rec.updated_at_ms = now;
                    changed += 1;
                }
                if rec.status.is_interrupted_family() {
                    int_rows.push(rec);
                }
            }
            let (winners, dropped) = collapse_duplicate_interrupted(int_rows);
            for id in dropped {
                let _ = conn.cmd(&[b"HDEL", key.as_bytes(), id.as_bytes()])?;
            }
            for w in winners {
                let payload = serde_json::to_vec(&w)?;
                conn.cmd(&[
                    b"HSET",
                    key.as_bytes(),
                    w.request_id.as_bytes(),
                    payload.as_slice(),
                ])?
                .into_int()?;
            }
            self.enforce_bounds(conn)?;
            Ok(changed)
        })
    }

    fn dismiss_interrupted_checked(
        &self,
        request_id: &str,
    ) -> Result<DismissSingleOutcome, QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let Some(raw) = conn
                .cmd(&[b"HGET", key.as_bytes(), request_id.as_bytes()])?
                .into_text()?
            else {
                return Ok(DismissSingleOutcome::NotFound);
            };
            let rec: QueuedPromptRecord = serde_json::from_str(&raw)?;
            match rec.status {
                PromptStatus::InterruptedRetrying => Ok(DismissSingleOutcome::CurrentlyRetrying),
                PromptStatus::Interrupted | PromptStatus::InterruptedComplete => {
                    let n = conn
                        .cmd(&[b"HDEL", key.as_bytes(), request_id.as_bytes()])?
                        .into_int()?;
                    Ok(if n > 0 {
                        DismissSingleOutcome::Dismissed
                    } else {
                        DismissSingleOutcome::NotFound
                    })
                }
                PromptStatus::Queued | PromptStatus::Running => Ok(DismissSingleOutcome::NotFound),
            }
        })
    }

    fn dismiss_interrupted_batch(
        &self,
        target: &BulkDismissTarget,
    ) -> Result<BulkDismissResult, QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let all = self.load_all_and_prune(conn)?;
            let mut res = BulkDismissResult::default();
            let candidates: Vec<&QueuedPromptRecord> = match target {
                BulkDismissTarget::All => all
                    .iter()
                    .filter(|r| r.status.is_interrupted_family())
                    .collect(),
                BulkDismissTarget::Ids(ids) => {
                    all.iter().filter(|r| ids.contains(&r.request_id)).collect()
                }
            };
            for rec in candidates {
                match rec.status {
                    PromptStatus::InterruptedRetrying => res.skipped_retrying += 1,
                    PromptStatus::Interrupted | PromptStatus::InterruptedComplete => {
                        let n = conn
                            .cmd(&[b"HDEL", key.as_bytes(), rec.request_id.as_bytes()])?
                            .into_int()?;
                        if n > 0 {
                            res.dismissed_ids.push(rec.request_id.clone());
                        }
                    }
                    PromptStatus::Queued | PromptStatus::Running => {}
                }
            }
            Ok(res)
        })
    }

    fn mark_interrupted_complete(
        &self,
        request_ids: &[String],
        output: Option<&str>,
    ) -> Result<usize, QueueStoreError> {
        let key = self.items_key();
        let bounded_out = output
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, self.cfg.max_prompt_bytes));
        self.with_conn(|conn| {
            let mut count = 0usize;
            for id in request_ids {
                let Some(raw) = conn
                    .cmd(&[b"HGET", key.as_bytes(), id.as_bytes()])?
                    .into_text()?
                else {
                    continue;
                };
                let mut rec: QueuedPromptRecord = serde_json::from_str(&raw)?;
                if rec.status == PromptStatus::Interrupted {
                    rec.status = PromptStatus::InterruptedComplete;
                    rec.updated_at_ms = now_ms();
                    if bounded_out.is_some() {
                        rec.retry_output = bounded_out.clone();
                    }
                    let payload = serde_json::to_vec(&rec)?;
                    conn.cmd(&[b"HSET", key.as_bytes(), id.as_bytes(), payload.as_slice()])?
                        .into_int()?;
                    count += 1;
                }
            }
            Ok(count)
        })
    }

    fn claim_for_forced_retry(
        &self,
        request_id: &str,
        model_override: Option<&str>,
    ) -> Result<ClaimRetryOutcome, QueueStoreError> {
        let key = self.items_key();
        self.with_conn(|conn| {
            let Some(raw) = conn
                .cmd(&[b"HGET", key.as_bytes(), request_id.as_bytes()])?
                .into_text()?
            else {
                return Ok(ClaimRetryOutcome::NotFound);
            };
            let mut rec: QueuedPromptRecord = serde_json::from_str(&raw)?;
            ensure_record_uuid(&mut rec);
            match rec.status {
                PromptStatus::InterruptedRetrying => Ok(ClaimRetryOutcome::AlreadyRetrying),
                PromptStatus::InterruptedComplete => Ok(ClaimRetryOutcome::AlreadyComplete),
                PromptStatus::Interrupted => {
                    if !is_endpoint_replayable(&rec.endpoint, rec.replay_body.is_some()) {
                        return Ok(ClaimRetryOutcome::NonReplayable);
                    }
                    if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
                        rec.model = m.to_string();
                    }
                    rec.status = PromptStatus::InterruptedRetrying;
                    rec.retry_count = rec.retry_count.saturating_add(1);
                    rec.updated_at_ms = now_ms();
                    let payload = serde_json::to_vec(&rec)?;
                    conn.cmd(&[
                        b"HSET",
                        key.as_bytes(),
                        request_id.as_bytes(),
                        payload.as_slice(),
                    ])?
                    .into_int()?;
                    Ok(ClaimRetryOutcome::Claimed(Box::new(rec)))
                }
                PromptStatus::Queued | PromptStatus::Running => Ok(ClaimRetryOutcome::NotFound),
            }
        })
    }

    fn finish_interrupted_retry(
        &self,
        request_id: &str,
        succeeded: bool,
        output: Option<&str>,
    ) -> Result<bool, QueueStoreError> {
        let key = self.items_key();
        let bounded_out = output
            .filter(|s| !s.is_empty())
            .map(|s| truncate_utf8(s, self.cfg.max_prompt_bytes));
        self.with_conn(|conn| {
            let Some(raw) = conn
                .cmd(&[b"HGET", key.as_bytes(), request_id.as_bytes()])?
                .into_text()?
            else {
                return Ok(false);
            };
            let mut rec: QueuedPromptRecord = serde_json::from_str(&raw)?;
            if !rec.status.is_interrupted_family() {
                return Ok(false);
            }
            rec.status = if succeeded {
                PromptStatus::InterruptedComplete
            } else {
                PromptStatus::Interrupted
            };
            if bounded_out.is_some() {
                rec.retry_output = bounded_out.clone();
            }
            rec.updated_at_ms = now_ms();
            let payload = serde_json::to_vec(&rec)?;
            conn.cmd(&[
                b"HSET",
                key.as_bytes(),
                request_id.as_bytes(),
                payload.as_slice(),
            ])?
            .into_int()?;
            Ok(true)
        })
    }

    fn backend_name(&self) -> &'static str {
        "valkey"
    }

    fn reset_all(&self) -> Result<usize, QueueStoreError> {
        let mut removed = 0usize;
        for rec in self.list_upcoming()? {
            if self.remove(&rec.request_id)? {
                removed += 1;
            }
        }
        for rec in self.list_interrupted()? {
            if self.remove(&rec.request_id)? {
                removed += 1;
            }
        }
        Ok(removed)
    }
}
