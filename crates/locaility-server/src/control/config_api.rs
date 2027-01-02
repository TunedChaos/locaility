// crates/locaility-server/src/control/config_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `/admin/control/{state,config,staged/{id}/cancel,backups/restore}` handlers.

use std::fs;
use std::net::SocketAddr;
use std::path::Path as FsPath;
use std::time::UNIX_EPOCH;

use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::admin;
use crate::config::Config;
use crate::control::config_diff::{
    apply_config_mutation_delta, build_field_tiers, build_preferences, build_setup_options,
    compute_diff_and_locks, persist_setup_tracking, scrub_config_secrets,
    validate_candidate_config, ConfigMutationDelta,
};
use crate::control::host_priv::{
    configs_differ_on_host_privilege, delta_touches_host_privilege, is_host_privilege_config_path,
};
use crate::control::locks::compute_locks;
use crate::control::staged::{
    backup_and_write_config, validate_backup_filename, StagedAction, BACKUP_PREFIX,
};
use crate::control::{
    config_and_state_dir_for, execution_locked_response, host_forbidden_response,
    is_host_privilege_allowed, parse_apply_mode, parse_json_object, resolve_dry_run,
    scrub_home_paths,
};
use crate::error::{json_response, not_found_response, unauthorized_response, GatewayError};
use crate::events::GATEWAY_RELOADED;
use crate::state::AppState;

const MAX_BACKUPS_LISTED: usize = 20;

fn read_disk_config_json(cfg_path: &FsPath) -> Result<Value, Response> {
    let raw = fs::read_to_string(cfg_path).map_err(|e| {
        GatewayError::internal(format!("cannot read config file: {e}")).into_response()
    })?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| {
        GatewayError::invalid_request(format!("config file is not valid JSON: {e}")).into_response()
    })?;
    if !val.is_object() {
        return Err(
            GatewayError::invalid_request("config file root must be a JSON object").into_response(),
        );
    }
    Ok(val)
}

fn list_backups(state_dir: &FsPath) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(state_dir) else {
        return Vec::new();
    };
    let mut rows: Vec<(u64, String, u64)> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if validate_backup_filename(&name).is_err() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified_ts = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        rows.push((modified_ts, name, meta.len()));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    rows.truncate(MAX_BACKUPS_LISTED);
    rows.into_iter()
        .map(|(modified_ts, name, size_bytes)| {
            json!({
                "name": name,
                "size_bytes": size_bytes,
                "modified_ts": modified_ts,
            })
        })
        .collect()
}

pub async fn get_state(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (cfg_path, state_dir) = match config_and_state_dir_for(&state) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let mut scrubbed_cfg = match read_disk_config_json(&cfg_path) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    scrub_config_secrets(&mut scrubbed_cfg);

    let locks = compute_locks(&state).await;
    let backups = list_backups(&state_dir);
    let setup_options = build_setup_options(&state_dir, &scrubbed_cfg);
    let mut setup_features =
        serde_json::to_value(crate::setup::inspect(&state_dir, &scrubbed_cfg)).unwrap_or_default();
    scrub_home_paths(&mut setup_features);
    let preferences = build_preferences(&state_dir, &scrubbed_cfg);
    let field_tiers = build_field_tiers(&scrubbed_cfg);

    let sharding_plan = {
        let cfg_typed = state
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (mbps, kind) = crate::hardware_net::probe_active_lan_link();
        let link_badge = crate::hardware_net::format_link_speed_badge(mbps, kind.as_deref());
        let link_warning =
            crate::hardware_net::classify_sharding_link_warning(mbps, kind.as_deref());
        let mut per_node_vram: std::collections::BTreeMap<String, f64> =
            std::collections::BTreeMap::new();
        let local_vram: f64 = cfg_typed
            .slots
            .iter()
            .filter(|s| {
                !s.is_sharded()
                    && s.node.as_deref().unwrap_or("local") == "local"
                    && !crate::device::explicit_cpu(s)
                    && !s
                        .device
                        .as_deref()
                        .is_some_and(|d| d.eq_ignore_ascii_case("nvme"))
            })
            .map(|s| s.memory_gib)
            .sum();
        if local_vram >= 1.0 {
            per_node_vram.insert("local".to_string(), (local_vram * 100.0).round() / 100.0);
        }
        for (n_name, n_cfg) in &cfg_typed.nodes {
            if n_name == "local" || !n_cfg.enabled {
                continue;
            }
            let w_vram: f64 = cfg_typed
                .slots
                .iter()
                .filter(|s| {
                    !s.is_sharded()
                        && s.node.as_deref() == Some(n_name.as_str())
                        && !crate::device::explicit_cpu(s)
                        && !s
                            .device
                            .as_deref()
                            .is_some_and(|d| d.eq_ignore_ascii_case("nvme"))
                })
                .map(|s| s.memory_gib)
                .sum();
            if w_vram >= 1.0 {
                per_node_vram.insert(n_name.clone(), (w_vram * 100.0).round() / 100.0);
            }
        }
        let mut shard_nodes = Vec::new();
        if per_node_vram.contains_key("local") {
            shard_nodes.push("local".to_string());
        }
        for k in per_node_vram.keys() {
            if k != "local" {
                shard_nodes.push(k.clone());
            }
        }
        let pooled_vram_gib = (shard_nodes.len() >= 2).then(|| {
            let sum: f64 = per_node_vram.values().sum();
            (sum * 100.0).round() / 100.0
        });
        json!({
            "coordinator_uuid": cfg_typed.host_uuid(),
            "link_speed_mbps": mbps,
            "link_badge": link_badge,
            "link_warning": link_warning,
            "pooled_vram_gib": pooled_vram_gib,
            "shard_nodes": shard_nodes,
            "per_node_vram_gib": per_node_vram,
            "rpc_cache_bytes": crate::node_rpc::rpc_cache_bytes(&state_dir),
        })
    };

    let local_staged: Vec<_> = state
        .control
        .snapshot_staged()
        .into_iter()
        .filter(|s| s.target_node.is_none())
        .collect();
    let local_recent: Vec<_> = state
        .control
        .recent_outcomes()
        .into_iter()
        .filter(|r| r.target_node.is_none())
        .collect();

    json_response(
        StatusCode::OK,
        &json!({
            "config": scrubbed_cfg,
            "setup_options": setup_options,
            "setup_features": setup_features,
            "preferences": preferences,
            "field_tiers": field_tiers,
            "sharding_plan": sharding_plan,
            "locks": locks,
            "staged": local_staged,
            "recent": local_recent,
            "restart_required": state.control.restart_pending(),
            "backups": backups,
        }),
    )
}

fn parse_delta_from_request(req: &Value) -> Result<ConfigMutationDelta, Response> {
    let mut delta = ConfigMutationDelta {
        keep_defaults: req
            .get("keep_defaults")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ack_options: req
            .get("ack_options")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ..Default::default()
    };
    if let Some(setup_val) = req.get("setup_set") {
        let Some(setup_map) = setup_val.as_object() else {
            return Err(
                GatewayError::invalid_request("'setup_set' must be a JSON object").into_response(),
            );
        };
        delta.setup_set = setup_map.clone();
    }
    if let Some(prefs_val) = req.get("preferences_set") {
        let Some(prefs_map) = prefs_val.as_object() else {
            return Err(
                GatewayError::invalid_request("'preferences_set' must be a JSON object")
                    .into_response(),
            );
        };
        delta.preferences_set = prefs_map.clone();
    }
    if let Some(patch_val) = req.get("patch") {
        let Some(patch_map) = patch_val.as_object() else {
            return Err(
                GatewayError::invalid_request("'patch' must be a JSON object").into_response(),
            );
        };
        delta.patch = patch_map.clone();
    }
    Ok(delta)
}

pub async fn update_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (cfg_path, state_dir) = match config_and_state_dir_for(&state) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let req = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let dry_run = resolve_dry_run(&req);
    let mode = match parse_apply_mode(&req) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    let delta = match parse_delta_from_request(&req) {
        Ok(d) => d,
        Err(resp) => return resp,
    };

    let host_priv = is_host_privilege_allowed(&state, &headers, peer);
    if !host_priv && delta_touches_host_privilege(&delta) {
        return host_forbidden_response(
            "modifying host-execution or security-boundary config fields requires a valid admin token or a loopback client",
        );
    }

    let old_cfg = match read_disk_config_json(&cfg_path) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let old_parsed = match Config::from_value(&old_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    let (next_cfg, new_parsed, seen_options, answered_prefs) =
        match apply_config_mutation_delta(&state_dir, &old_cfg, &delta) {
            Ok(res) => res,
            Err(e) => return GatewayError::invalid_request(e).into_response(),
        };

    let active_locks = compute_locks(&state).await;
    let (changes, reload_diff, required_scopes, blocking_locks, restart_needed) =
        compute_diff_and_locks(&old_cfg, &next_cfg, &old_parsed, &new_parsed, &active_locks);

    if !host_priv
        && (configs_differ_on_host_privilege(&old_cfg, &next_cfg)
            || changes
                .iter()
                .any(|c| is_host_privilege_config_path(&c.path)))
    {
        return host_forbidden_response(
            "modifying host-execution or security-boundary config fields requires a valid admin token or a loopback client",
        );
    }

    if dry_run {
        return json_response(
            StatusCode::OK,
            &json!({
                "dry_run": true,
                "changes": changes,
                "reload_diff": reload_diff,
                "blocking_locks": blocking_locks,
                "restart_needed": restart_needed,
            }),
        );
    }

    if !blocking_locks.is_empty() {
        if mode == "stage_when_idle" {
            let summary = format!("Apply {} config change(s)", changes.len());
            let staged = state.control.enqueue(
                &state,
                summary,
                required_scopes,
                restart_needed,
                StagedAction::ConfigWrite { delta },
            );
            return json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "ok": true,
                    "staged": staged,
                    "blocking_locks": blocking_locks,
                    "changes": changes,
                }),
            );
        }
        return execution_locked_response(
            &blocking_locks,
            Some((
                "changes",
                serde_json::to_value(&changes).unwrap_or_default(),
            )),
        );
    }

    let stamped = match backup_and_write_config(&cfg_path, &state_dir, next_cfg) {
        Ok(v) => v,
        Err(e) => return GatewayError::internal(e).into_response(),
    };
    if let Err(e) = persist_setup_tracking(&state_dir, &stamped, &seen_options, &answered_prefs) {
        return GatewayError::internal(e).into_response();
    }
    let reload = match admin::reload_from_disk(&state).await {
        Ok(r) => r,
        Err(e) => return GatewayError::internal(e).into_response(),
    };
    let final_restart =
        restart_needed || reload.get("restart_needed").and_then(Value::as_bool) == Some(true);
    if final_restart {
        state.control.mark_restart_required();
    }
    state.events.emit(
        GATEWAY_RELOADED,
        json!({
            "source": "control_config",
            "changes": changes.len(),
            "restart_needed": final_restart,
        }),
    );

    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "applied": true,
            "changes": changes,
            "reload": reload,
            "restart_needed": final_restart,
        }),
    )
}

pub async fn cancel_staged(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if state.control.cancel(&state, &id) {
        json_response(StatusCode::OK, &json!({ "cancelled": true, "id": id }))
    } else {
        not_found_response(&format!("staged item '{id}'"))
    }
}

pub async fn restore_backup(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (cfg_path, state_dir) = match config_and_state_dir_for(&state) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let req = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let dry_run = resolve_dry_run(&req);
    let mode = match parse_apply_mode(&req) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    let Some(raw_name) = req.get("name").and_then(Value::as_str) else {
        return GatewayError::invalid_request(format!(
            "missing 'name' (expected '{BACKUP_PREFIX}...')"
        ))
        .into_response();
    };
    let clean_name = match validate_backup_filename(raw_name) {
        Ok(n) => n.to_string(),
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let backup_path = state_dir.join(&clean_name);
    if !backup_path.is_file() {
        return not_found_response(&clean_name);
    }

    let backup_raw = match fs::read_to_string(&backup_path) {
        Ok(s) => s,
        Err(e) => {
            return GatewayError::internal(format!("cannot read backup '{clean_name}': {e}"))
                .into_response()
        }
    };
    let mut backup_cfg: Value = match serde_json::from_str(&backup_raw) {
        Ok(v) => v,
        Err(e) => {
            return GatewayError::invalid_request(format!(
                "backup '{clean_name}' is not valid JSON: {e}"
            ))
            .into_response()
        }
    };
    crate::schema::stamp_config_schema_version(&mut backup_cfg);
    let new_parsed = match validate_candidate_config(&backup_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    let old_cfg = match read_disk_config_json(&cfg_path) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let old_parsed = match Config::from_value(&old_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    let active_locks = compute_locks(&state).await;
    let (changes, reload_diff, required_scopes, blocking_locks, restart_needed) =
        compute_diff_and_locks(
            &old_cfg,
            &backup_cfg,
            &old_parsed,
            &new_parsed,
            &active_locks,
        );

    if !is_host_privilege_allowed(&state, &headers, peer)
        && (configs_differ_on_host_privilege(&old_cfg, &backup_cfg)
            || changes
                .iter()
                .any(|c| is_host_privilege_config_path(&c.path)))
    {
        return host_forbidden_response(
            "restoring a backup that modifies host-execution or security-boundary config fields requires a valid admin token or a loopback client",
        );
    }

    if dry_run {
        return json_response(
            StatusCode::OK,
            &json!({
                "dry_run": true,
                "name": clean_name,
                "changes": changes,
                "reload_diff": reload_diff,
                "blocking_locks": blocking_locks,
                "restart_needed": restart_needed,
            }),
        );
    }

    if !blocking_locks.is_empty() {
        if mode == "stage_when_idle" {
            let staged = state.control.enqueue(
                &state,
                format!("Restore backup {clean_name}"),
                required_scopes,
                restart_needed,
                StagedAction::RestoreBackup {
                    backup_name: clean_name,
                },
            );
            return json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "ok": true,
                    "staged": staged,
                    "blocking_locks": blocking_locks,
                    "changes": changes,
                }),
            );
        }
        return execution_locked_response(
            &blocking_locks,
            Some((
                "changes",
                serde_json::to_value(&changes).unwrap_or_default(),
            )),
        );
    }

    if let Err(e) = backup_and_write_config(&cfg_path, &state_dir, backup_cfg) {
        return GatewayError::internal(e).into_response();
    }
    let reload = match admin::reload_from_disk(&state).await {
        Ok(r) => r,
        Err(e) => return GatewayError::internal(e).into_response(),
    };
    let final_restart =
        restart_needed || reload.get("restart_needed").and_then(Value::as_bool) == Some(true);
    if final_restart {
        state.control.mark_restart_required();
    }
    state.events.emit(
        GATEWAY_RELOADED,
        json!({
            "source": "control_backup_restore",
            "backup": clean_name,
            "restart_needed": final_restart,
        }),
    );

    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "applied": true,
            "name": clean_name,
            "changes": changes,
            "reload": reload,
            "restart_needed": final_restart,
        }),
    )
}
