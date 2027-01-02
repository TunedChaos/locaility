// crates/locaility-server/src/admin/admin_profiles.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Admin endpoints for per-model parameter profiles:
//! - `GET /admin/profiles`: active posture, resolved configured local models,
//!   and catalog cloud models with pricing and quirk hints.
//! - `POST /admin/profiles`: update user posture or a `model_profiles` entry
//!   in config.json and hot-reload the gateway.

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::admin::{authorized, reload_from_disk};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;

use crate::profiles::apply::{apply_for_config, ApplyReport};
use crate::profiles::catalog::Catalog;
use crate::profiles::cli::write_user_profile_override;
use crate::profiles::resolve::resolve_for_config;
use crate::profiles::{ProfilePolicy, ProfilePosture, ResolvedProfile};

#[cfg(test)]
#[path = "admin_profiles_tests.rs"]
mod integration_tests;

/// Resolve and apply a model profile for a live gateway request body.
pub fn apply_for_state(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
    model: &str,
    body: &mut Value,
) -> ApplyReport {
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_dir = state.config_path.as_deref().and_then(|p| p.parent());
    apply_for_config(&cfg, state_dir, headers, path, model, body)
}

#[derive(Debug, Default, Deserialize)]
pub struct ProfileQuery {
    pub model: Option<String>,
    pub task: Option<String>,
    pub posture: Option<String>,
}

/// GET /admin/profiles
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ProfileQuery>,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_dir = state.config_path.as_deref().and_then(|p| p.parent());
    let posture_override = query.posture.as_deref().and_then(ProfilePosture::parse);
    let active_posture = posture_override
        .or_else(|| {
            cfg.profile_posture
                .as_deref()
                .and_then(ProfilePosture::parse)
        })
        .unwrap_or_default();

    if let Some(ref single) = query.model {
        let resolved = resolve_for_config(
            &cfg,
            state_dir,
            single,
            query.task.as_deref(),
            posture_override,
            None,
        );
        return json_response(
            StatusCode::OK,
            &json!({
                "posture": active_posture.as_str(),
                "profile": resolved,
            }),
        );
    }

    let catalog = Catalog::load(state_dir);
    let mut local_rows = Vec::new();
    for (name, spec) in &cfg.models {
        let r = resolve_for_config(
            &cfg,
            state_dir,
            name,
            query.task.as_deref(),
            posture_override,
            None,
        );
        let detail = crate::model_display::model_detail_for_spec(name, spec);
        let mut row = summary_row(name, true, &r, cfg.gateway.task_fix_round_cap);
        if let (Some(obj), Some(d)) = (row.as_object_mut(), detail) {
            obj.insert("model_detail".to_string(), json!(d));
        }
        local_rows.push(row);
    }

    let mut cloud_names: BTreeSet<String> = BTreeSet::new();
    for (pat, spec) in catalog.entries() {
        if spec.kind.as_deref() == Some("cloud") {
            cloud_names.insert(pat.clone());
        }
    }
    for (pat, spec) in &cfg.model_profiles {
        if spec.kind.as_deref() == Some("cloud") || !cfg.models.contains_key(pat) {
            cloud_names.insert(pat.clone());
        }
    }
    let mut cloud_rows = Vec::new();
    for pat in cloud_names {
        let probe = pat.trim_end_matches('*');
        let r = resolve_for_config(
            &cfg,
            state_dir,
            probe,
            query.task.as_deref(),
            posture_override,
            None,
        );
        if r.kind.as_deref() == Some("local") && !cfg.model_profiles.contains_key(&pat) {
            continue;
        }
        cloud_rows.push(summary_row(&pat, false, &r, cfg.gateway.task_fix_round_cap));
    }

    json_response(
        StatusCode::OK,
        &json!({
            "posture": active_posture.as_str(),
            "global_max_rounds": cfg.gateway.task_fix_round_cap,
            "local": local_rows,
            "cloud": cloud_rows,
            "user_override_count": cfg.model_profiles.len(),
        }),
    )
}

fn summary_row(name: &str, configured: bool, r: &ResolvedProfile, global_cap: i64) -> Value {
    json!({
        "name": name,
        "configured": configured,
        "matched_pattern": r.matched_pattern,
        "kind": r.kind,
        "provider": r.provider,
        "thinking_model": r.thinking_model,
        "posture": r.posture.as_str(),
        "policy": r.policy.as_str(),
        "max_tokens": r.params.max_tokens,
        "temperature": r.params.temperature,
        "reasoning_effort": r.params.reasoning_effort,
        "max_rounds": r.effective_max_rounds(global_cap),
        "pricing": r.pricing,
        "avoid_tasks": r.avoid_tasks,
        "notes": r.notes,
    })
}

/// POST /admin/profiles: persist a user model profile override to config.json
/// and reload the live gateway config.
pub async fn update(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let payload: Value = match crate::safe_json::parse_bounded_json_object(&body, 256 * 1024) {
        Ok(v) => v,
        Err(_) => {
            return GatewayError::invalid_request("request body must be a JSON object")
                .into_response();
        }
    };
    let Some(config_path) = state.config_path.clone() else {
        return GatewayError::invalid_request("gateway was started without a config file")
            .into_response();
    };
    let Some(state_dir) = config_path.parent() else {
        return GatewayError::internal("config_path has no parent directory").into_response();
    };

    let Some(model) = payload
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return GatewayError::invalid_request("field \"model\" is required").into_response();
    };
    let task = payload
        .get("task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let policy = match payload.get("policy").and_then(Value::as_str) {
        Some(raw) => match ProfilePolicy::parse(raw) {
            Some(p) => Some(p),
            None => {
                return GatewayError::invalid_request(format!("invalid policy '{raw}'"))
                    .into_response();
            }
        },
        None => None,
    };

    let mut patch = Map::new();
    for key in [
        "max_tokens",
        "temperature",
        "top_p",
        "reasoning_effort",
        "max_rounds",
    ] {
        if let Some(v) = payload.get(key).filter(|v| !v.is_null()) {
            patch.insert(key.to_string(), v.clone());
        }
    }
    let in_usd = payload
        .pointer("/pricing/input_usd_per_1m")
        .and_then(Value::as_f64);
    let out_usd = payload
        .pointer("/pricing/output_usd_per_1m")
        .and_then(Value::as_f64);

    if let Err(e) =
        write_user_profile_override(state_dir, model, task, policy, &patch, in_usd, out_usd)
    {
        return GatewayError::internal(e).into_response();
    }
    match reload_from_disk(&state).await {
        Ok(diff) => json_response(
            StatusCode::OK,
            &json!({"ok": true, "model": model, "reload": diff}),
        ),
        Err(e) => GatewayError::internal(e).into_response(),
    }
}
