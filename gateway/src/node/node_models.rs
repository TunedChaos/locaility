// gateway/src/node/node_models.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Worker-side model inventory, dry-run planning, and opt-in download endpoints
//! for `locaility-node` (issue #59).
//!
//! Security ordering invariant: every endpoint runs bearer token + HMAC
//! signature verification FIRST (`401`), before checking `allow_downloads`
//! (`403`) or parsing confirmation flags (`400`).

use std::path::Path;

use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::config::Config;
use crate::events::{
    EventFields, DOWNLOAD_COMPLETED, DOWNLOAD_FAILED, DOWNLOAD_SCHEDULED, DOWNLOAD_STARTED,
};
use crate::finder::actions::{load_state_config, machine_state, normalized_models_map};
use crate::finder::get::{execute_get, GetRequest};
use crate::finder::hf::{is_model_downloaded, model_caps, tool_installed};
use crate::node::{json_reply, reply, signature_guard, unauthorized, NodeState, MAX_REQUEST_BYTES};

/// Read optional `allow_downloads` opt-in from a worker config file (either
/// top-level `allow_downloads: true` or `node.allow_downloads: true`).
/// Defaults to `false` on missing, unreadable, or unset config.
pub(crate) fn config_allow_downloads(config_path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    val.get("allow_downloads")
        .and_then(Value::as_bool)
        .or_else(|| {
            val.get("node")
                .and_then(|n| n.get("allow_downloads"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false)
}

fn parse_get_request(
    payload: &Value,
    download: bool,
    schedule: bool,
) -> Result<GetRequest, String> {
    let repo = payload
        .get("repo")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "request requires non-empty 'repo'".to_string())?
        .to_string();
    let capability = payload
        .get("capability")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "request requires non-empty 'capability'".to_string())?
        .to_string();
    let includes: Vec<String> = payload
        .get("include")
        .or_else(|| payload.get("includes"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let confirmed = payload
        .get("confirmed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(GetRequest {
        repo,
        capability,
        quant: payload
            .get("quant")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        name: payload
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        ctx: payload
            .get("ctx")
            .and_then(Value::as_u64)
            .map(|v| v as usize),
        slot: payload
            .get("slot")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        agent: payload
            .get("agent")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        download,
        now: payload.get("now").and_then(Value::as_bool).unwrap_or(false),
        schedule,
        max_gb: payload.get("max_gb").and_then(Value::as_f64),
        yes: payload
            .get("yes")
            .and_then(Value::as_bool)
            .unwrap_or(confirmed),
        includes,
        pip: payload
            .get("pip")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        python: payload
            .get("python")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("python3")
            .to_string(),
        run: payload
            .get("run")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        revision: payload
            .get("revision")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        allow_unverified_org: payload
            .get("allow_unverified_org")
            .and_then(Value::as_bool)
            .unwrap_or(confirmed),
        accept_license: payload
            .get("accept_license")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        allow_tty_prompt: false,
        runtime: payload
            .get("runtime")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        adapter_of: payload
            .get("adapter_of")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        lora_scale: payload.get("lora_scale").and_then(Value::as_f64),
        reinstall_venv: payload
            .get("reinstall_venv")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// `GET /models`: report worker disk space, slot budgets, configured/downloaded
/// models, `allow_downloads` status, and download lock status.
pub(crate) async fn models_info(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    let headers = req.headers();
    if let Some(resp) = unauthorized(&state, headers, "/models") {
        return resp;
    }
    if let Some(resp) = signature_guard(
        &state,
        req.method().as_str(),
        req.uri(),
        headers,
        &[],
        "/models",
    )
    .await
    {
        return resp;
    }

    let cfg = load_state_config(&state.state_dir);
    let st = machine_state(&cfg, &state.state_dir, None);
    let gate_busy = state.download_gate.try_lock().is_err();
    let download_running = st.download_running || gate_busy;

    let prof_cat = crate::profiles::Catalog::load(Some(&state.state_dir));
    let models: Vec<Value> = normalized_models_map(&cfg)
        .into_iter()
        .map(|(name, m)| {
            let caps: Vec<String> = model_caps(&m).into_iter().collect();
            let (resolved_lic, sidecar_present, harness_hints) =
                crate::admin_licenses::resolve_configured_model_licensing(&prof_cat, &name, &m);
            json!({
                "name": name,
                "installed": is_model_downloaded(&m),
                "source": m.get("source"),
                "context": m.get("context"),
                "memory_gib": m.get("memory_gib"),
                "size_gib": m.get("size_gib"),
                "capabilities": caps,
                "added_by": m.get("added_by"),
                "licensing": resolved_lic,
                "sidecar_present": sidecar_present,
                "harness_hints": harness_hints,
            })
        })
        .collect();
    let tools: Vec<Value> = cfg
        .get("tools")
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .map(|(name, t)| {
                    json!({
                        "name": name,
                        "installed": tool_installed(t),
                        "model_repo": t.get("model_repo"),
                        "size_gib": t.get("size_gib"),
                        "capabilities": t.get("capabilities").cloned().unwrap_or_else(|| json!([])),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let slots: Vec<Value> = st
        .slots
        .iter()
        .map(|s| {
            json!({
                "name": s.name,
                "memory_gib": s.memory_gib,
                "role": s.role,
            })
        })
        .collect();

    reply(
        &state,
        StatusCode::OK,
        json!({
            "allow_downloads": state.allow_downloads,
            "download_running": download_running,
            "hub": st.hub,
            "profile": st.profile,
            "memory_budget_gib": st.memory_budget_gib,
            "disk_free_gib": st.disk_free_gib,
            "disk_margin_gib": st.disk_margin_gib,
            "usable_disk_gib": st.usable_disk_gib,
            "ram_free_gib": st.ram_free_gib,
            "kv_factor": st.kv_factor,
            "quiet_hours": st.quiet_hours,
            "inside_quiet": st.inside_quiet,
            "large_download_gib": st.large_download_gib,
            "slots": slots,
            "models": models,
            "tools": tools,
        }),
    )
}

/// `POST /models/plan`: strictly dry-run evaluation against this worker's
/// slot budgets, reserves, free disk space, and quiet hours. Never downloads
/// or writes model/config/lock files.
pub(crate) async fn plan_model(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    if let Some(resp) = unauthorized(&state, headers, "/models/plan") {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
            );
        }
    };
    if let Some(resp) = signature_guard(
        &state,
        parts.method.as_str(),
        &parts.uri,
        headers,
        &body_bytes,
        "/models/plan",
    )
    .await
    {
        return resp;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body_bytes) else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "invalid JSON", "code": "invalid_request"}}),
        );
    };
    // Strictly dry-run: download=false, schedule=false regardless of request body.
    let get_req = match parse_get_request(&payload, false, false) {
        Ok(r) => r,
        Err(msg) => {
            return json_reply(
                StatusCode::BAD_REQUEST,
                json!({"error": {"message": msg, "code": "invalid_request"}}),
            );
        }
    };
    let gate_busy = state.download_gate.try_lock().is_err();
    match execute_get(&get_req, &state.state_dir).await {
        Ok(out) => {
            let mut body = out.to_json();
            body["allow_downloads"] = json!(state.allow_downloads);
            body["dry_run"] = json!(true);
            body["code"] = json!(out.code);
            if gate_busy {
                body["download_running"] = json!(true);
            }
            reply(&state, StatusCode::OK, body)
        }
        Err(e) => {
            let status = if e.code == 2 || e.code == 8 {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::BAD_GATEWAY
            };
            json_reply(
                status,
                json!({"error": {"message": e.msg, "code": "plan_failed", "exit_code": e.code}}),
            )
        }
    }
}

/// `POST /models/download`: opt-in, explicitly confirmed, lock-serialized
/// worker model download (or quiet-hours `--schedule`).
pub(crate) async fn download_model(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    // 1. Auth + signature FIRST (always 401 before 403).
    if let Some(resp) = unauthorized(&state, headers, "/models/download") {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
            );
        }
    };
    if let Some(resp) = signature_guard(
        &state,
        parts.method.as_str(),
        &parts.uri,
        headers,
        &body_bytes,
        "/models/download",
    )
    .await
    {
        return resp;
    }
    // 2. Opt-in worker guardrail (403 by default).
    if !state.allow_downloads {
        return json_reply(
            StatusCode::FORBIDDEN,
            json!({"error": {
                "message": "remote model downloads are disabled on this worker (enable with --allow-downloads or allow_downloads: true)",
                "code": "downloads_disabled"
            }}),
        );
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body_bytes) else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "invalid JSON", "code": "invalid_request"}}),
        );
    };
    // 3. Explicit user confirmation gate.
    if payload.get("confirmed").and_then(Value::as_bool) != Some(true) {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {
                "message": "explicit user confirmation required: set confirmed=true after presenting the dry-run plan",
                "code": "confirmation_required"
            }}),
        );
    }
    let schedule = payload
        .get("schedule")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let get_req = match parse_get_request(&payload, !schedule, schedule) {
        Ok(r) => r,
        Err(msg) => {
            return json_reply(
                StatusCode::BAD_REQUEST,
                json!({"error": {"message": msg, "code": "invalid_request"}}),
            );
        }
    };

    // 4. Single-download lock serialization per worker node.
    let Ok(_gate) = state.download_gate.try_lock() else {
        return json_reply(
            StatusCode::CONFLICT,
            json!({"error": {
                "message": "another download is already in progress on this worker",
                "code": "download_in_progress"
            }}),
        );
    };

    let event_node = state.node_id_opt();
    state.events.emit_fields(
        DOWNLOAD_STARTED,
        EventFields::new()
            .node(event_node.clone())
            .model(get_req.name.clone()),
        json!({
            "repo": get_req.repo,
            "capability": get_req.capability,
            "quant": get_req.quant,
            "schedule": schedule,
            "now": get_req.now,
        }),
    );

    match execute_get(&get_req, &state.state_dir).await {
        Ok(out) => {
            if out.code != 0 {
                let status = if out.code == 4 {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::UNPROCESSABLE_ENTITY
                };
                state.events.emit_fields(
                    DOWNLOAD_FAILED,
                    EventFields::new()
                        .node(event_node)
                        .model(Some(out.name.clone())),
                    json!({
                        "repo": out.repo,
                        "code": out.code,
                        "blocked": out.blocked,
                    }),
                );
                let mut body = out.to_json();
                body["code"] = json!(out.code);
                return reply(&state, status, body);
            }
            let mut body = out.to_json();
            body["code"] = json!(0);
            if out.registered {
                // Reload worker runtime config so newly registered models are immediately loadable.
                let cfg_path = state.state_dir.join("config.json");
                if let Ok(reloaded) = Config::load(&cfg_path) {
                    let mut guard = state.rt.lock().await;
                    guard.cfg = reloaded;
                }
                let raw_cfg = load_state_config(&state.state_dir);
                if let Some(entry) = raw_cfg.get("models").and_then(|m| m.get(&out.name)) {
                    body["registered_model"] = entry.clone();
                }
            }
            let ev_type = if out.scheduled {
                DOWNLOAD_SCHEDULED
            } else {
                DOWNLOAD_COMPLETED
            };
            state.events.emit_fields(
                ev_type,
                EventFields::new()
                    .node(event_node)
                    .model(Some(out.name.clone())),
                json!({
                    "repo": out.repo,
                    "capability": out.capability,
                    "quant": out.quant,
                    "size_gib": body["size_gib"],
                    "scheduled": out.scheduled,
                    "registered": out.registered,
                }),
            );
            reply(&state, StatusCode::OK, body)
        }
        Err(e) => {
            state.events.emit_fields(
                DOWNLOAD_FAILED,
                EventFields::new()
                    .node(event_node)
                    .model(get_req.name.clone()),
                json!({"repo": get_req.repo, "error": e.msg, "exit_code": e.code}),
            );
            let is_consent = e.msg.starts_with("license_consent_required:");
            let status = if is_consent {
                StatusCode::PRECONDITION_REQUIRED
            } else if e.code == 4 {
                StatusCode::CONFLICT
            } else if e.code == 2 || e.code == 8 {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::BAD_GATEWAY
            };
            let err_code = if is_consent {
                "license_consent_required"
            } else {
                "download_failed"
            };
            json_reply(
                status,
                json!({"error": {"message": e.msg, "code": err_code, "exit_code": e.code}}),
            )
        }
    }
}

#[cfg(test)]
#[path = "node_models_tests.rs"]
mod tests;
