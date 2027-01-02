// crates/locaility-server/src/admin/admin_energy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP endpoints (`GET /admin/energy`, `POST /admin/energy`,
//! `GET /admin/energy/sample`) and background energy/UPS sampler for the live
//! gateway daemon.

use std::collections::BTreeMap;
use std::path::PathBuf;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use crate::config::NodeConfig;
use crate::energy::{
    build_payload, build_sample, config_api, config_summary_json, current_reset_gen, fleet,
    insert_sample, integrate, live_sample, load_config, now_epoch, prune, publish_latest,
    publish_ups_snapshot, read_reading, read_ups, EnergyReading, Rapl, UpsTracker, UpsTransition,
    WhState,
};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;

const MAX_ENERGY_BODY_BYTES: usize = 16 * 1024;

#[derive(Debug, Deserialize)]
pub struct EnergyQuery {
    range: Option<String>,
}

pub fn gateway_config_path(state: &AppState) -> PathBuf {
    state
        .config_path
        .clone()
        .unwrap_or_else(|| crate::resources::state_dir().join("config.json"))
}

/// `GET /admin/energy?range=today|24h|7d|30d`: latest reading, range summary,
/// config summary, and the scheduling hint.
pub async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<EnergyQuery>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let cfg = load_config(Some(&gateway_config_path(&state)));
    let range = q.range.unwrap_or_else(|| "today".to_string());
    let state_dir = crate::resources::state_dir();
    let usage = state.usage.conn_handle();
    let payload = tokio::task::spawn_blocking(move || {
        let conn = usage.lock().unwrap_or_else(|e| e.into_inner());
        build_payload(&conn, &cfg, &range, now_epoch(), &state_dir)
    })
    .await
    .unwrap_or_else(|_| Err("energy query failed".to_string()));
    match payload {
        Ok(v) => json_response(StatusCode::OK, &v),
        Err(e) => json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": e, "type": "invalid_request_error"}}),
        ),
    }
}

/// `POST /admin/energy`: update end-user `cost_per_kwh`, `currency`, `tare_w`,
/// `nominal_watts`, or `ups_enabled` in `config.json`.
pub async fn handle_update_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let body_val = match crate::safe_json::parse_bounded_json_object(&body, MAX_ENERGY_BODY_BYTES) {
        Ok(v) => v,
        Err(msg) => return GatewayError::invalid_request(msg).into_response(),
    };
    let patch = match config_api::parse_energy_patch_value(&body_val) {
        Ok(p) => p,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    if let Err(e) = config_api::validate_energy_patch(&patch) {
        return GatewayError::invalid_request(e).into_response();
    }
    let cfg_path = gateway_config_path(&state);
    let updated = tokio::task::spawn_blocking(move || {
        config_api::apply_patch_to_config_path(&cfg_path, &patch)
    })
    .await
    .unwrap_or_else(|_| Err("energy config update panicked".to_string()));
    match updated {
        Ok(cfg) => json_response(
            StatusCode::OK,
            &json!({
                "ok": true,
                "config": config_summary_json(&cfg),
            }),
        ),
        Err(e) => GatewayError::invalid_request(e).into_response(),
    }
}

/// `GET /admin/energy/sample?node=local|<worker>`: admin-authed instant power reading.
pub async fn handle_live_sample(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<live_sample::SampleQuery>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    let ecfg = load_config(Some(&gateway_config_path(&state)));
    let node_name = q
        .node
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local");

    if node_name == "local" {
        let body = live_sample::sample_local_live(&ecfg).await;
        return json_response(StatusCode::OK, &body);
    }

    let node_cfg = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        cfg.nodes.get(node_name).cloned()
    };
    let Some(node) = node_cfg else {
        return json_response(
            StatusCode::NOT_FOUND,
            &json!({"error": {"message": format!("unknown node '{node_name}'"), "type": "invalid_request_error"}}),
        );
    };
    match fleet::probe_remote_node_energy(node_name, &node, node.timeout_s.clamp(0.5, 4.0)).await {
        Ok(snap) => json_response(
            StatusCode::OK,
            &json!({
                "node": node_name,
                "ts_ms": live_sample::now_ms(),
                "gpu_w": snap.gpu_w,
                "cpu_w": snap.cpu_w,
                "total_w": snap.total_w,
                "cpu_estimated": snap.cpu_estimated,
                "wall_w": snap.wall_w,
                "host_wall_w": snap.host_wall_w,
                "tare_w": snap.tare_w,
                "ups_state": snap.ups_state,
                "cost_per_kwh": ecfg.cost_per_kwh,
                "currency": ecfg.currency,
            }),
        ),
        Err(e) => {
            GatewayError::backend_error(format!("node '{node_name}' energy sample failed: {e}"))
                .into_response()
        }
    }
}

/// Spawn the background energy sampler.
pub fn spawn_sampler(state: AppState) {
    let cfg_path = gateway_config_path(&state);
    tokio::spawn(async move {
        let mut rapl = Rapl::default();
        let mut ups_tracker = UpsTracker::default();
        let mut prev: Option<(i64, EnergyReading, WhState)> = None;
        let mut remote_prev = BTreeMap::new();
        let mut last_prune = 0i64;
        let mut seen_reset_gen = current_reset_gen();
        loop {
            let cfg = load_config(Some(&cfg_path));
            if !cfg.enabled {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
            let interval = cfg.interval_s.max(1);
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            let cur_reset_gen = current_reset_gen();
            if cur_reset_gen != seen_reset_gen {
                seen_reset_gen = cur_reset_gen;
                prev = None;
                remote_prev.clear();
            }
            let now = now_epoch();
            let mut reading = read_reading(&cfg, &mut rapl, now).await;
            let ups_reading = if cfg.ups.enabled {
                let ups_cfg = cfg.ups.clone();
                tokio::task::spawn_blocking(move || read_ups(&ups_cfg))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            if let Some(ref ur) = ups_reading {
                reading.wall_w = ur.wall_w;
            }
            if cfg.ups.enabled {
                let transition = ups_tracker.update(&cfg.ups, ups_reading.as_ref(), now);
                let block = ups_tracker.block_reason(&cfg.ups);
                publish_ups_snapshot(
                    ups_reading.clone(),
                    ups_tracker.is_on_battery_active(),
                    block,
                    now,
                );
                match transition {
                    UpsTransition::EnteredBattery { immediate, reason } => {
                        eprintln!("locaility-gateway: UPS on battery: {reason}");
                        let unloaded = if cfg.ups.unload_on_battery {
                            state.scheduler.unload_local_for_ups(immediate).await
                        } else {
                            Vec::new()
                        };
                        state.events.emit(
                            crate::events::ENERGY_UPS_ON_BATTERY,
                            json!({
                                "reason": reason,
                                "immediate": immediate,
                                "unloaded_slots": unloaded,
                                "ups": ups_reading,
                            }),
                        );
                    }
                    UpsTransition::RestoredOnline { reason } => {
                        eprintln!("locaility-gateway: UPS line power restored: {reason}");
                        state.events.emit(
                            crate::events::ENERGY_UPS_ON_LINE,
                            json!({
                                "reason": reason,
                                "ups": ups_reading,
                            }),
                        );
                        state.scheduler.notify_waiters();
                    }
                    UpsTransition::None => {}
                }
            } else {
                publish_ups_snapshot(None, false, None, now);
            }
            let (wh, elapsed) = integrate(prev.take(), now, reading, interval);
            prev = Some((now, reading, wh));
            let sample = build_sample(now, &reading, wh, elapsed.max(0.0));
            publish_latest(&sample);
            fleet::publish_local_sample(&sample);
            let remote_nodes: Vec<(String, NodeConfig)> = {
                let gcfg = state.config.read().unwrap_or_else(|e| e.into_inner());
                gcfg.nodes
                    .iter()
                    .filter(|(name, n)| name.as_str() != "local" && n.enabled)
                    .map(|(name, n)| (name.clone(), n.clone()))
                    .collect()
            };
            fleet::poll_and_store_remote_nodes(
                remote_nodes,
                &state.usage,
                now,
                interval,
                &mut remote_prev,
            )
            .await;
            let usage = state.usage.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let conn = usage.conn_handle();
                let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                let _ = insert_sample(&conn, &sample);
            })
            .await;
            if now - last_prune >= 600 {
                last_prune = now;
                let usage = state.usage.clone();
                let days = cfg.retention_days;
                let _ = tokio::task::spawn_blocking(move || {
                    let conn = usage.conn_handle();
                    let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = prune(&conn, now, days);
                })
                .await;
            }
        }
    });
}
