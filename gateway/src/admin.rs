// gateway/src/admin.rs
//! Health, model list, and the /admin endpoints (spec 3.2 and 3.3).

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use std::net::SocketAddr;

use crate::clock;
use crate::config::Config;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;
use crate::usage::UsageRecord;

/// The kit version, from the root VERSION file (single source of truth).
pub const VERSION: &str = crate::kit::VERSION;

/// Minimum recommended admin token length for networked gateways.
pub const MIN_RECOMMENDED_TOKEN_LEN: usize = 16;

/// Read the trimmed admin token from the configured environment variable.
/// Empty or whitespace-only values are treated as unset.
pub(crate) fn configured_token(env_name: &str) -> Option<String> {
    std::env::var(env_name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// True when an admin token is configured (gateway.admin_token_env is set and non-empty).
pub(crate) fn token_required(state: &AppState) -> bool {
    let env_name = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .admin_token_env
        .clone();
    configured_token(&env_name).is_some()
}

/// Validate gateway bind host and admin auth before listening (issue #6).
/// Loopback binds require no token so single-machine installs keep working.
/// Non-loopback binds require a configured admin token unless
/// allow_insecure_lan is explicitly set. Returns an optional warning
/// message on Ok (for short tokens or insecure-LAN opt-in).
pub fn validate_gateway_auth(
    host: &str,
    token_env: &str,
    token: Option<&str>,
    allow_insecure_lan: bool,
) -> Result<Option<String>, String> {
    if crate::node::is_loopback_host(host) {
        return Ok(None);
    }
    let clean = token.map(str::trim).filter(|s| !s.is_empty());
    if let Some(tok) = clean {
        if tok.len() < MIN_RECOMMENDED_TOKEN_LEN {
            return Ok(Some(format!(
                "warning: {token_env} is shorter than {MIN_RECOMMENDED_TOKEN_LEN} characters; generate a stronger token for networked use"
            )));
        }
        return Ok(None);
    }
    if allow_insecure_lan {
        return Ok(Some(format!(
            "warning: binding locaility-gateway to non-loopback '{host}' without an admin token ({token_env}) because allow_insecure_lan is set"
        )));
    }
    Err(format!(
        "refusing to bind locaility-gateway to non-loopback '{host}' without an admin token ({token_env}) or --allow-insecure-lan"
    ))
}

/// Warn if a config file embeds a literal gateway.admin_token key instead of
/// referencing an environment variable via gateway.admin_token_env. Never
/// logs the token value.
pub fn check_config_for_plaintext_token(config_path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(config_path).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    let has_literal = val
        .get("gateway")
        .and_then(|g| g.get("admin_token"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if has_literal {
        Some(
            "warning: config.json contains a literal gateway.admin_token; move it to the environment variable named by gateway.admin_token_env and remove it from config.json".to_string()
        )
    } else {
        None
    }
}

/// Admin auth: when the env var named by gateway.admin_token_env is set,
/// require "Authorization: Bearer <token>" using constant-time comparison.
/// True only when an admin token is configured AND the caller supplied it.
pub(crate) fn has_valid_admin_token(state: &AppState, headers: &HeaderMap) -> bool {
    token_required(state) && authorized(state, headers)
}

pub(crate) fn authorized(state: &AppState, headers: &HeaderMap) -> bool {
    let env_name = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .admin_token_env
        .clone();
    let Some(expected) = configured_token(&env_name) else {
        return true;
    };
    let hdr = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    crate::node_auth::check_bearer(hdr, Some(expected.as_str()))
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

/// Parse a non-negative integer field; whole-number floats are accepted too.
fn int_field(body: &Value, key: &str) -> Option<i64> {
    match body.get(key) {
        Some(v) => v
            .as_i64()
            .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
            .filter(|n| *n >= 0),
        None => None,
    }
}

pub async fn health(State(state): State<AppState>) -> Response {
    let sharded_models = crate::sharding::view::build_public_sharded_models(&state);
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    let (queued, running) = state.scheduler.queued_and_running();
    json_response(
        StatusCode::OK,
        &json!({
            "status": "ok",
            "version": VERSION,
            "api_version": crate::schema::ADMIN_API_VERSION,
            "slots": cfg.slots.len(),
            "queued": queued,
            "running": running,
            "idle_timeout_s": cfg.gateway.idle_timeout_s,
            "nodes": cfg.nodes.len(),
            "sharded_models": sharded_models,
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
    let mut data: Vec<Value> = names
        .into_iter()
        .map(|name| {
            let (loaded, slot) = state.scheduler.model_location(&name);
            json!({"id": name, "object": "model", "owned_by": "local", "loaded": loaded, "slot": slot})
        })
        .collect();
    crate::pools::append_model_entries(&state, &mut data);
    json_response(StatusCode::OK, &json!({"object": "list", "data": data}))
}

pub async fn slots(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    let details = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        crate::model_display::model_display_map(&cfg)
    };
    let mut slots = state.scheduler.snapshot_slots();
    crate::model_display::attach_model_details(&mut slots, &details);
    json_response(
        StatusCode::OK,
        &json!({"slots": slots, "model_details": details}),
    )
}

/// GET /admin/nodes: the local host summary plus the health state of every
/// configured remote node (issue #2), enriched with routing metadata (tags,
/// weight, priority, enabled), the discovery source label ("static" or
/// "discovered") from issue #1, and the slot allowance, transport, and
/// security badges from issue #33. Same admin auth as /admin/slots.
pub async fn nodes(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    let (host, entries) = crate::node_view::build_nodes_payload(&state);
    json_response(StatusCode::OK, &json!({"host": host, "nodes": entries}))
}

/// POST /admin/nodes/discover: run a discovery pass now (issue #1): merge
/// nodes from the configured source into the live config, refresh the
/// scheduler's routing metadata and the health monitor, then probe the
/// configured seeds so the response carries current liveness. Same admin
/// auth as /admin/nodes. Discovery failures are 400s; a broken source never
/// takes the gateway down.
pub async fn nodes_discover(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    match crate::node_discovery::discover_into(&state) {
        Ok(outcome) => {
            let probes = crate::node_discovery::probe_seeds(&state).await;
            json_response(
                StatusCode::OK,
                &json!({
                    "discovery": outcome.to_json(),
                    "seeds": probes.iter().map(|p| json!({
                        "seed": p.seed,
                        "node": p.node,
                        "ok": p.ok,
                        "error": p.error,
                    })).collect::<Vec<_>>(),
                }),
            )
        }
        Err(e) => GatewayError::invalid_request(e).into_response(),
    }
}

/// GET /admin/resources: the reserve preset, the resolved reserves, and the
/// app-guard assessment (issue #22). Same admin auth as /admin/slots.
pub async fn resources(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    let _ = state; // the snapshot reads the state dir from the environment
    json_response(
        StatusCode::OK,
        &crate::resources::snapshot(&crate::resources::state_dir()),
    )
}

/// GET /admin/live: the live view of the slots that are running right now
/// (issue #17). Admin auth is enforced first (401); then live content is
/// served only when dashboard.live_content is on and, with an admin token
/// configured, the caller carries a valid one (issue #53: loopback no longer
/// bypasses the token); everyone else gets 403.
pub async fn live(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: ConnectInfo<SocketAddr>,
) -> Response {
    require_admin!(state, headers);
    let enabled = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .dashboard_live_content_enabled();
    let allowed = crate::live::is_live_allowed(
        enabled,
        peer.0.ip().is_loopback(),
        token_required(&state),
        has_valid_admin_token(&state, &headers),
    );
    if !allowed {
        return json_response(
            StatusCode::FORBIDDEN,
            &json!({"error": {"message": "live content is disabled or the caller is not allowed to see it", "type": "gateway", "code": "live_forbidden"}}),
        );
    }
    state
        .usage
        .reconcile_interrupted_completions(&state.queue_store);
    let (mut upcoming, mut interrupted) = state.queue_store.snapshot_json();
    let details = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        let d = crate::model_display::model_display_map(&cfg);
        crate::mode_display::enrich_queued_prompt_entries(&cfg, &mut upcoming, &d);
        crate::mode_display::enrich_queued_prompt_entries(&cfg, &mut interrupted, &d);
        d
    };
    let mut live_slots = state.live.snapshot();
    crate::model_display::attach_model_details(&mut live_slots, &details);
    json_response(
        StatusCode::OK,
        &json!({
            "enabled": enabled,
            "max_lines": state.live.max_lines(),
            "slots": live_slots,
            "upcoming": upcoming,
            "interrupted": interrupted,
            "model_details": details,
        }),
    )
}

pub async fn queue(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    // Merge the live scheduler snapshot with the persistent task holds and the
    // FIFO task queue, so one call shows what is running, what is claimed, and
    // what is blocked (issue #16). Each hold carries the node its slot lives
    // on (issue #51).
    let mut body = state.scheduler.snapshot_queue();
    let holds = crate::scheduler::attribute_holds_to_nodes(
        &state.scheduler,
        state.task_holds.list_holds().await.unwrap_or_default(),
    );
    let mut task_queue = state.task_holds.list_queue().await.unwrap_or_default();
    let details = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        crate::mode_display::enrich_task_queue_entries(&cfg, &mut task_queue);
        crate::model_display::model_display_map(&cfg)
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("holds".to_string(), json!(holds));
        obj.insert("task_queue".to_string(), json!(task_queue));
        obj.insert("model_details".to_string(), json!(details));
    }
    json_response(StatusCode::OK, &body)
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

/// POST /admin/usage/cloud (issue #18): record cloud-side token usage for one
/// task, so the dashboard can show recorded cloud tokens alongside local ones.
/// Body: {agent?, task_id, tokens_in, tokens_out, cached_tokens?, model?, tag?, reason?}.
pub async fn usage_cloud(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    require_admin!(state, headers);
    let body = match read_json(&body) {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let Some(task_id) = str_field(&body, "task_id") else {
        return GatewayError::invalid_request("body has no \"task_id\"").into_response();
    };
    let (Some(tokens_in), Some(tokens_out)) = (
        int_field(&body, "tokens_in"),
        int_field(&body, "tokens_out"),
    ) else {
        return GatewayError::invalid_request("body has no \"tokens_in\"/\"tokens_out\"")
            .into_response();
    };
    // Cached tokens are a subset of the input tokens; clamp to keep rows honest.
    let cached_tokens = int_field(&body, "cached_tokens")
        .unwrap_or(0)
        .min(tokens_in);
    let escalation = body
        .get("escalation")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let record = crate::usage::CloudUsageRecord {
        ts: Some(clock::utc_now_iso()),
        agent: Some(str_field(&body, "agent").unwrap_or("unknown").to_string()),
        task_id: Some(task_id.to_string()),
        model: str_field(&body, "model").map(str::to_string),
        tag: str_field(&body, "tag").map(str::to_string),
        tokens_in,
        tokens_out,
        cached_tokens,
        reason: str_field(&body, "reason").map(str::to_string),
        escalation,
    };
    let echo = json!({
        "ts": record.ts, "agent": record.agent, "task_id": record.task_id,
        "model": record.model, "tag": record.tag, "tokens_in": tokens_in,
        "tokens_out": tokens_out, "cached_tokens": cached_tokens, "reason": record.reason,
        "escalation": escalation,
    });
    state.usage.append_cloud(record).await;
    state.queue_store.mark_interrupted_task_complete(task_id);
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
    if body.get("cooperative").and_then(Value::as_bool) == Some(true) {
        let caller = crate::contention::Caller::from_body(&body);
        return match state
            .scheduler
            .admin_unload_cooperative(
                str_field(&body, "model"),
                str_field(&body, "slot"),
                all,
                &caller,
            )
            .await
        {
            Ok((entries, kept)) => {
                for entry in &entries {
                    if let Some(name) = entry.get("name").and_then(Value::as_str) {
                        if entry.get("model").is_none_or(Value::is_null) {
                            state.live.remove_slot(name);
                        }
                    }
                }
                json_response(
                    StatusCode::OK,
                    &json!({"slots": entries, "kept": kept, "cooperative": true}),
                )
            }
            Err(e) => e.into_response(),
        };
    }
    match state
        .scheduler
        .admin_unload(str_field(&body, "model"), str_field(&body, "slot"), all)
        .await
    {
        Ok(entries) => {
            for entry in &entries {
                if let Some(name) = entry.get("name").and_then(Value::as_str) {
                    state.live.remove_slot(name);
                }
            }
            if all {
                state.live.clear_done();
            }
            json_response(StatusCode::OK, &json!({"slots": entries}))
        }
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
    let profiles_changed =
        old.model_profiles != new.model_profiles || old.profile_posture != new.profile_posture;
    let router_changed = old.router != new.router;
    let slot_key = |c: &Config| -> Vec<(String, f64)> {
        c.slots
            .iter()
            .map(|s| (s.name.clone(), s.memory_gib))
            .collect()
    };
    let restart_needed = slot_key(old) != slot_key(new)
        || old.gateway.port != new.gateway.port
        || old.gateway.host != new.gateway.host;
    json!({"added": added, "removed": removed, "changed": changed, "profiles_changed": profiles_changed, "router_changed": router_changed, "restart_needed": restart_needed})
}

/// Reload the config from disk, apply it to live state, and re-sync the
/// subsystems that mirror config values. Returns the diff summary. Shared by
/// POST /admin/reload and the SIGHUP handler (issue #34).
pub(crate) async fn reload_from_disk(state: &AppState) -> Result<Value, String> {
    let Some(path) = state.config_path.clone() else {
        return Err("gateway was started without a config file".to_string());
    };
    let new = Config::load(&path)?;
    let result = {
        let mut cfg = state.config.write().unwrap_or_else(|e| e.into_inner());
        let result = diff_configs(&cfg, &new);
        cfg.runtime = new.runtime;
        cfg.models = new.models;
        cfg.pools = new.pools;
        cfg.defaults = new.defaults;
        cfg.server_bin = new.server_bin;
        cfg.server_args = new.server_args;
        cfg.python = new.python;
        cfg.nice = new.nice;
        cfg.threads = new.threads;
        cfg.load_timeout = new.load_timeout;
        cfg.start_timeout = new.start_timeout;
        cfg.busy_timeout = new.busy_timeout;
        cfg.no_gpu_pinning = new.no_gpu_pinning;
        cfg.tensor_split = new.tensor_split;
        cfg.default_model = new.default_model;
        cfg.nodes = new.nodes;
        cfg.discovery = new.discovery;
        cfg.webhooks = new.webhooks;
        cfg.resources = new.resources;
        cfg.bench = new.bench;
        cfg.router = new.router;
        cfg.gateway.queue_timeout_s = new.gateway.queue_timeout_s;
        cfg.gateway.max_queue = new.gateway.max_queue;
        cfg.gateway.load_timeout_s = new.gateway.load_timeout_s;
        cfg.gateway.forward_auth = new.gateway.forward_auth;
        cfg.gateway.idle_timeout_s = new.gateway.idle_timeout_s;
        cfg.gateway.idle_check_interval_s = new.gateway.idle_check_interval_s;
        cfg.gateway.secret_guard = new.gateway.secret_guard;
        cfg.gateway.sanitize_thought_signatures = new.gateway.sanitize_thought_signatures;
        cfg.gateway.cloud_input_usd_per_1m = new.gateway.cloud_input_usd_per_1m;
        cfg.gateway.cloud_output_usd_per_1m = new.gateway.cloud_output_usd_per_1m;
        cfg.gateway.task_hold_expiry_s = new.gateway.task_hold_expiry_s;
        cfg.gateway.task_crash_grace_s = new.gateway.task_crash_grace_s;
        cfg.gateway.task_heartbeat_expiry_s = new.gateway.task_heartbeat_expiry_s;
        cfg.gateway.task_queue_grace_s = new.gateway.task_queue_grace_s;
        cfg.gateway.task_fix_round_cap = new.gateway.task_fix_round_cap;
        cfg.gateway.allowed_hosts = new.gateway.allowed_hosts;
        cfg.gateway.webhook_allowed_hosts = new.gateway.webhook_allowed_hosts;
        cfg.gateway.node_health_interval_s = new.gateway.node_health_interval_s;
        cfg.gateway.node_health_timeout_s = new.gateway.node_health_timeout_s;
        cfg.gateway.node_failure_threshold = new.gateway.node_failure_threshold;
        cfg.gateway.load_balancing = new.gateway.load_balancing.clone();
        cfg.gateway.loop_guard = new.gateway.loop_guard;
        cfg.gateway.lan = new.gateway.lan;
        cfg.dashboard = new.dashboard;
        cfg.model_profiles = new.model_profiles;
        cfg.profile_posture = new.profile_posture;
        result
    };
    state.lb.update_config(new.gateway.load_balancing);
    crate::lb::seed_from_usage_db(state);
    // Issue #2: keep the node health monitor in step with the new config so
    // /admin/nodes is accurate right away, even with polling disabled.
    let nodes = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .nodes
        .clone();
    state.node_health.sync_config(&nodes);
    // Issue #1: the reload may have changed the discovery settings. When the
    // new mode is not "static", re-run discovery (merges nodes, refreshes the
    // scheduler's routing metadata, re-syncs the health monitor); otherwise
    // just refresh the mirrored node routing from the copied config.
    let discovery_mode = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .discovery
        .mode
        .clone();
    if discovery_mode != "static" {
        if let Err(e) = crate::node_discovery::discover_into(state) {
            eprintln!("locaility-gateway: post-reload discovery failed: {e}");
        }
    } else {
        state.scheduler.sync_node_meta();
    }
    state.controller.reset().await;
    let state_dir = path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(crate::resources::state_dir);
    state.lan_runtime.reconcile(state, &state_dir).await;
    state.scheduler.wake();
    Ok(result)
}

pub async fn reload(State(state): State<AppState>, headers: HeaderMap) -> Response {
    require_admin!(state, headers);
    match reload_from_disk(&state).await {
        Ok(result) => json_response(StatusCode::OK, &result),
        Err(e) => GatewayError::invalid_request(e).into_response(),
    }
}

#[cfg(test)]
mod auth_tests {
    use super::*;

    #[test]
    fn validate_gateway_auth_enforces_network_defaults() {
        assert_eq!(
            validate_gateway_auth("127.0.0.1", "LOCAILITY_ADMIN_TOKEN", None, false),
            Ok(None)
        );
        assert_eq!(
            validate_gateway_auth("::1", "LOCAILITY_ADMIN_TOKEN", None, false),
            Ok(None)
        );
        assert_eq!(
            validate_gateway_auth("localhost", "LOCAILITY_ADMIN_TOKEN", None, false),
            Ok(None)
        );
        let err =
            validate_gateway_auth("0.0.0.0", "LOCAILITY_ADMIN_TOKEN", None, false).unwrap_err();
        assert!(err.contains("refusing to bind"));
        assert!(err.contains("LOCAILITY_ADMIN_TOKEN"));
        assert!(
            validate_gateway_auth("0.0.0.0", "LOCAILITY_ADMIN_TOKEN", Some("   "), false).is_err()
        );
        assert_eq!(
            validate_gateway_auth(
                "0.0.0.0",
                "LOCAILITY_ADMIN_TOKEN",
                Some("0123456789abcdef0123456789abcdef"),
                false
            ),
            Ok(None)
        );
        let warn =
            validate_gateway_auth("0.0.0.0", "LOCAILITY_ADMIN_TOKEN", Some("shorttok"), false)
                .unwrap()
                .unwrap();
        assert!(warn.contains("shorter than"));
        assert!(!warn.contains("shorttok"));
        let warn = validate_gateway_auth("0.0.0.0", "LOCAILITY_ADMIN_TOKEN", None, true)
            .unwrap()
            .unwrap();
        assert!(warn.contains("allow_insecure_lan"));
    }

    #[test]
    fn plaintext_token_in_config_warns_without_leaking_value() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-admin-cfg");
        let p = dir.join("config.json");
        std::fs::write(&p, r#"{"gateway":{"admin_token":"super-secret-value"}}"#).unwrap();
        let warn = check_config_for_plaintext_token(&p).unwrap();
        assert!(warn.contains("admin_token_env"));
        assert!(!warn.contains("super-secret-value"));
        std::fs::write(
            &p,
            r#"{"gateway":{"admin_token_env":"LOCAILITY_ADMIN_TOKEN"}}"#,
        )
        .unwrap();
        assert!(check_config_for_plaintext_token(&p).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
