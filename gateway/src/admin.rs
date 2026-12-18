// gateway/src/admin.rs
//! Health, model list, and the /admin endpoints (spec 3.2 and 3.3).

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::clock;
use crate::config::Config;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;
use crate::usage::UsageRecord;

/// The kit version, from the root VERSION file (single source of truth).
pub const VERSION: &str = crate::kit::VERSION;

/// True when an admin token is configured (gateway.admin_token_env is set and non-empty).
pub(crate) fn token_required(state: &AppState) -> bool {
    let env_name = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .admin_token_env
        .clone();
    std::env::var(&env_name)
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

/// Admin auth: when the env var named by gateway.admin_token_env is set,
/// require "Authorization: Bearer <token>".
pub(crate) fn authorized(state: &AppState, headers: &HeaderMap) -> bool {
    let env_name = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .admin_token_env
        .clone();
    let expected = match std::env::var(&env_name) {
        Ok(v) if !v.is_empty() => v,
        _ => return true,
    };
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|tok| tok.trim() == expected)
}

macro_rules! require_admin {
    ($state:expr, $headers:expr) => {
        if !authorized(&$state, &$headers) {
            return unauthorized_response();
        }
    };
}

/// Parse a JSON object body the same way the proxy does.
fn read_json(body: &Bytes) -> Result<Value, GatewayError> {
    if body.is_empty() {
        return Err(GatewayError::invalid_request("empty request body"));
    }
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| GatewayError::invalid_request("request body is not valid JSON"))?;
    if !value.is_object() {
        return Err(GatewayError::invalid_request(
            "request body is not a JSON object",
        ));
    }
    Ok(value)
}

fn str_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub async fn health(State(state): State<AppState>) -> Response {
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    json_response(
        StatusCode::OK,
        &json!({
            "status": "ok",
            "version": VERSION,
            "slots": cfg.slots.len(),
            "queued": state.scheduler.total_queued(),
            "idle_timeout_s": cfg.gateway.idle_timeout_s,
        }),
    )
}

pub async fn models(State(state): State<AppState>) -> Response {
    let names: Vec<String> = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .models
        .keys()
        .cloned()
        .collect();
    let data: Vec<Value> = names
        .into_iter()
        .map(|name| {
            let (loaded, slot) = state.scheduler.model_location(&name);
            json!({"id": name, "object": "model", "owned_by": "local", "loaded": loaded, "slot": slot})
        })
        .collect();
    json_response(StatusCode::OK, &json!({"object": "list", "data": data}))
}

pub async fn slots(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    json_response(
        StatusCode::OK,
        &json!({"slots": state.scheduler.snapshot_slots()}),
    )
}

pub async fn queue(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    json_response(StatusCode::OK, &state.scheduler.snapshot_queue())
}

#[derive(serde::Deserialize)]
pub struct UsageQuery {
    since: Option<String>,
    group_by: Option<String>,
}

pub async fn usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<UsageQuery>,
) -> Response {
    require_admin!(state, headers);
    let since = q.since.as_deref().and_then(clock::parse_since);
    let group_by = q.group_by.unwrap_or_else(|| "model".to_string());
    let (in_rate, out_rate) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.gateway.cloud_input_usd_per_1m,
            cfg.gateway.cloud_output_usd_per_1m,
        )
    };
    json_response(
        StatusCode::OK,
        &state
            .usage
            .report_with_rates(since, &group_by, in_rate, out_rate)
            .await,
    )
}

pub async fn usage_skip(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    require_admin!(state, headers);
    let body = match read_json(&body) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let Some(reason) = str_field(&body, "reason") else {
        return GatewayError::invalid_request("body has no \"reason\"").into_response();
    };
    let record = UsageRecord {
        ts: Some(clock::utc_now_iso()),
        kind: "skip".to_string(),
        agent: Some(str_field(&body, "agent").unwrap_or("unknown").to_string()),
        tag: str_field(&body, "tag").map(str::to_string),
        model: str_field(&body, "model").map(str::to_string),
        reason: Some(reason.to_string()),
        ..UsageRecord::default()
    };
    let echo = json!({
        "ts": record.ts, "kind": "skip", "agent": record.agent, "tag": record.tag,
        "model": record.model, "reason": record.reason,
    });
    state.usage.append(record).await;
    json_response(StatusCode::CREATED, &json!({"recorded": echo}))
}

pub async fn load(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    require_admin!(state, headers);
    let body = match read_json(&body) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let Some(model) = str_field(&body, "model") else {
        return GatewayError::invalid_request("body has no \"model\"").into_response();
    };
    match state
        .scheduler
        .admin_load(model, str_field(&body, "slot"))
        .await
    {
        Ok(entry) => json_response(StatusCode::OK, &entry),
        Err(e) => e.into_response(),
    }
}

pub async fn unload(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    require_admin!(state, headers);
    let body = match read_json(&body) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let all = body.get("all").and_then(Value::as_bool).unwrap_or(false);
    match state
        .scheduler
        .admin_unload(str_field(&body, "model"), str_field(&body, "slot"), all)
        .await
    {
        Ok(entries) => json_response(StatusCode::OK, &json!({"slots": entries})),
        Err(e) => e.into_response(),
    }
}

/// Compare old and new configs; returns the /admin/reload body.
pub fn diff_configs(old: &Config, new: &Config) -> Value {
    let old_names: BTreeSet<&String> = old.models.keys().collect();
    let new_names: BTreeSet<&String> = new.models.keys().collect();
    let added: Vec<&String> = new_names.difference(&old_names).copied().collect();
    let removed: Vec<&String> = old_names.difference(&new_names).copied().collect();
    let changed: Vec<&String> = new
        .models
        .iter()
        .filter(|(k, v)| old.models.get(*k).is_some_and(|o| o.raw != v.raw))
        .map(|(k, _)| k)
        .collect();
    let slot_key = |c: &Config| -> Vec<(String, f64)> {
        c.slots
            .iter()
            .map(|s| (s.name.clone(), s.memory_gib))
            .collect()
    };
    let restart_needed = slot_key(old) != slot_key(new)
        || old.gateway.port != new.gateway.port
        || old.gateway.host != new.gateway.host;
    json!({"added": added, "removed": removed, "changed": changed, "restart_needed": restart_needed})
}

pub async fn reload(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    let Some(path) = state.config_path.clone() else {
        return GatewayError::invalid_request("gateway was started without a config file")
            .into_response();
    };
    let new = match Config::load(&path) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let result = {
        let mut cfg = state.config.write().unwrap_or_else(|e| e.into_inner());
        let result = diff_configs(&cfg, &new);
        cfg.models = new.models;
        cfg.defaults = new.defaults;
        cfg.server_bin = new.server_bin;
        cfg.server_args = new.server_args;
        cfg.python = new.python;
        cfg.threads = new.threads;
        cfg.load_timeout = new.load_timeout;
        cfg.nodes = new.nodes;
        cfg.gateway.queue_timeout_s = new.gateway.queue_timeout_s;
        cfg.gateway.max_queue = new.gateway.max_queue;
        cfg.gateway.load_timeout_s = new.gateway.load_timeout_s;
        cfg.gateway.forward_auth = new.gateway.forward_auth;
        cfg.gateway.idle_timeout_s = new.gateway.idle_timeout_s;
        cfg.gateway.idle_check_interval_s = new.gateway.idle_check_interval_s;
        cfg.gateway.secret_guard = new.gateway.secret_guard;
        cfg.gateway.cloud_input_usd_per_1m = new.gateway.cloud_input_usd_per_1m;
        cfg.gateway.cloud_output_usd_per_1m = new.gateway.cloud_output_usd_per_1m;
        result
    };
    state.controller.reset().await;
    state.scheduler.wake();
    json_response(StatusCode::OK, &result)
}
