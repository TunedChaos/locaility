// crates/locaility-server/src/admin/admin_reload.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live configuration diffing, disk reload (`/admin/reload` + `SIGHUP`), and
//! admin auth unit tests.

use std::collections::BTreeSet;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use super::authorized;
#[cfg(test)]
use super::{check_config_for_plaintext_token, validate_gateway_auth};
use crate::config::Config;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;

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
pub async fn reload_from_disk(state: &AppState) -> Result<Value, String> {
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
