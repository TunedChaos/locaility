// gateway/src/node_energy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Distributed worker (`locaility-node`) local sensor + UPS telemetry, local
//! on-battery (`OB`/`LB`) GPU auto-unload and load gating, and authenticated
//! HMAC-signed `GET /energy` handler.

use std::sync::Mutex;
use std::time::Duration;

use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::energy::{
    load_config, now_epoch, read_reading, read_ups, Rapl, UpsTracker, UpsTransition,
};
use crate::events::EventFields;
use crate::node::{reply, signature_guard, unauthorized, NodeState};
use crate::runtime;

/// Sanitized worker energy + UPS reading returned by `GET /energy` on
/// `locaility-node` (zero serial numbers, file paths, or secrets).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NodeEnergySnapshot {
    pub ts: i64,
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
    pub total_w: Option<f64>,
    pub cpu_estimated: bool,
    pub wall_w: Option<f64>,
    pub host_wall_w: Option<f64>,
    pub tare_w: Option<f64>,
    pub ups_enabled: bool,
    pub ups_provider: Option<String>,
    pub ups_state: Option<String>,
    pub battery_pct: Option<f64>,
    pub load_pct: Option<f64>,
    pub runtime_s: Option<u64>,
    pub on_battery_active: bool,
    pub block_reason: Option<String>,
}

#[derive(Default)]
struct Inner {
    rapl: Rapl,
    ups_tracker: UpsTracker,
    latest: Option<NodeEnergySnapshot>,
}

#[derive(Default)]
pub(crate) struct NodeEnergyState {
    inner: Mutex<Inner>,
}

impl NodeEnergyState {
    pub(crate) fn block_reason(&self) -> Option<String> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.latest.as_ref().and_then(|s| s.block_reason.clone())
    }
}

/// Sample local GPU/CPU sensors and optional UPS on the worker, advancing the
/// worker's `UpsTracker` and unloading local GPU slots if the worker enters
/// sustained battery (`OB`) or low-battery (`LB`) mode.
pub(crate) async fn sample_once(state: &NodeState) -> NodeEnergySnapshot {
    let cfg_path = state.state_dir.join("config.json");
    let cfg = load_config(Some(&cfg_path));
    let now = now_epoch();

    let mut rapl = {
        let mut g = state.energy.inner.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut g.rapl)
    };
    let reading = if cfg.enabled {
        read_reading(&cfg, &mut rapl, now).await
    } else {
        crate::energy::EnergyReading::default()
    };

    let ups_reading = if cfg.enabled && cfg.ups.enabled {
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

    let (transition, on_battery_active, block_reason) = {
        let mut g = state.energy.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.rapl = rapl;
        if cfg.enabled && cfg.ups.enabled {
            let tr = g.ups_tracker.update(&cfg.ups, ups_reading.as_ref(), now);
            let active = g.ups_tracker.is_on_battery_active();
            let blk = g.ups_tracker.block_reason(&cfg.ups);
            (tr, active, blk)
        } else {
            (UpsTransition::None, false, None)
        }
    };

    // Never hold `state.energy.inner` across `state.rt.lock().await` (avoids lock-order inversion).
    match transition {
        UpsTransition::EnteredBattery { immediate, reason } => {
            eprintln!("locaility-node: UPS on battery: {reason}");
            let mut unloaded = Vec::new();
            if cfg.ups.unload_on_battery {
                let guard = state.rt.lock().await;
                let gpu_slots: Vec<String> = runtime::slots_or_default(&guard.cfg)
                    .into_iter()
                    .filter(|s| {
                        !s.device
                            .as_deref()
                            .is_some_and(|d| d.eq_ignore_ascii_case("cpu"))
                    })
                    .map(|s| s.name)
                    .collect();
                for slot_name in gpu_slots {
                    if guard.unload_slot(None, &slot_name).await.is_ok() {
                        unloaded.push(slot_name);
                    }
                }
            }
            state.events.emit_fields(
                crate::events::ENERGY_UPS_ON_BATTERY,
                EventFields::new().node(state.node_id_opt()),
                json!({
                    "reason": reason,
                    "immediate": immediate,
                    "unloaded_slots": unloaded,
                }),
            );
        }
        UpsTransition::RestoredOnline { reason } => {
            eprintln!("locaility-node: UPS line power restored: {reason}");
            state.events.emit_fields(
                crate::events::ENERGY_UPS_ON_LINE,
                EventFields::new().node(state.node_id_opt()),
                json!({ "reason": reason }),
            );
        }
        UpsTransition::None => {}
    }

    let snap = NodeEnergySnapshot {
        ts: now,
        gpu_w: reading.gpu_w,
        cpu_w: reading.cpu_w,
        total_w,
        cpu_estimated: reading.cpu_estimated,
        wall_w: ups_reading.as_ref().and_then(|u| u.wall_w),
        host_wall_w: ups_reading.as_ref().and_then(|u| u.host_wall_w),
        tare_w: cfg.ups.tare_w,
        ups_enabled: cfg.ups.enabled,
        ups_provider: ups_reading.as_ref().map(|u| u.provider.clone()),
        ups_state: ups_reading.as_ref().map(|u| u.state.as_str().to_string()),
        battery_pct: ups_reading.as_ref().and_then(|u| u.battery_pct),
        load_pct: ups_reading.as_ref().and_then(|u| u.load_pct),
        runtime_s: ups_reading.as_ref().and_then(|u| u.runtime_s),
        on_battery_active,
        block_reason,
    };

    {
        let mut g = state.energy.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.latest = Some(snap.clone());
    }
    snap
}

/// Non-empty reason when local GPU loads on this worker must be blocked due to
/// UPS battery protection.
pub(crate) fn load_block_reason(state: &NodeState) -> Option<String> {
    state.energy.block_reason()
}

/// Background energy + UPS monitor loop on `locaility-node`.
pub(crate) fn spawn_worker_energy_loop(state: NodeState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let cfg = load_config(Some(&state.state_dir.join("config.json")));
            if !cfg.enabled {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            let _ = sample_once(&state).await;
            let interval = cfg.interval_s.max(1);
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    })
}

/// `GET /energy` on `locaility-node`: bearer-token and HMAC-signature guarded.
pub(crate) async fn energy_info(
    State(state): State<NodeState>,
    req: Request<axum::body::Body>,
) -> Response {
    let headers = req.headers();
    if let Some(resp) = unauthorized(&state, headers, "/energy") {
        return resp;
    }
    if let Some(resp) = signature_guard(
        &state,
        req.method().as_str(),
        req.uri(),
        headers,
        &[],
        "/energy",
    )
    .await
    {
        return resp;
    }
    let snap = sample_once(&state).await;
    let body = serde_json::to_value(&snap).unwrap_or_else(|_| json!({}));
    reply(&state, StatusCode::OK, body)
}
