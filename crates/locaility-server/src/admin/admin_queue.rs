// crates/locaility-server/src/admin/admin_queue.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin endpoints for queued prompt cancellation (issue #46) and crash-recovered
//! interrupted prompt dismissal and retry (issue #45).

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::admin::authorized;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::queue_store::{BulkDismissTarget, DismissSingleOutcome};
use crate::scheduler::CancelResult;
use crate::state::AppState;

#[path = "admin_queue_retry.rs"]
mod retry;
pub use retry::{queue_retry, queue_retry_batch};

const DEFAULT_CANCEL_REASON: &str = "user_cancelled";
pub(super) const MAX_QUEUE_ADMIN_BODY_BYTES: usize = 256 * 1024;

fn parse_cancel_reason(body: &Bytes) -> Result<String, GatewayError> {
    if body.is_empty() {
        return Ok(DEFAULT_CANCEL_REASON.to_string());
    }
    let val: Value = crate::safe_json::parse_bounded_json_object(body, MAX_QUEUE_ADMIN_BODY_BYTES)
        .map_err(GatewayError::invalid_request)?;
    let reason = val
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_CANCEL_REASON);
    Ok(reason.chars().take(128).collect())
}

pub fn parse_batch_dismiss_body(body: &Bytes) -> Result<BulkDismissTarget, GatewayError> {
    let val: Value = crate::safe_json::parse_bounded_json_object(body, MAX_QUEUE_ADMIN_BODY_BYTES)
        .map_err(GatewayError::invalid_request)?;
    let Some(obj) = val.as_object() else {
        return Err(GatewayError::invalid_request(
            "request body must be a JSON object",
        ));
    };
    let all = obj.get("all").and_then(Value::as_bool).unwrap_or(false);
    let ids: Vec<String> = match obj.get("request_ids") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(GatewayError::invalid_request(
                        "request_ids entries must be non-empty strings",
                    ));
                };
                if !out.iter().any(|existing| existing == s) {
                    out.push(s.to_string());
                }
            }
            out
        }
        _ => {
            return Err(GatewayError::invalid_request(
                "request_ids must be an array of strings",
            ));
        }
    };
    if all && !ids.is_empty() {
        return Err(GatewayError::invalid_request(
            "specify either {\"all\": true} or {\"request_ids\": [...]}, not both",
        ));
    }
    if all {
        return Ok(BulkDismissTarget::All);
    }
    if ids.is_empty() {
        return Err(GatewayError::invalid_request(
            "specify {\"all\": true} or a non-empty \"request_ids\" array",
        ));
    }
    Ok(BulkDismissTarget::Ids(ids))
}

/// POST /admin/queue/{request_id}/cancel: cancel a queued prompt before dispatch
/// (issue #46). Returns 200 on success, 409 Conflict (`prompt_already_running`)
/// once the prompt has already started generating, or 404 when no matching
/// queued or running prompt exists.
pub async fn queue_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let reason = match parse_cancel_reason(&body) {
        Ok(r) => r,
        Err(err) => return axum::response::IntoResponse::into_response(err),
    };
    match state.scheduler.cancel_queued(&request_id, &reason) {
        CancelResult::Cancelled { model } => {
            state.queue_store.remove(&request_id);
            json_response(
                StatusCode::OK,
                &json!({
                    "cancelled": true,
                    "request_id": request_id,
                    "model": model,
                    "reason": reason,
                }),
            )
        }
        CancelResult::AlreadyRunning => json_response(
            StatusCode::CONFLICT,
            &json!({
                "error": {
                    "message": "prompt has already started running and cannot be cancelled via queue cancel",
                    "type": "gateway",
                    "code": "prompt_already_running",
                },
                "request_id": request_id,
            }),
        ),
        CancelResult::NotFound => json_response(
            StatusCode::NOT_FOUND,
            &json!({
                "error": {
                    "message": format!("no queued prompt with request_id '{request_id}'"),
                    "type": "invalid_request_error",
                    "code": "not_found",
                },
                "request_id": request_id,
            }),
        ),
    }
}

/// POST /admin/queue/{request_id}/dismiss: dismiss one crash-recovered
/// interrupted prompt (`200`, `409 prompt_retrying` while retrying, or `404`).
pub async fn queue_dismiss(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.queue_store.dismiss_interrupted_checked(&request_id) {
        Ok(DismissSingleOutcome::Dismissed) => json_response(
            StatusCode::OK,
            &json!({
                "dismissed": true,
                "request_id": request_id,
            }),
        ),
        Ok(DismissSingleOutcome::CurrentlyRetrying) => json_response(
            StatusCode::CONFLICT,
            &json!({
                "error": {
                    "message": "interrupted prompt is currently retrying and cannot be dismissed until the retry finishes",
                    "type": "gateway",
                    "code": "prompt_retrying",
                },
                "request_id": request_id,
            }),
        ),
        Ok(DismissSingleOutcome::NotFound) => json_response(
            StatusCode::NOT_FOUND,
            &json!({
                "error": {
                    "message": format!("no interrupted prompt with request_id '{request_id}'"),
                    "type": "invalid_request_error",
                    "code": "not_found",
                },
                "request_id": request_id,
            }),
        ),
        Err(err) => {
            axum::response::IntoResponse::into_response(GatewayError::internal(err.to_string()))
        }
    }
}

/// POST /admin/queue/dismiss: atomically dismiss selected or all non-retrying
/// crash-recovered interrupted prompts (`{"all": true}` or `{"request_ids": [...]}`).
pub async fn queue_dismiss_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let target = match parse_batch_dismiss_body(&body) {
        Ok(t) => t,
        Err(err) => return axum::response::IntoResponse::into_response(err),
    };
    match state.queue_store.dismiss_interrupted_batch(&target) {
        Ok(res) => json_response(
            StatusCode::OK,
            &json!({
                "dismissed": res.dismissed_ids.len(),
                "request_ids": res.dismissed_ids,
                "skipped_retrying": res.skipped_retrying,
            }),
        ),
        Err(err) => {
            axum::response::IntoResponse::into_response(GatewayError::internal(err.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cancel_reason_defaults_and_trims() {
        assert_eq!(
            parse_cancel_reason(&Bytes::new()).unwrap(),
            "user_cancelled"
        );
        assert_eq!(
            parse_cancel_reason(&Bytes::from_static(b"{}")).unwrap(),
            "user_cancelled"
        );
        assert_eq!(
            parse_cancel_reason(&Bytes::from_static(br#"{"reason":"  wrong prompt  "}"#)).unwrap(),
            "wrong prompt"
        );
        assert!(parse_cancel_reason(&Bytes::from_static(b"[]")).is_err());
        assert!(parse_cancel_reason(&Bytes::from_static(b"not json")).is_err());
    }

    #[test]
    fn parse_batch_dismiss_validates_all_and_request_ids() {
        assert!(matches!(
            parse_batch_dismiss_body(&Bytes::from_static(br#"{"all":true}"#)).unwrap(),
            BulkDismissTarget::All
        ));
        match parse_batch_dismiss_body(&Bytes::from_static(br#"{"request_ids":["a"," b "]}"#))
            .unwrap()
        {
            BulkDismissTarget::Ids(ids) => {
                assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);
            }
            _ => panic!("expected Ids"),
        }
        assert!(parse_batch_dismiss_body(&Bytes::from_static(b"{}")).is_err());
        assert!(parse_batch_dismiss_body(&Bytes::from_static(br#"{"request_ids":[]}"#)).is_err());
        assert!(parse_batch_dismiss_body(&Bytes::from_static(
            br#"{"all":true,"request_ids":["a"]}"#
        ))
        .is_err());
    }

    #[test]
    fn parse_queue_admin_bodies_enforce_bounded_json_limits() {
        let oversized = format!(r#"{{"all":true,"pad":"{}"}}"#, "x".repeat(300 * 1024));
        assert!(parse_batch_dismiss_body(&Bytes::from(oversized.clone())).is_err());
        assert!(parse_cancel_reason(&Bytes::from(oversized)).is_err());
    }
}
