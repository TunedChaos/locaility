// gateway/src/admin_queue.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin endpoints for queued prompt cancellation (issue #46) and crash-recovered
//! interrupted prompt dismissal (issue #45).

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::admin::authorized;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::scheduler::CancelResult;
use crate::state::AppState;

const DEFAULT_CANCEL_REASON: &str = "user_cancelled";

fn parse_cancel_reason(body: &Bytes) -> Result<String, GatewayError> {
    if body.is_empty() {
        return Ok(DEFAULT_CANCEL_REASON.to_string());
    }
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| GatewayError::invalid_request("request body is not valid JSON"))?;
    if !val.is_object() {
        return Err(GatewayError::invalid_request(
            "request body must be a JSON object",
        ));
    }
    let reason = val
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_CANCEL_REASON);
    Ok(reason.chars().take(128).collect())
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

/// POST /admin/queue/{request_id}/dismiss: dismiss a crash-recovered
/// interrupted prompt from the queue store (issue #45).
pub async fn queue_dismiss(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.queue_store.dismiss_interrupted(&request_id) {
        Ok(true) => json_response(
            StatusCode::OK,
            &json!({
                "dismissed": true,
                "request_id": request_id,
            }),
        ),
        Ok(false) => json_response(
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
}
