// crates/locaility-server/src/lan/forwarder.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: local loopback `/v1/*` forwarder so fixed-URL external agent
//! harnesses transparently route over the pinned `locaility-lan-v1` coordinator
//! channel with trusted failover and `X-Locaility-Lan-Hop` loop prevention.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::lan::client_store::{ClientCoordinatorStore, SelectionMode};
use crate::lan::failover::{execute_encrypted_with_failover, FailoverOutcome};
use crate::state::AppState;

pub const HEADER_LAN_HOP: &str = "x-locaility-lan-hop";

fn now_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn state_dir_for(state: &AppState) -> std::path::PathBuf {
    state
        .config_path
        .as_ref()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(crate::resources::state_dir)
}

pub async fn forward_v1_outcome(
    state_dir: &Path,
    method: &str,
    path: &str,
    headers: &HeaderMap,
    body_json: Option<&Value>,
) -> Option<Result<FailoverOutcome, String>> {
    if headers.contains_key(HEADER_LAN_HOP) {
        return None;
    }
    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    if store.mode == SelectionMode::Local || store.trusted.is_empty() {
        return None;
    }

    let mut fwd_hdrs: Vec<(&str, String)> = vec![("X-Locaility-Lan-Hop", "1".to_string())];
    for (k, v) in headers {
        let ks = k.as_str();
        if (ks.starts_with("x-locaility-") || ks == "accept" || ks == "idempotency-key")
            && ks != HEADER_LAN_HOP
        {
            if let Ok(vs) = v.to_str() {
                fwd_hdrs.push((ks, vs.to_string()));
            }
        }
    }

    let prev_sticky = store.sticky_target_id.clone();
    let res = execute_encrypted_with_failover(
        &mut store,
        method,
        path,
        &fwd_hdrs,
        body_json,
        now_unix_s(),
    )
    .await;
    if store.sticky_target_id != prev_sticky {
        let _ = store.save(state_dir);
    }
    Some(res)
}

#[cfg(test)]
pub async fn forward_v1_from_state_dir(
    state_dir: &Path,
    method: &str,
    path: &str,
    headers: &HeaderMap,
    raw_body: &[u8],
) -> Option<(u16, Value)> {
    let parsed = if raw_body.is_empty() {
        None
    } else {
        Some(crate::safe_json::parse_bounded_json_object(raw_body, 1024 * 1024).ok()?)
    };
    let res = forward_v1_outcome(state_dir, method, path, headers, parsed.as_ref()).await?;
    match res {
        Ok(out) => Some((out.status, out.body)),
        Err(e) => Some((
            503,
            json!({
                "error": {
                    "code": "no_trusted_coordinator_available",
                    "message": e,
                    "type": "server_error"
                }
            }),
        )),
    }
}

/// Hook at the top of `proxy::proxy`: when the user has selected a remote
/// trusted coordinator in `client_coordinator.json`, forward `/v1/*` traffic
/// over the pinned `locaility-lan-v1` encrypted channel so static-URL external
/// harnesses stay on the selected coordinator automatically.
pub async fn maybe_forward_proxy_request(
    state: &AppState,
    method: &str,
    path: &str,
    headers: &HeaderMap,
    body_json: Option<&Value>,
) -> Option<Response> {
    let sdir = state_dir_for(state);
    let outcome = forward_v1_outcome(&sdir, method, path, headers, body_json).await?;
    match outcome {
        Ok(out) => {
            let status = StatusCode::from_u16(out.status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut resp = Response::new(Body::from(out.raw_bytes));
            *resp.status_mut() = status;
            for (k, v) in &out.headers {
                if matches!(
                    k.as_str(),
                    "content-length" | "transfer-encoding" | "connection"
                ) {
                    continue;
                }
                if let (Ok(hn), Ok(hv)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(v),
                ) {
                    resp.headers_mut().insert(hn, hv);
                }
            }
            if !resp.headers().contains_key("content-type") {
                resp.headers_mut().insert(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
            }
            if let Ok(hv) = HeaderValue::from_str(&out.served_by_id) {
                resp.headers_mut()
                    .insert(HeaderName::from_static("x-locaility-coordinator"), hv);
            }
            if out.failed_over {
                resp.headers_mut().insert(
                    HeaderName::from_static("x-locaility-failover"),
                    HeaderValue::from_static("coordinator"),
                );
            }
            Some(resp)
        }
        Err(msg) => {
            let code = if msg.contains("coordinator_key_changed") {
                "coordinator_key_changed"
            } else {
                "no_trusted_coordinator_available"
            };
            let payload = json!({
                "error": {
                    "code": code,
                    "message": msg,
                    "type": "server_error"
                }
            });
            Some((StatusCode::SERVICE_UNAVAILABLE, axum::Json(payload)).into_response())
        }
    }
}
