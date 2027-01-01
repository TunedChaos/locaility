// gateway/src/protocols/helpers.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared protocol request validation, ID generation, backend error handling,
//! and SSE test helpers for Anthropic Messages and OpenAI Responses adapters.

use std::time::Instant;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
#[cfg(test)]
use bytes::BytesMut;
use serde_json::Value;

#[cfg(test)]
use super::{next_sse_data_line, sse_event, ChunkTranslator, SseLine};
use crate::error::GatewayError;
use crate::scheduler::Dispatch;
use crate::state::AppState;
use crate::usage::UsageRecord;

/// The backend reply could not be parsed: record a 502, release the slot,
/// and answer with the backend_error body (spec 3.1).
pub(super) async fn backend_unreachable(
    state: &AppState,
    record: &mut UsageRecord,
    dispatch: &Dispatch,
    started: Instant,
) -> Response {
    record.status = Some(StatusCode::BAD_GATEWAY.as_u16() as i64);
    record.outcome = Some("backend_error".to_string());
    record.latency_ms = Some(started.elapsed().as_millis() as i64);
    if let Some(m) = record.model.as_deref() {
        state.lb.record_error(&dispatch.slot_name, m);
    }
    state.usage.append(record.clone()).await;
    state.scheduler.release(&dispatch.slot_name);
    state.live.remove_slot(&dispatch.slot_name);
    GatewayError::backend_error(format!(
        "backend at {} could not be reached",
        dispatch.base_url
    ))
    .into_response()
}

/// The requested model of a protocol request: a present, non-empty string or
/// None. Shared validation for both adapters.
pub(crate) fn requested_model(req: &Value) -> Option<&str> {
    req.get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
}

/// Strip foreign provider reasoning/thought signature material from a native
/// protocol request before translation, when
/// gateway.sanitize_thought_signatures is enabled (issue #40).
pub(crate) fn sanitize_request_if_enabled(state: &AppState, req: &mut Value) {
    let enabled = state
        .config
        .read()
        .map(|c| c.gateway.sanitize_thought_signatures)
        .unwrap_or(true);
    if enabled {
        crate::sanitize::sanitize_request(req);
    }
}

/// A short unique id with the given prefix (clock nanos plus a counter).
pub(crate) fn make_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{prefix}_{nanos:x}{:04x}",
        COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff
    )
}

/// The "user" reporting agent of a protocol request: metadata.user_id (Anthropic)
/// or user (Responses), else None.
pub(crate) fn body_user(req: &Value) -> Option<String> {
    if let Some(user) = req
        .get("metadata")
        .and_then(|meta| meta.get("user_id"))
        .and_then(Value::as_str)
    {
        if !user.is_empty() {
            return Some(user.to_string());
        }
    }
    if let Some(user) = req.get("user").and_then(Value::as_str) {
        if !user.is_empty() {
            return Some(user.to_string());
        }
    }
    None
}

/// Test-only: drive a translator with fake OpenAI SSE chunks and collect the
/// events it emits.
#[cfg(test)]
pub(crate) fn collect_stream_events<T: ChunkTranslator>(
    mut translator: T,
    chunks: &[&str],
) -> Vec<Value> {
    let mut buf = BytesMut::new();
    let mut out = Vec::new();
    for chunk in chunks {
        buf.extend_from_slice(chunk.as_bytes());
        buf.extend_from_slice(b"\n");
        while let Some(SseLine::Data(payload)) = next_sse_data_line(&mut buf) {
            let obj: Value = serde_json::from_slice(&payload).unwrap();
            translator.translate_chunk(&obj, &mut out);
        }
    }
    translator.translate_done(&mut out);
    let mut parsed = BytesMut::from(out.as_slice());
    let mut events = Vec::new();
    while let Some(SseLine::Data(payload)) = next_sse_data_line(&mut parsed) {
        events.push(serde_json::from_slice(&payload).unwrap());
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_sse_lines_and_skips_non_data() {
        let mut buf = BytesMut::new();
        assert!(next_sse_data_line(&mut buf).is_none());
        buf.extend_from_slice(b"event: ping\r\ndata: {\"a\":1}\r\n\r\n");
        assert!(
            matches!(next_sse_data_line(&mut buf), Some(SseLine::Data(p)) if p == b"{\"a\":1}".to_vec())
        );
        assert!(next_sse_data_line(&mut buf).is_none());
        buf.extend_from_slice(b"data: [DONE]\n");
        assert!(matches!(next_sse_data_line(&mut buf), Some(SseLine::Done)));
        buf.extend_from_slice(b": keepalive\ndata:\ndata: tail");
        assert!(next_sse_data_line(&mut buf).is_none());
        buf.extend_from_slice(b"\n");
        assert!(
            matches!(next_sse_data_line(&mut buf), Some(SseLine::Data(p)) if p == b"tail".to_vec())
        );
    }

    #[test]
    fn formats_sse_events() {
        let named = sse_event(Some("message_start"), &json!({"type": "message_start"}));
        assert_eq!(
            String::from_utf8_lossy(&named),
            "event: message_start\ndata: {\"type\":\"message_start\"}\n\n"
        );
        let plain = sse_event(None, &json!({"type": "x"}));
        assert_eq!(
            String::from_utf8_lossy(&plain),
            "data: {\"type\":\"x\"}\n\n"
        );
    }

    #[test]
    fn validates_model_and_user() {
        assert_eq!(requested_model(&json!({"model": "m"})), Some("m"));
        assert_eq!(requested_model(&json!({"model": ""})), None);
        assert_eq!(requested_model(&json!({})), None);
        assert_eq!(
            body_user(&json!({"metadata": {"user_id": "u1"}})).as_deref(),
            Some("u1")
        );
        assert_eq!(body_user(&json!({"user": "u2"})).as_deref(), Some("u2"));
        assert_eq!(body_user(&json!({})), None);
    }
}
