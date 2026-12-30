// gateway/src/control/config_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `/admin/control/{state,config,staged/{id}/cancel,backups/restore}` handlers.

use std::fs;
use std::path::Path as FsPath;
use std::time::UNIX_EPOCH;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::admin;
use crate::config::Config;
use crate::control::config_diff::{
    apply_dotted_patch, build_field_tiers, build_preferences, build_setup_options,
    compute_diff_and_locks, scalar_to_str, scrub_config_secrets, validate_candidate_config,
};
use crate::control::locks::compute_locks;
use crate::control::staged::{
    backup_and_write_config, validate_backup_filename, StagedAction, BACKUP_PREFIX,
};
use crate::control::{
    config_and_state_dir_for, execution_locked_response, parse_apply_mode, parse_json_object,
    resolve_dry_run, scrub_home_paths,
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

    json_response(
        StatusCode::OK,
        &json!({
            "config": scrubbed_cfg,
            "setup_options": setup_options,
            "setup_features": setup_features,
            "preferences": preferences,
            "field_tiers": field_tiers,
            "locks": locks,
            "staged": state.control.snapshot_staged(),
            "recent": state.control.recent_outcomes(),
            "restart_required": state.control.restart_pending(),
            "backups": backups,
        }),
    )
}

fn persist_setup_tracking(
    state_dir: &FsPath,
    stamped_cfg: &Value,
    seen_options: &[String],
    answered_prefs: &[String],
) -> Result<(), String> {
    if !seen_options.is_empty() {
        let mut seen = crate::setup::options::load_seen_options(state_dir, stamped_cfg);
        for id in seen_options {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                seen.insert(trimmed.to_string());
            }
        }
        crate::setup::options::save_seen_options(state_dir, &seen)?;
    }
    if !answered_prefs.is_empty() {
        crate::setup::preferences::mark_answered(state_dir, answered_prefs)?;
    }
    Ok(())
}

pub async fn update_config(
    State(state): State<AppState>,
    headers: HeaderMap,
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

    let old_cfg = match read_disk_config_json(&cfg_path) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let old_parsed = match Config::from_value(&old_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    let mut next_cfg = old_cfg.clone();
    let mut seen_options: Vec<String> = Vec::new();
    let mut answered_prefs: Vec<String> = Vec::new();

    if req
        .get("keep_defaults")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        match crate::setup::preferences::keep_defaults(&state_dir, &mut next_cfg, None, true) {
            Ok(kept) => answered_prefs.extend(kept),
            Err(e) => return GatewayError::invalid_request(e).into_response(),
        }
    }

    if let Some(setup_val) = req.get("setup_set") {
        let Some(setup_map) = setup_val.as_object() else {
            return GatewayError::invalid_request("'setup_set' must be a JSON object")
                .into_response();
        };
        for (opt_id, raw_val) in setup_map {
            let val_str = match scalar_to_str(raw_val) {
                Ok(s) => s,
                Err(e) => {
                    return GatewayError::invalid_request(format!("setup_set.{opt_id}: {e}"))
                        .into_response()
                }
            };
            if let Err(e) =
                crate::setup::options::apply_option_setting(&mut next_cfg, opt_id, &val_str)
            {
                return GatewayError::invalid_request(e).into_response();
            }
            seen_options.push(opt_id.clone());
        }
    }

    if let Some(prefs_val) = req.get("preferences_set") {
        let Some(prefs_map) = prefs_val.as_object() else {
            return GatewayError::invalid_request("'preferences_set' must be a JSON object")
                .into_response();
        };
        for (pref_id, raw_val) in prefs_map {
            let Some(key) = crate::setup::preferences::find_key(pref_id) else {
                return GatewayError::invalid_request(format!("unknown preference '{pref_id}'"))
                    .into_response();
            };
            let val_str = match scalar_to_str(raw_val) {
                Ok(s) => s,
                Err(e) => {
                    return GatewayError::invalid_request(format!("preferences_set.{pref_id}: {e}"))
                        .into_response()
                }
            };
            let validated = match crate::setup::preferences::validate(key, &val_str) {
                Ok(v) => v,
                Err(e) => return GatewayError::invalid_request(e).into_response(),
            };
            if let Err(e) =
                apply_dotted_patch(&mut next_cfg, &format!("preferences.{}", key.id), validated)
            {
                return GatewayError::invalid_request(e).into_response();
            }
            answered_prefs.push(key.id.to_string());
        }
    }

    if req
        .get("ack_options")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        for opt in crate::setup::options::SCHEMA_OPTIONS {
            seen_options.push(opt.id.to_string());
        }
    }

    if let Some(patch_val) = req.get("patch") {
        let Some(patch_map) = patch_val.as_object() else {
            return GatewayError::invalid_request("'patch' must be a JSON object").into_response();
        };
        for (dotted, val) in patch_map {
            if let Err(e) = apply_dotted_patch(&mut next_cfg, dotted, val.clone()) {
                return GatewayError::invalid_request(e).into_response();
            }
        }
    }

    crate::schema::stamp_config_schema_version(&mut next_cfg);
    let new_parsed = match validate_candidate_config(&next_cfg) {
        Ok(c) => c,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    let active_locks = compute_locks(&state).await;
    let (changes, reload_diff, required_scopes, blocking_locks, restart_needed) =
        compute_diff_and_locks(&old_cfg, &next_cfg, &old_parsed, &new_parsed, &active_locks);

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
                StagedAction::ConfigWrite {
                    next_config: next_cfg,
                    seen_options,
                    answered_prefs,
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
