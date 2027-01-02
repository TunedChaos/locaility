// crates/locaility-server/src/events/events_admin.rs
//! Admin HTTP surface for the event system (issue #34): runtime webhook CRUD
//! (GET/POST /admin/webhooks, DELETE /admin/webhooks/{id}) and the
//! worker-to-coordinator event push endpoint (POST /admin/nodes/events).
//! Auth matches the rest of the admin API (admin bearer); worker pushes may
//! also arrive with a request signature verified against the configured node
//! keys. Secrets are referenced by env var name only and never echoed.

use std::sync::{LazyLock, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::{json, Value};

use crate::config::Config;
use crate::error::{json_response, not_found_response, unauthorized_response, GatewayError};
use crate::events::{self, EventFields};
use crate::events_io::RuntimeWebhook;
use crate::node_auth::parse_tokens;
use crate::node_transport::{self, ReplayCache};
use crate::state::AppState;

// ---------------------------------------------------------------------------
// Local JSON helpers (admin.rs's read_json/str_field are private)
// ---------------------------------------------------------------------------

/// Parse a JSON object body, rejecting empty or non-object payloads.
fn read_json(body: &Bytes) -> Result<Value, GatewayError> {
    if body.is_empty() {
        return Err(GatewayError::invalid_request("empty body"));
    }
    match crate::safe_json::parse_bounded_json_object(body, 1024 * 1024) {
        Ok(value) => Ok(value),
        Err(msg) if msg == "request body is not a JSON object" => {
            Err(GatewayError::invalid_request("body must be a JSON object"))
        }
        Err(e) => Err(GatewayError::invalid_request(format!(
            "invalid JSON body: {e}"
        ))),
    }
}

/// First non-empty string value for `key`, if any.
fn str_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Non-negative integer field, accepting whole-number floats too.
fn u64_field(body: &Value, key: &str) -> Option<u64> {
    match body.get(key) {
        Some(v) => v.as_u64().or_else(|| {
            v.as_f64()
                .filter(|f| f.fract() == 0.0 && *f >= 0.0)
                .map(|f| f as u64)
        }),
        None => None,
    }
}

// ---------------------------------------------------------------------------
// /admin/webhooks: runtime webhook CRUD
// ---------------------------------------------------------------------------

/// GET /admin/webhooks: every visible webhook plus delivery counters. Env var
/// NAMES are echoed; token and key values never are.
pub async fn webhooks_list(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (delivered, failed) = state.webhooks.counts();
    let hooks = state.webhooks.snapshot().await;
    json_response(
        StatusCode::OK,
        &json!({
            "webhooks": hooks,
            "delivered": delivered,
            "failed": failed,
        }),
    )
}

/// POST /admin/webhooks: add or replace a runtime webhook. The URL goes
/// through the same transport validation as node URLs (plaintext only on
/// loopback unless allow_plaintext), plus the issue #53 lockdowns: the host
/// must be loopback or in gateway.webhook_allowed_hosts, secret env vars
/// must be namespaced under LOCAILITY_WEBHOOK_, and ca_cert is rejected
/// (custom CA bundles belong in config.json). Static config webhooks are
/// not affected by these checks.
pub async fn webhook_add(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let body = match read_json(&body) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let hook = match webhook_from_body(&body) {
        Ok(h) => h,
        Err(e) => return e.into_response(),
    };
    if let Err(reason) = crate::http_security::validate_runtime_webhook_fields(
        hook.token_env.as_deref(),
        hook.signing_key_env.as_deref(),
        hook.ca_cert.as_deref(),
    ) {
        return GatewayError::invalid_request(reason).into_response();
    }
    let allowed_hosts = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .webhook_allowed_hosts
        .clone();
    if let Err(reason) = crate::http_security::validate_webhook_target_url(
        &hook.url,
        hook.allow_plaintext,
        &allowed_hosts,
    ) {
        return GatewayError::invalid_request(reason).into_response();
    }
    if state.webhooks.is_static(&hook.id) {
        return GatewayError::invalid_request(format!(
            "id '{}' belongs to a config webhook; edit the config instead",
            hook.id
        ))
        .into_response();
    }
    match state.webhooks.add(hook.clone()).await {
        Ok(()) => json_response(
            StatusCode::CREATED,
            &json!({"added": hook.id, "webhook": hook}),
        ),
        Err(reason) => GatewayError::invalid_request(reason).into_response(),
    }
}

/// Build a RuntimeWebhook from the request body, applying the same defaults
/// as the config loader (timeout 5s, cooldown 250ms).
fn webhook_from_body(body: &Value) -> Result<RuntimeWebhook, GatewayError> {
    let id =
        str_field(body, "id").ok_or_else(|| GatewayError::invalid_request("body has no \"id\""))?;
    let url = str_field(body, "url")
        .ok_or_else(|| GatewayError::invalid_request("body has no \"url\""))?;
    let events: Vec<String> = body
        .get("events")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let timeout_s = body
        .get("timeout_s")
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite() && *f > 0.0)
        .unwrap_or(5.0)
        .clamp(0.1, 120.0);
    Ok(RuntimeWebhook {
        id: id.to_string(),
        url: url.to_string(),
        events,
        token_env: str_field(body, "token_env").map(str::to_string),
        signing_key_env: str_field(body, "signing_key_env").map(str::to_string),
        allow_plaintext: body
            .get("allow_plaintext")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ca_cert: str_field(body, "ca_cert").map(str::to_string),
        timeout_s,
        cooldown_ms: u64_field(body, "cooldown_ms").unwrap_or(250),
    })
}

/// DELETE /admin/webhooks/{id}: remove a runtime webhook or disable a
/// config one. 404 when the id matches nothing.
pub async fn webhook_remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if !state.webhooks.remove(&id).await {
        return not_found_response(&format!("/admin/webhooks/{id}"));
    }
    json_response(StatusCode::OK, &json!({"removed": true, "id": id}))
}

// ---------------------------------------------------------------------------
// POST /admin/nodes/events: worker-to-coordinator event push
// ---------------------------------------------------------------------------

/// Replay protection for signed worker pushes (issue #34). Process-wide:
/// nonces are only reused within the skew window, and a duplicate push is
/// rejected rather than re-emitted.
static NODE_EVENT_REPLAY: LazyLock<Mutex<ReplayCache>> =
    LazyLock::new(|| Mutex::new(ReplayCache::default()));

/// Signing keys the coordinator accepts on worker pushes: every configured
/// node's `signing_key_env` (falling back to `token_env`), read at
/// verification time so key rotation needs no restart.
fn node_signing_keys(cfg: &Config) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for node in cfg.nodes.values() {
        let env = node
            .signing_key_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(node.token_env.as_str());
        if let Ok(raw) = std::env::var(env) {
            for key in parse_tokens(&raw) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
    }
    keys
}

/// Worker intake auth: a valid admin bearer, or a request signature verified
/// against the configured node keys. Reasons are logged, never keys or
/// signature values.
fn node_intake_authorized(state: &AppState, headers: &HeaderMap, uri: &Uri, body: &[u8]) -> bool {
    if crate::admin::authorized(state, headers) {
        return true;
    }
    if !node_transport::has_any_signature_header(headers) {
        return false;
    }
    let keys = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        node_signing_keys(&cfg)
    };
    if keys.is_empty() {
        return false;
    }
    let Some(pq) = uri.path_and_query() else {
        return false;
    };
    let mut cache = NODE_EVENT_REPLAY.lock().unwrap_or_else(|e| e.into_inner());
    let result = node_transport::verify_request_signature(
        "POST",
        pq.as_str(),
        body,
        headers,
        &keys,
        node_transport::DEFAULT_MAX_SKEW_S,
        node_transport::now_unix_s(),
        &mut cache,
    );
    if let Err(reason) = result {
        eprintln!("locaility: worker event push rejected: {reason}");
    }
    result.is_ok()
}

/// POST /admin/nodes/events: a worker reports lifecycle transitions or forwards
/// slot/task events. `node.draining`/`node.down` immediately mark the node
/// down; `node.ready`/`node.up` mark it healthy; `slot.*`/`task.*` events are
/// rebroadcast with `node` stamped and a fresh seq.
pub async fn node_events_intake(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    if !node_intake_authorized(&state, &headers, &uri, &body) {
        return unauthorized_response();
    }
    let body = match read_json(&body) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let Some(node) = str_field(&body, "node") else {
        return GatewayError::invalid_request("body has no \"node\"").into_response();
    };
    let Some(event_type) = str_field(&body, "type") else {
        return GatewayError::invalid_request("body has no \"type\"").into_response();
    };
    let reason = str_field(&body, "reason").unwrap_or("");
    let event = match event_type {
        events::NODE_DRAINING | events::NODE_DOWN => {
            let down_reason = if reason.is_empty() {
                "worker reported down"
            } else {
                reason
            };
            state.node_health.mark_node_down_now(node, down_reason);
            state.scheduler.mark_node_down(node);
            state.events.emit_fields(
                events::NODE_DOWN,
                EventFields::new().node(Some(node)),
                json!({"reported": event_type, "reason": reason}),
            )
        }
        events::NODE_READY | events::NODE_UP => {
            let ver = body
                .get("detail")
                .and_then(|d| d.get("version"))
                .and_then(Value::as_str)
                .or_else(|| str_field(&body, "version"));
            state.node_health.record_event_ok(node, ver);
            state.scheduler.mark_node_up(node);
            state.events.emit_fields(
                events::NODE_UP,
                EventFields::new().node(Some(node)),
                json!({"reported": event_type}),
            )
        }
        t if t.starts_with("slot.") || t.starts_with("task.") => state.events.emit_fields(
            t,
            EventFields::new()
                .slot(str_field(&body, "slot"))
                .node(Some(node))
                .model(str_field(&body, "model"))
                .task(str_field(&body, "task_id"))
                .request(str_field(&body, "request_id")),
            body.get("detail").cloned().unwrap_or(Value::Null),
        ),
        _ => {
            return GatewayError::invalid_request(format!(
                "unsupported node event type '{event_type}'"
            ))
            .into_response();
        }
    };
    json_response(
        StatusCode::OK,
        &json!({"accepted": true, "seq": event.seq, "type": event.event_type}),
    )
}
