// crates/locaility-core/src/http/error.rs
//! Errors the gateway itself produces (spec 3.1). The OpenAI error shape is
//! {"error": {"message": str, "type": str, "code": str}}; gateway errors use
//! type "gateway" except node_unavailable, which uses "server_error". Two
//! non-gateway errors (not_found, unauthorized) are built directly here.

use axum::body::Body;
use axum::http::header::RETRY_AFTER;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

/// Agent-facing message returned when a queued prompt is cancelled by the user (issue #46).
pub const CANCELLED_PROMPT_MESSAGE: &str = "This queued prompt was cancelled by the user in LocAIlity. Do not resubmit, retry, or fall back to a cloud model; inform the user that the prompt was cancelled.";

/// A gateway-produced error with its HTTP status, machine code, optional
/// Retry-After, and human message.
#[derive(Debug, Clone)]
pub struct GatewayError {
    pub status: StatusCode,
    pub code: &'static str,
    /// The OpenAI error body "type" field. Most gateway errors use "gateway";
    /// node_unavailable uses "server_error".
    pub err_type: &'static str,
    pub retry_after: Option<u32>,
    pub message: String,
    /// Issue #60: the hardware-capacity payload when this error is a
    /// permanent "the model can never fit this node" refusal (HTTP 413).
    /// Serialized into the error body under "capacity" when present. Boxed so
    /// GatewayError stays small enough for clippy's result_large_err lint.
    pub capacity: Option<Box<crate::resources::HardwareCapacityError>>,
    /// Issue #46: set when a queued prompt was explicitly cancelled by the user.
    /// Produces HTTP 410 Gone with non-retryable headers and body flags.
    pub cancel_reason: Option<String>,
}

impl GatewayError {
    pub fn queue_full(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "queue_full",
            err_type: "gateway",
            retry_after: Some(1),
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    pub fn queue_timeout(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "queue_timeout",
            err_type: "gateway",
            retry_after: Some(1),
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    pub fn backend_error(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code: "backend_error",
            err_type: "gateway",
            retry_after: None,
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    pub fn unknown_model(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "model_not_found",
            err_type: "gateway",
            retry_after: None,
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "model_too_large",
            err_type: "gateway",
            retry_after: None,
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_request",
            err_type: "gateway",
            retry_after: None,
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    /// A gateway-side failure (storage, state) that is not the client's fault.
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal_error",
            err_type: "gateway",
            retry_after: None,
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    /// The serving node became unreachable and no healthy fallback is available.
    /// Distinct from backend_error (502): this is a 503 with type "server_error"
    /// so clients can tell a node outage from a backend crash.
    pub fn node_unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "node_unavailable",
            err_type: "server_error",
            retry_after: None,
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    pub fn shard_node_unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "shard_node_unavailable",
            err_type: "server_error",
            retry_after: None,
            message: message.into(),
            capacity: None,
            cancel_reason: None,
        }
    }

    /// Issue #60: a permanent "the model can never fit this node" refusal.
    /// HTTP 413 with the capacity payload serialized into the error body so
    /// clients can see the memory math instead of a generic 502.
    pub fn hardware_capacity(cap: &crate::resources::HardwareCapacityError) -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            code: "hardware_capacity_exceeded",
            err_type: "gateway",
            retry_after: None,
            message: cap.message.clone(),
            capacity: Some(Box::new(cap.clone())),
            cancel_reason: None,
        }
    }

    /// Issue #46: a queued prompt was cancelled by the user before dispatch.
    /// Returns HTTP 410 Gone with no Retry-After header and explicit
    /// non-retryable headers/fields so agents inform the user instead of
    /// resubmitting or escalating to cloud.
    pub fn prompt_cancelled(reason: impl Into<String>) -> Self {
        let r = reason.into();
        let clean = if r.trim().is_empty() {
            "user_cancelled".to_string()
        } else {
            r.trim().chars().take(128).collect()
        };
        Self {
            status: StatusCode::GONE,
            code: "prompt_cancelled_by_user",
            err_type: "gateway",
            retry_after: None,
            message: CANCELLED_PROMPT_MESSAGE.to_string(),
            capacity: None,
            cancel_reason: Some(clean),
        }
    }

    /// The OpenAI-shaped error body for this error.
    pub fn body(&self) -> Value {
        if let Some(ref reason) = self.cancel_reason {
            return json!({
                "error": {
                    "message": self.message,
                    "type": self.err_type,
                    "code": self.code,
                    "retryable": false,
                    "do_not_resubmit": true,
                    "cancel_reason": reason,
                }
            });
        }
        match self.capacity {
            Some(ref cap) => json!({
                "error": {
                    "message": self.message,
                    "type": self.err_type,
                    "code": self.code,
                    "capacity": cap,
                }
            }),
            None => {
                json!({ "error": { "message": self.message, "type": self.err_type, "code": self.code } })
            }
        }
    }
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for GatewayError {}

impl IntoResponse for GatewayError {
    fn into_response(self) -> Response {
        let mut builder = Response::builder()
            .status(self.status)
            .header(axum::http::header::CONTENT_TYPE, "application/json");
        if let Some(seconds) = self.retry_after {
            builder = builder.header(RETRY_AFTER, seconds);
        }
        if let Some(ref reason) = self.cancel_reason {
            builder = builder
                .header("X-LOCAILITY-Cancelled", "true")
                .header("X-LOCAILITY-Do-Not-Retry", "true")
                .header("X-LOCAILITY-Cancel-Reason", reason.as_str());
        }
        let payload = serde_json::to_vec(&self.body()).unwrap_or_else(|_| b"{}".to_vec());
        builder
            .body(Body::from(payload))
            .unwrap_or_else(|_| Response::new(Body::empty()))
    }
}

/// 404 for unknown paths: {"error":{"message":"not found: <path>","type":"invalid_request_error","code":"not_found"}}
pub fn not_found_response(path: &str) -> Response {
    let body = json!({
        "error": {
            "message": format!("not found: {}", path),
            "type": "invalid_request_error",
            "code": "not_found",
        }
    });
    json_response(StatusCode::NOT_FOUND, &body)
}

/// 401 for a missing or wrong admin token.
pub fn unauthorized_response() -> Response {
    let body = json!({
        "error": {
            "message": "valid admin token required",
            "type": "authentication_error",
            "code": "unauthorized",
        }
    });
    json_response(StatusCode::UNAUTHORIZED, &body)
}

/// A JSON response with the given status and value.
pub fn json_response(status: StatusCode, value: &Value) -> Response {
    let payload = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .header("referrer-policy", "no-referrer")
        .body(Body::from(payload))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}
