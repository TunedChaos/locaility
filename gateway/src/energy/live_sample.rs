// gateway/src/energy/live_sample.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Instant `1 Hz` live power sample endpoint (`GET /admin/energy/sample?node=local|<worker>`)
//! used by `locaility bench speed`, `locaility bench`, and `scripts/bench-cloud.mjs`
//! to record pre-run idle tares and high-resolution benchmark energy windows.

use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use serde_json::json;

use super::{fleet, gateway_config_path, load_config, now_epoch, read_reading, read_ups, Rapl};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;

static LIVE_RAPL: Mutex<Option<Rapl>> = Mutex::new(None);

#[derive(Debug, Deserialize)]
pub struct SampleQuery {
    pub node: Option<String>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Sample local sensors + optional UPS directly (shared by HTTP `/admin/energy/sample`
/// and offline `locaility bench speed --mode raw`).
pub async fn sample_local_live(cfg: &super::EnergyConfig) -> serde_json::Value {
    let now = now_epoch();
    let ts_ms = now_ms();
    let mut rapl = {
        let mut g = LIVE_RAPL.lock().unwrap_or_else(|e| e.into_inner());
        g.take().unwrap_or_default()
    };
    let reading = if cfg.enabled {
        read_reading(cfg, &mut rapl, now).await
    } else {
        super::EnergyReading::default()
    };
    {
        let mut g = LIVE_RAPL.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(rapl);
    }
    let ups = if cfg.enabled && cfg.ups.enabled {
        let ups_cfg = cfg.ups.clone();
        tokio::time::timeout(
            Duration::from_secs(3),
            tokio::task::spawn_blocking(move || read_ups(&ups_cfg)),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
    } else {
        None
    };
    let total_w = match (reading.gpu_w, reading.cpu_w) {
        (Some(g), Some(c)) => Some(g + c),
        (Some(g), None) => Some(g),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    };
    json!({
        "node": "local",
        "ts_ms": ts_ms,
        "gpu_w": reading.gpu_w,
        "cpu_w": reading.cpu_w,
        "total_w": total_w,
        "cpu_estimated": reading.cpu_estimated,
        "wall_w": ups.as_ref().and_then(|u| u.wall_w),
        "host_wall_w": ups.as_ref().and_then(|u| u.host_wall_w),
        "tare_w": cfg.ups.tare_w,
        "ups_state": ups.as_ref().map(|u| u.state.as_str()),
        "cost_per_kwh": cfg.cost_per_kwh,
        "currency": cfg.currency,
    })
}

/// `GET /admin/energy/sample?node=local|<worker>`: admin-authed instant power reading.
pub async fn handle_live_sample(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SampleQuery>,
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
        let body = sample_local_live(&ecfg).await;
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
                "ts_ms": now_ms(),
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
            use axum::response::IntoResponse;
            GatewayError::backend_error(format!("node '{node_name}' energy sample failed: {e}"))
                .into_response()
        }
    }
}
