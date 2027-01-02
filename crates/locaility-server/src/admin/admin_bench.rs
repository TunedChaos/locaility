// crates/locaility-server/src/admin/admin_bench.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `GET /admin/bench/speed`: latest stored throughput benchmarks per `(model, mode)`
//! from `speed_benchmarks` (issue #85). Same admin auth as `/admin/slots`.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::bench::calibrate_fleet::{build_calibration_matrix, parse_modes_csv};
use crate::bench::speed_store::{latest_by_model, open as open_speed_store, SpeedBenchRow};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::finder::fit_tiers::build_fleet_fit_report;
use crate::state::AppState;

/// `GET /admin/bench/speed`: returns `{"source": "measured" | "empty", "results": [...]}`.
pub async fn speed(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let state_dir = crate::resources::state_dir();
    let payload = tokio::task::spawn_blocking(move || build_speed_payload(&state_dir))
        .await
        .unwrap_or_else(|_| json!({ "source": "empty", "results": [] }));
    json_response(StatusCode::OK, &payload)
}

pub fn build_speed_payload(state_dir: &std::path::Path) -> Value {
    if !state_dir.join("locaility.db").is_file() {
        return json!({ "source": "empty", "results": [] });
    }
    let Ok(conn) = open_speed_store(state_dir) else {
        return json!({ "source": "empty", "results": [] });
    };
    let rows = latest_by_model(&conn, None).unwrap_or_default();
    if rows.is_empty() {
        return json!({ "source": "empty", "results": [] });
    }
    let results: Vec<Value> = rows.iter().map(SpeedBenchRow::to_json).collect();
    json!({
        "source": "measured",
        "results": results,
    })
}

/// `GET /admin/find/fit`: return 4-tier fleet fit report for configured or curated models.
pub async fn find_fit_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_dir = state.usage.state_dir.clone();
    let payload = tokio::task::spawn_blocking(move || {
        build_fleet_fit_report(&cfg, &state_dir, None, None, None)
    })
    .await
    .unwrap_or_else(|_| json!({ "matrix": [], "curated_catalog": [] }));
    json_response(StatusCode::OK, &payload)
}

/// `POST /admin/find/fit`: evaluate 4-tier fit for a specific target repo/model, weight, or MoE geometry.
pub async fn find_fit_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let target = body
        .get("target")
        .and_then(Value::as_str)
        .map(str::to_string);
    let weight_gib = body
        .get("weight_gib")
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite() && *x > 0.0);
    let moe = match (
        body.get("expert_count").and_then(Value::as_u64),
        body.get("expert_used_count").and_then(Value::as_u64),
    ) {
        (Some(e), Some(u)) if e >= 2 && u >= 1 => Some((e as u32, (u as u32).min(e as u32))),
        _ => None,
    };
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_dir = state.usage.state_dir.clone();
    let payload = tokio::task::spawn_blocking(move || {
        build_fleet_fit_report(&cfg, &state_dir, target.as_deref(), weight_gib, moe)
    })
    .await
    .unwrap_or_else(|_| json!({ "matrix": [], "curated_catalog": [] }));
    json_response(StatusCode::OK, &payload)
}

/// `GET /admin/bench/calibrate`: preview the multi-node x 4-tier calibration matrix.
pub async fn calibrate_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_dir = state.usage.state_dir.clone();
    let payload = tokio::task::spawn_blocking(move || {
        let cells = build_calibration_matrix(&cfg, &state_dir, &["all".into()], &[], &[]);
        json!({ "dry_run": true, "cells": cells })
    })
    .await
    .unwrap_or_else(|_| json!({ "dry_run": true, "cells": [] }));
    json_response(StatusCode::OK, &payload)
}

/// `POST /admin/bench/calibrate`: preview or seed physics/empirical calibration cells across nodes & modes.
pub async fn calibrate_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let nodes: Vec<String> = body
        .get("nodes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_else(|| vec!["all".to_string()]);
    let models: Vec<String> = body
        .get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let modes = match body.get("modes").and_then(Value::as_str) {
        Some(csv) if !csv.trim().is_empty() => match parse_modes_csv(csv) {
            Ok(m) => m,
            Err(e) => return GatewayError::invalid_request(e).into_response(),
        },
        _ => Vec::new(),
    };
    let seed_priors = body
        .get("seed_priors")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_dir = state.usage.state_dir.clone();
    let payload = tokio::task::spawn_blocking(move || {
        let cells = build_calibration_matrix(&cfg, &state_dir, &nodes, &models, &modes);
        let mut seeded_count = 0usize;
        if seed_priors {
            if let Ok(conn) = crate::scorecard::store::open_readwrite(&state_dir) {
                let now = crate::clock::utc_now_iso();
                for c in cells.iter().filter(|c| c.fits && c.installed) {
                    let key = crate::scorecard::ScorecardKey::new(
                        &c.node,
                        &c.arm_fingerprint,
                        &c.model,
                        crate::selector::Tier::Large,
                    );
                    let mut card = crate::scorecard::ModelScorecard::ephemeral_neutral_prior(
                        key,
                        cfg.router.prior_strength,
                        &now,
                    );
                    card.ewma_tok_s = c.est_tok_s;
                    card.is_seeded = true;
                    card.prior_source = format!("physics_{}", c.mode);
                    if crate::scorecard::store::seed_prior_if_absent(&conn, &card).unwrap_or(false)
                    {
                        seeded_count += 1;
                    }
                }
            }
        }
        json!({
            "dry_run": !seed_priors,
            "seeded_priors": seeded_count,
            "cells": cells,
        })
    })
    .await
    .unwrap_or_else(|_| json!({ "dry_run": true, "seeded_priors": 0, "cells": [] }));
    json_response(StatusCode::OK, &payload)
}

/// `GET /admin/find/challengers`: discover efficiency, tier-gap, and quality challengers per role.
pub async fn find_challengers_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(params): axum::extract::Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let role = params
        .get("role")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let source = params
        .get("source")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "leaderboard".to_string());
    let node = params
        .get("node")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| (1..=20).contains(&n))
        .unwrap_or(5);
    let opts = crate::finder::challengers::ChallengerOpts {
        role,
        source,
        node,
        limit,
        max_gb: None,
        seed_priors: false,
    };
    let state_dir = state.usage.state_dir.clone();
    match crate::finder::challengers::discover_challengers(&opts, &state_dir).await {
        Ok(rep) => json_response(
            StatusCode::OK,
            &serde_json::to_value(rep).unwrap_or_default(),
        ),
        Err(e) => GatewayError::invalid_request(e.msg).into_response(),
    }
}

/// `POST /admin/bench/challenge`: run or dry-run the ascending quick-bench verification ladder.
pub async fn challenge_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let role = body
        .get("role")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_string());
    let cases = body
        .get("cases")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, 16))
        .or(Some(3));
    let dry_run = body.get("dry_run").and_then(Value::as_bool).unwrap_or(true);
    let promote = body
        .get("promote")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let full = body.get("full").and_then(Value::as_bool).unwrap_or(false);
    let quality_floor = body
        .get("quality_floor")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && (0.50..=1.0).contains(v))
        .unwrap_or(0.90);
    let opts = crate::bench::ladder::ChallengeOpts {
        role,
        max_cases: cases,
        full,
        promote,
        now: true,
        dry_run,
        json_out: true,
        quality_floor,
    };
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_dir = state.usage.state_dir.clone();
    match crate::bench::ladder::run_challenge_ladder(&opts, &state_dir, &cfg).await {
        Ok(rep) => {
            if rep.roles.iter().any(|r| r.promoted) {
                if let Ok(reloaded) = crate::config::Config::load(&state_dir.join("config.json")) {
                    if let Ok(mut guard) = state.config.write() {
                        *guard = reloaded;
                    }
                }
            }
            json_response(
                StatusCode::OK,
                &serde_json::to_value(rep).unwrap_or_default(),
            )
        }
        Err(msg) => GatewayError::invalid_request(msg).into_response(),
    }
}

/// `POST /admin/router/decide`: dry-run prompt/task routing decision simulator.
pub async fn router_decide_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let prompt = body
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let task = body
        .get("task")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tier = body
        .get("tier")
        .and_then(Value::as_str)
        .and_then(crate::selector::Tier::parse);
    let urgency = body
        .get("urgency")
        .and_then(Value::as_str)
        .and_then(crate::config::RequestUrgency::parse);
    let optimize = body
        .get("optimize")
        .and_then(Value::as_str)
        .and_then(crate::config::OptimizationProfile::parse);
    let allow_swap = body
        .get("allow_swap")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let harness_req = body
        .get("harness")
        .and_then(Value::as_str)
        .map(str::to_string);
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let slots = state.scheduler.slot_snapshots();
    let state_dir = state.usage.state_dir.clone();
    let payload = tokio::task::spawn_blocking(move || {
        let exp = crate::bandit_rightsize::explain_decision(
            &cfg,
            &slots,
            &state_dir,
            &prompt,
            task.as_deref(),
            tier,
            urgency,
            optimize,
            allow_swap,
        );
        let mut out = serde_json::to_value(&exp).unwrap_or_default();
        let raw_cfg = crate::cli_kit::load_config_json(&state_dir);
        let eff_sel = harness_req
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                raw_cfg
                    .pointer("/harness/id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "auto".to_string());

        if crate::harness::is_valid_auto_selector(&eff_sel) {
            let pool = crate::harness::auto_select::resolve_auto_harness_pool(&state_dir, &raw_cfg);
            let intent = crate::harness::auto_select::parse_auto_intent(
                Some(&eff_sel),
                task.as_deref(),
                Some(&prompt),
                false,
            )
            .unwrap_or(crate::harness::auto_select::AutoHarnessIntent::General);
            let eff_tier = crate::selector::Tier::parse(&exp.inferred_tier)
                .unwrap_or(crate::selector::Tier::Medium);
            let joint = crate::bandit_joint::rank_joint_arms(
                &cfg,
                &slots,
                &pool.eligible,
                &state_dir,
                intent,
                eff_tier,
                task.as_deref(),
                false,
                Some(0x5eed_cafe),
            );
            if let Some(obj) = out.as_object_mut() {
                let chosen_model = obj
                    .get("chosen_model")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if let Some(top) = joint.first() {
                    obj.insert("harness".into(), json!(top.harness));
                    obj.insert("harness_mode".into(), json!("auto"));
                    obj.insert("harness_cmd_hint".into(), json!(top.cmd_hint));
                }
                if let Some(up) = crate::harness::upgrade_advisor::evaluate_uninstalled_upgrade(
                    &state_dir,
                    &raw_cfg,
                    &cfg,
                    &slots,
                    &pool.eligible,
                    chosen_model.as_deref(),
                    intent,
                    eff_tier,
                    task.as_deref().or(Some(&prompt)),
                ) {
                    obj.insert(
                        "recommended_harness_install".into(),
                        serde_json::to_value(up).unwrap_or(Value::Null),
                    );
                }
                obj.insert(
                    "joint_arms".into(),
                    serde_json::to_value(joint.into_iter().take(6).collect::<Vec<_>>())
                        .unwrap_or_else(|_| json!([])),
                );
            }
        } else if let Ok(entries) = crate::harness::load_harnesses(&state_dir) {
            if let Some(entry) = entries.iter().find(|e| e.id == eff_sel) {
                let chosen_m = out
                    .get("chosen_model")
                    .and_then(Value::as_str)
                    .unwrap_or("auto:code")
                    .to_string();
                let cmd_hint =
                    crate::harness::auto_select::format_harness_cmd_hint(entry, &chosen_m, false);
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("harness".into(), json!(entry.id));
                    obj.insert("harness_mode".into(), json!("pinned"));
                    obj.insert("harness_cmd_hint".into(), json!(cmd_hint));
                }
            }
        }
        out
    })
    .await
    .unwrap_or_else(|_| json!({ "arms": [] }));
    json_response(StatusCode::OK, &payload)
}

/// `GET /admin/router/radar`: active optimization profile, calibration coverage, pain signals, and Pareto recommendations.
pub async fn router_radar_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let slots = state.scheduler.slot_snapshots();
    let state_dir = state.usage.state_dir.clone();
    let rep = crate::bench::auto_probe::build_radar_report(&cfg, &slots, &state_dir).await;
    json_response(
        StatusCode::OK,
        &serde_json::to_value(rep).unwrap_or_default(),
    )
}

/// `POST /admin/router/radar/probe`: run one cooperative micro-calibration probe on the next uncalibrated arm.
pub async fn router_radar_probe_post(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (queued, running) = state.scheduler.queued_and_running();
    if queued > 0 || running > 0 {
        return GatewayError::invalid_request(
            "traffic is currently active; wait for slots to become idle before probing".to_string(),
        )
        .into_response();
    }
    if crate::bench::auto_probe::any_slot_transitioning(&state.scheduler.snapshot_slots()) {
        return GatewayError::invalid_request(
            "a slot is currently loading or unloading; wait for slots to settle before probing"
                .to_string(),
        )
        .into_response();
    }
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let slots = state.scheduler.slot_snapshots();
    let state_dir = state.usage.state_dir.clone();
    let qh = crate::bench::auto_probe::is_quiet_hours_now(&state_dir);
    let probed = if cfg.runtime == "static" {
        None
    } else {
        crate::bench::auto_probe::run_one_micro_probe(
            &state_dir,
            &cfg,
            &slots,
            if qh { 2 } else { 1 },
            qh,
        )
        .await
        .ok()
        .flatten()
    };
    let radar = crate::bench::auto_probe::build_radar_report(&cfg, &slots, &state_dir).await;
    json_response(
        StatusCode::OK,
        &json!({
            "probed": probed,
            "radar": radar,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_speed_payload_reports_empty_then_measured() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-admin-bench");
        assert_eq!(build_speed_payload(&dir)["source"], "empty");
        let conn = open_speed_store(&dir).unwrap();
        let row = SpeedBenchRow {
            id: None,
            measured_at: "2026-12-26T08:00:00Z".to_string(),
            mode: "served".to_string(),
            model: "qwen4".to_string(),
            hf_repo: Some("org/qwen4".to_string()),
            quant: Some("IQ4_XS".to_string()),
            file_bytes: None,
            arch: Some("moe".to_string()),
            active_params_b: None,
            ctx: Some(131072),
            backend: Some("Vulkan".to_string()),
            device: Some("Vulkan0".to_string()),
            backend_build: Some("13146".to_string()),
            profile: Some("llamacpp-single".to_string()),
            gpu_class: Some("RDNA3".to_string()),
            gpu_memory_gib: Some(24.0),
            pp_tok_s: Some(2400.0),
            tg_tok_s: Some(152.3),
            tg_stddev: Some(0.4),
            ttft_ms: Some(18.2),
            repeats: 5,
            details: json!({"settings": {"flash-attn": "on"}}),
        };
        crate::bench::speed_store::insert_speed_run(&conn, &row).unwrap();
        drop(conn);
        let p = build_speed_payload(&dir);
        assert_eq!(p["source"], "measured");
        assert_eq!(p["results"][0]["model"], "qwen4");
        assert_eq!(p["results"][0]["tg_tok_s"], 152.3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
