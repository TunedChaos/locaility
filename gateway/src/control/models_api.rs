// gateway/src/control/models_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `GET` and `POST /admin/control/models` handlers for model inventory, finder,
//! confirmed downloads, lock-guarded prune/remove, and profile registry sync.

use std::net::SocketAddr;
use std::path::Path;

use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::admin;
use crate::control::locks::{compute_locks, matching_locks, LockScope};
use crate::control::staged::{
    apply_staged_action, backup_and_write_config, StagedAction, StagedApplyOutcome,
};
use crate::control::{
    config_and_state_dir_for, execution_locked_response, host_forbidden_response,
    is_host_privilege_allowed, parse_apply_mode, parse_json_object, resolve_dry_run,
    scrub_home_paths, state_dir_for,
};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::events::GATEWAY_RELOADED;
use crate::finder::actions::{load_state_config, normalized_models_map, pending_rows};
use crate::finder::challengers::{discover_challengers, ChallengerOpts};
use crate::finder::commands::{need_report, NeedOpts};
use crate::finder::get::{execute_get_json, GetRequest};
use crate::finder::hf::{is_model_downloaded, load_catalog, model_caps};
use crate::finder::prune::{
    parse_models_cleanup_config, plan_prune, query_model_usage, PruneReport,
};
use crate::state::AppState;

#[derive(Debug, Default, Deserialize)]
pub struct ModelsQuery {
    pub view: Option<String>,
    pub window_days: Option<u64>,
    pub min_requests: Option<u64>,
}

fn str_field(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn compute_prune_report(
    state_dir: &Path,
    cfg: &Value,
    window_days: Option<u64>,
    min_requests: Option<u64>,
) -> PruneReport {
    let cc = parse_models_cleanup_config(cfg);
    let win = window_days.unwrap_or(cc.window_days);
    let now_s = crate::monitor::now_epoch();
    let usage = query_model_usage(state_dir, win, now_s);
    plan_prune(cfg, &usage, Some(win), min_requests)
}

pub async fn get_models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ModelsQuery>,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let state_dir = match state_dir_for(&state) {
        Ok(dir) => dir,
        Err(resp) => return resp,
    };
    let view = q.view.as_deref().unwrap_or("inventory").trim().to_string();
    if !matches!(view.as_str(), "inventory" | "prune") {
        return GatewayError::invalid_request(format!(
            "unknown models view '{view}' (expected 'inventory' or 'prune')"
        ))
        .into_response();
    }

    let (details, cfg_typed) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (crate::model_display::model_display_map(&cfg), cfg.clone())
    };
    let sched = state.scheduler.clone();
    let win_opt = q.window_days;
    let min_opt = q.min_requests;

    let res = tokio::task::spawn_blocking(move || -> Value {
        let cfg = load_state_config(&state_dir);
        if view == "prune" {
            let report = compute_prune_report(&state_dir, &cfg, win_opt, min_opt);
            return json!({
                "view": "prune",
                "report": report,
            });
        }

        let prof_cat = crate::profiles::Catalog::load(Some(&state_dir));
        let models: Vec<Value> = normalized_models_map(&cfg)
            .into_iter()
            .map(|(name, spec)| {
                let caps: Vec<String> = model_caps(&spec).into_iter().collect();
                let (loaded, slot) = sched.model_location(&name);
                let slot_dev = slot.as_deref().map(|s| sched.slot_device(s));
                let (exec_mode, runtime) = match slot.as_deref() {
                    Some(sn) => crate::mode_display::slot_mode_and_runtime(
                        &cfg_typed,
                        sn,
                        slot_dev.as_deref().unwrap_or(""),
                        Some(&name),
                    ),
                    None => crate::mode_display::model_mode_and_runtime(&cfg_typed, &name, None),
                };
                let (resolved_lic, sidecar_present, harness_hints) =
                    crate::admin_licenses::resolve_configured_model_licensing(
                        &prof_cat, &name, &spec,
                    );
                let typed_spec: crate::config::ModelSpec =
                    serde_json::from_value(spec.clone()).unwrap_or_default();
                let harvested = crate::facets::harvest::harvest_from_model_spec(&name, &typed_spec);
                let facets_persisted = !typed_spec.facets.is_empty();
                let mut row = json!({
                    "name": name,
                    "source": spec.get("source"),
                    "memory_gib": spec.get("memory_gib"),
                    "downloaded": is_model_downloaded(&spec),
                    "capabilities": caps,
                    "facets": harvested.facets,
                    "modalities": harvested.modalities,
                    "facets_persisted": facets_persisted,
                    "loaded": loaded,
                    "slot": slot,
                    "execution_mode": exec_mode,
                    "runtime": runtime,
                    "licensing": resolved_lic,
                    "sidecar_present": sidecar_present,
                    "harness_hints": harness_hints,
                });
                if let Some(bm) = harvested.base_model {
                    row["base_model"] = json!(bm);
                }
                if let Some(qq) = harvested.quant_quality {
                    row["quant_quality"] = json!(qq);
                }
                if let Some(detail) = details.get(&name) {
                    row["model_detail"] = json!(detail);
                }
                row
            })
            .collect();
        let pending = pending_rows(&state_dir).unwrap_or_default();
        let caps = load_catalog(&state_dir).map(|(c, _)| c).unwrap_or_default();
        json!({
            "view": "inventory",
            "models": models,
            "pending": pending,
            "caps": caps,
        })
    })
    .await;

    match res {
        Ok(mut payload) => {
            scrub_home_paths(&mut payload);
            json_response(StatusCode::OK, &payload)
        }
        Err(e) => GatewayError::internal(format!("models query failed: {e}")).into_response(),
    }
}

fn build_get_request(req: &Value, download: bool, schedule: bool) -> Result<GetRequest, Response> {
    let Some(repo) = str_field(req, "repo") else {
        return Err(GatewayError::invalid_request("'repo' is required").into_response());
    };
    let Some(capability) = str_field(req, "capability") else {
        return Err(GatewayError::invalid_request("'capability' is required").into_response());
    };
    let includes: Vec<String> = match req.get("include") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) => s.split_whitespace().map(str::to_string).collect(),
        _ => Vec::new(),
    };
    Ok(GetRequest {
        repo,
        capability,
        quant: str_field(req, "quant"),
        name: str_field(req, "name"),
        ctx: req.get("ctx").and_then(Value::as_u64).map(|v| v as usize),
        slot: str_field(req, "slot"),
        agent: str_field(req, "agent").or_else(|| Some("dashboard-control".to_string())),
        download,
        now: req.get("now").and_then(Value::as_bool).unwrap_or(false),
        schedule,
        yes: download || schedule,
        max_gb: req.get("max_gb").and_then(Value::as_f64),
        includes,
        pip: str_field(req, "pip"),
        python: str_field(req, "python").unwrap_or_else(|| "python3".to_string()),
        run: str_field(req, "run"),
        revision: str_field(req, "revision"),
        allow_unverified_org: req
            .get("allow_unverified_org")
            .and_then(Value::as_bool)
            .unwrap_or(download || schedule),
        accept_license: req
            .get("accept_license")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allow_tty_prompt: false,
        runtime: str_field(req, "runtime"),
        adapter_of: str_field(req, "adapter_of"),
        lora_scale: req.get("lora_scale").and_then(Value::as_f64),
        reinstall_venv: req
            .get("reinstall_venv")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

async fn handle_need(req: &Value, state_dir: &Path) -> Response {
    let Some(workload) = str_field(req, "workload") else {
        return GatewayError::invalid_request("'workload' is required").into_response();
    };
    let words: Vec<String> = workload.split_whitespace().map(str::to_string).collect();
    let limit = req.get("limit").and_then(Value::as_u64).unwrap_or(8) as usize;
    let opts = NeedOpts {
        max_gb: req.get("max_gb").and_then(Value::as_f64),
        all: req.get("all").and_then(Value::as_bool).unwrap_or(false),
        gated: req.get("gated").and_then(Value::as_bool).unwrap_or(false),
    };
    if let Some(node_name) = str_field(req, "node") {
        return match crate::finder::remote::remote_need_report(&node_name, &words, &opts, state_dir)
            .await
        {
            Ok(mut report) => {
                for rows in report.candidates.values_mut() {
                    rows.truncate(limit);
                }
                let mut val = serde_json::to_value(&report).unwrap_or_default();
                scrub_home_paths(&mut val);
                json_response(StatusCode::OK, &val)
            }
            Err(e) => GatewayError::invalid_request(e.msg).into_response(),
        };
    }
    let dir = state_dir.to_path_buf();
    match tokio::task::spawn_blocking(move || need_report(&words, &opts, &dir)).await {
        Ok(Ok(mut report)) => {
            for rows in report.candidates.values_mut() {
                rows.truncate(limit);
            }
            let mut val = serde_json::to_value(&report).unwrap_or_default();
            scrub_home_paths(&mut val);
            json_response(StatusCode::OK, &val)
        }
        Ok(Err(e)) => GatewayError::invalid_request(e.msg).into_response(),
        Err(e) => GatewayError::internal(format!("need task failed: {e}")).into_response(),
    }
}

async fn handle_challengers(req: &Value, state_dir: &Path) -> Response {
    let opts = ChallengerOpts {
        role: str_field(req, "role"),
        source: str_field(req, "source").unwrap_or_else(|| "all".to_string()),
        node: str_field(req, "node"),
        limit: req.get("limit").and_then(Value::as_u64).unwrap_or(5) as usize,
        max_gb: req.get("max_gb").and_then(Value::as_f64),
        seed_priors: true,
    };
    match discover_challengers(&opts, state_dir).await {
        Ok(report) => {
            let mut val = serde_json::to_value(&report).unwrap_or_default();
            scrub_home_paths(&mut val);
            json_response(StatusCode::OK, &val)
        }
        Err(e) => GatewayError::invalid_request(e.msg).into_response(),
    }
}

async fn handle_download_or_plan(
    state: &AppState,
    req: &Value,
    state_dir: &Path,
    is_exec: bool,
) -> Response {
    let schedule = is_exec
        && req
            .get("schedule")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let get_req = match build_get_request(req, is_exec && !schedule, schedule) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if let Some(node_name) = str_field(req, "node") {
        return match crate::finder::remote::remote_get_json(&node_name, &get_req, state_dir).await {
            Ok((status, mut val)) => {
                scrub_home_paths(&mut val);
                let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
                json_response(code, &val)
            }
            Err(e) => {
                if e.msg.starts_with("license_consent_required:") {
                    json_response(
                        StatusCode::PRECONDITION_REQUIRED,
                        &json!({"error": {"code": "license_consent_required", "message": e.msg}}),
                    )
                } else {
                    GatewayError::invalid_request(e.msg).into_response()
                }
            }
        };
    }
    match execute_get_json(get_req, state_dir).await {
        Ok((code, mut val)) => {
            val["code"] = json!(code);
            if is_exec && code == 0 {
                if let Ok(reload) = admin::reload_from_disk(state).await {
                    val["reload"] = reload;
                    state.events.emit(
                        GATEWAY_RELOADED,
                        json!({ "source": "control_models_download" }),
                    );
                }
            }
            scrub_home_paths(&mut val);
            let status = if code == 0 {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            };
            json_response(status, &val)
        }
        Err(e) => {
            if e.msg.starts_with("license_consent_required:") {
                json_response(
                    StatusCode::PRECONDITION_REQUIRED,
                    &json!({"error": {"code": "license_consent_required", "message": e.msg}}),
                )
            } else {
                GatewayError::invalid_request(e.msg).into_response()
            }
        }
    }
}

async fn handle_remove_or_prune(
    state: &AppState,
    req: &Value,
    state_dir: &Path,
    is_prune: bool,
) -> Response {
    let dry_run = resolve_dry_run(req);
    let mode = match parse_apply_mode(req) {
        Ok(m) => m,
        Err(resp) => return resp,
    };

    let (targets, report_opt) = if is_prune {
        let dir = state_dir.to_path_buf();
        let win = req.get("window_days").and_then(Value::as_u64);
        let min_req = req.get("min_requests").and_then(Value::as_u64);
        let Ok(report) = tokio::task::spawn_blocking(move || {
            let cfg = load_state_config(&dir);
            compute_prune_report(&dir, &cfg, win, min_req)
        })
        .await
        else {
            return GatewayError::internal("prune planning task failed").into_response();
        };
        let names: Vec<String> = report
            .candidates
            .iter()
            .filter(|c| c.removable)
            .map(|c| c.name.clone())
            .collect();
        (names, Some(report))
    } else {
        let Some(name) = str_field(req, "name") else {
            return GatewayError::invalid_request("action='remove' requires a non-empty 'name'")
                .into_response();
        };
        let exists = {
            let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
            cfg.models.contains_key(&name)
        };
        if !exists {
            return GatewayError::unknown_model(format!("model '{name}' is not configured"))
                .into_response();
        }
        (vec![name], None)
    };

    let scopes: Vec<LockScope> = targets.iter().cloned().map(LockScope::Model).collect();
    let active_locks = compute_locks(state).await;
    let blocking_locks: Vec<_> = matching_locks(&scopes, &active_locks)
        .into_iter()
        .cloned()
        .collect();

    if dry_run {
        let mut out = json!({
            "dry_run": true,
            "action": if is_prune { "prune" } else { "remove" },
            "targets": targets,
            "blocking_locks": blocking_locks,
        });
        if let Some(rep) = report_opt {
            out["report"] = serde_json::to_value(rep).unwrap_or_default();
        }
        return json_response(StatusCode::OK, &out);
    }

    if targets.is_empty() {
        return json_response(
            StatusCode::OK,
            &json!({
                "ok": true,
                "dry_run": false,
                "removed": Vec::<String>::new(),
                "report": report_opt,
            }),
        );
    }

    if !blocking_locks.is_empty() {
        if mode == "stage_when_idle" {
            let summary = format!("Remove model(s): {}", targets.join(", "));
            let staged = state.control.enqueue(
                state,
                summary,
                scopes,
                false,
                StagedAction::ModelRemove {
                    models: targets.clone(),
                },
            );
            return json_response(
                StatusCode::ACCEPTED,
                &json!({
                    "ok": true,
                    "staged": staged,
                    "targets": targets,
                    "blocking_locks": blocking_locks,
                }),
            );
        }
        return execution_locked_response(&blocking_locks, Some(("targets", json!(targets))));
    }

    match apply_staged_action(
        state,
        &StagedAction::ModelRemove {
            models: targets.clone(),
        },
    )
    .await
    {
        Ok(outcome) => {
            if matches!(
                outcome,
                StagedApplyOutcome::Applied {
                    restart_needed: true
                }
            ) {
                state.control.mark_restart_required();
            }
            state.events.emit(
                GATEWAY_RELOADED,
                json!({ "source": "control_models_remove", "removed": targets }),
            );
            let mut out = json!({
                "ok": true,
                "dry_run": false,
                "removed": targets,
            });
            if let Some(rep) = report_opt {
                out["report"] = serde_json::to_value(rep).unwrap_or_default();
            }
            json_response(StatusCode::OK, &out)
        }
        Err(e) => GatewayError::internal(e).into_response(),
    }
}

pub async fn post_models(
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
    let Some(action) = req.get("action").and_then(Value::as_str).map(str::trim) else {
        return GatewayError::invalid_request("missing 'action' field").into_response();
    };

    match action {
        "need" => handle_need(&req, &state_dir).await,
        "challengers" => handle_challengers(&req, &state_dir).await,
        "download_plan" => handle_download_or_plan(&state, &req, &state_dir, false).await,
        "download" => {
            if !is_host_privilege_allowed(&state, &headers, peer) {
                return host_forbidden_response(
                    "model downloads require a valid admin token or a loopback client",
                );
            }
            if req.get("confirmed").and_then(Value::as_bool) != Some(true) {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({
                        "error": {
                            "message": "explicit user confirmation required (set confirmed: true after reviewing dry-run plan)",
                            "type": "gateway",
                            "code": "confirmation_required",
                        }
                    }),
                );
            }
            handle_download_or_plan(&state, &req, &state_dir, true).await
        }
        "remove" => handle_remove_or_prune(&state, &req, &state_dir, false).await,
        "prune" => handle_remove_or_prune(&state, &req, &state_dir, true).await,
        "harvest" => {
            let dry_run = resolve_dry_run(&req);
            if !dry_run && !is_host_privilege_allowed(&state, &headers, peer) {
                return host_forbidden_response(
                    "facet harvest config writes require a valid admin token or a loopback client",
                );
            }
            let opts = crate::finder::harvest_cmd::HarvestOpts {
                target_model: str_field(&req, "name"),
                apply: false,
                remote: req.get("remote").and_then(Value::as_bool).unwrap_or(false),
            };
            let dir = state_dir.clone();
            let cfg_and_rep = tokio::task::spawn_blocking(move || {
                let mut cfg_val = load_state_config(&dir);
                let mut run_opts = opts;
                run_opts.apply = !dry_run;
                crate::finder::harvest_cmd::harvest_into_config_value(&mut cfg_val, &run_opts)
                    .map(|rep| (cfg_val, rep))
            })
            .await;
            let (cfg_val, report) = match cfg_and_rep {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => return GatewayError::invalid_request(e.msg).into_response(),
                Err(e) => {
                    return GatewayError::internal(format!("harvest task failed: {e}"))
                        .into_response()
                }
            };
            if !dry_run && report.changed_models > 0 {
                if let Err(e) = backup_and_write_config(&cfg_path, &state_dir, cfg_val) {
                    return GatewayError::internal(e).into_response();
                }
                if let Err(e) = admin::reload_from_disk(&state).await {
                    return GatewayError::internal(e).into_response();
                }
                state.events.emit(
                    GATEWAY_RELOADED,
                    json!({
                        "source": "control_models_harvest",
                        "changed_models": report.changed_models,
                    }),
                );
            }
            let mut val = serde_json::to_value(&report).unwrap_or_default();
            scrub_home_paths(&mut val);
            json_response(StatusCode::OK, &val)
        }
        "profile_sync" => {
            let dry_run = resolve_dry_run(&req);
            if dry_run {
                return json_response(
                    StatusCode::OK,
                    &json!({ "dry_run": true, "action": "profile_sync" }),
                );
            }
            let force = req.get("force").and_then(Value::as_bool).unwrap_or(false);
            let dir = state_dir.clone();
            let sync_res =
                tokio::task::spawn_blocking(move || crate::profiles::sync::sync_if_due(&dir, force, false))
                    .await;
            let report = match sync_res {
                Ok(Ok(r)) => r,
                Ok(Err(e)) => return GatewayError::invalid_request(e).into_response(),
                Err(e) => {
                    return GatewayError::internal(format!("profile sync task failed: {e}"))
                        .into_response()
                }
            };
            let reload = match admin::reload_from_disk(&state).await {
                Ok(r) => r,
                Err(e) => return GatewayError::internal(e).into_response(),
            };
            state.events.emit(
                GATEWAY_RELOADED,
                json!({ "source": "control_profile_sync" }),
            );
            json_response(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "dry_run": false,
                    "action": "profile_sync",
                    "outcome": format!("{report:?}"),
                    "reload": reload,
                }),
            )
        }
        "profile_unset" => {
            let Some(pattern) = str_field(&req, "pattern").or_else(|| str_field(&req, "key")) else {
                return GatewayError::invalid_request(
                    "action='profile_unset' requires a non-empty 'pattern'",
                )
                .into_response();
            };
            let dry_run = resolve_dry_run(&req);
            let mut cfg_val = load_state_config(&state_dir);
            let existed = cfg_val
                .get_mut("model_profiles")
                .and_then(Value::as_object_mut)
                .is_some_and(|m| m.remove(&pattern).is_some());
            if dry_run {
                return json_response(
                    StatusCode::OK,
                    &json!({
                        "dry_run": true,
                        "action": "profile_unset",
                        "pattern": pattern,
                        "removed": false,
                        "would_remove": existed,
                    }),
                );
            }
            if existed {
                if let Err(e) = backup_and_write_config(&cfg_path, &state_dir, cfg_val) {
                    return GatewayError::internal(e).into_response();
                }
                if let Err(e) = admin::reload_from_disk(&state).await {
                    return GatewayError::internal(e).into_response();
                }
                state.events.emit(
                    GATEWAY_RELOADED,
                    json!({ "source": "control_profile_unset", "pattern": pattern }),
                );
            }
            json_response(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "dry_run": false,
                    "action": "profile_unset",
                    "pattern": pattern,
                    "removed": existed,
                }),
            )
        }
        other => GatewayError::invalid_request(format!(
            "unknown models action '{other}' (expected need, challengers, download_plan, download, harvest, remove, prune, profile_sync, profile_unset)"
        ))
        .into_response(),
    }
}
