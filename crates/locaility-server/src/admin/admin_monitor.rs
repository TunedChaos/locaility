// crates/locaility-server/src/admin/admin_monitor.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `GET /admin/monitor` endpoint and background resource/crash sampler for the
//! live gateway daemon.

use std::path::{Path, PathBuf};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use serde_json::json;

use crate::monitor::{
    build_payload, insert_events, insert_sample, load_config, now_epoch, oom_kill_count,
    prune_and_downsample, record_oom_delta, sample_once, scan_crash_sources,
};
use crate::state::AppState;

fn gateway_config_path(state: &AppState) -> PathBuf {
    state
        .config_path
        .clone()
        .unwrap_or_else(|| crate::resources::state_dir().join("config.json"))
}

#[derive(Debug, Deserialize)]
pub struct MonitorQuery {
    around: Option<String>,
    before: Option<i64>,
    after: Option<i64>,
    events_limit: Option<usize>,
}

/// `GET /admin/monitor`: latest sample, recent events, and a forensics window
/// around a selected time (default: the latest crash/OOM event).
pub async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<MonitorQuery>,
) -> Response {
    if !crate::admin::authorized(&state, &headers) {
        return crate::error::unauthorized_response();
    }
    let cfg = load_config(&gateway_config_path(&state));
    let around = q.around.unwrap_or_else(|| "latest".to_string());
    let before = q.before.unwrap_or(300);
    let after = q.after.unwrap_or(60);
    let events_limit = q.events_limit.unwrap_or(20);
    let usage = state.usage.conn_handle();
    let payload = tokio::task::spawn_blocking(move || {
        let conn = usage.lock().unwrap_or_else(|e| e.into_inner());
        build_payload(
            &conn,
            &cfg,
            &around,
            before,
            after,
            events_limit,
            now_epoch(),
        )
    })
    .await
    .unwrap_or_else(|_| Err("monitor query failed".to_string()));
    match payload {
        Ok(v) => crate::error::json_response(StatusCode::OK, &v),
        Err(e) => crate::error::json_response(
            StatusCode::BAD_REQUEST,
            &json!({"error": {"message": e, "type": "invalid_request_error"}}),
        ),
    }
}

/// Spawn the background resource and crash forensics sampler.
pub fn spawn_sampler(state: AppState) {
    let cfg_path = gateway_config_path(&state);
    let mon_state_dir = cfg_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::resources::state_dir);
    tokio::spawn(async move {
        let mut cpu_prev: Option<(u64, u64)> = None;
        let mut oom_prev: Option<u64> = None;
        let mut swap_baseline: Option<f64> = None;
        let mut last_crash = 0i64;
        let mut last_prune = 0i64;
        loop {
            let cfg = load_config(&cfg_path);
            if !cfg.enabled {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
            let interval = cfg.interval_s.max(1);
            tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
            let (sample, cur) = sample_once(cpu_prev.take(), cfg.top_procs);
            cpu_prev = cur;
            let evicted = crate::runtime::thrash_guard::evict_nvme_slots_on_swap_spike(
                &mon_state_dir,
                &mut swap_baseline,
                sample.ram_total_gib,
                sample.ram_avail_gib,
                sample.swap_used_gib,
            );
            let top = sample.top_procs.first().cloned();
            let usage = state.usage.clone();
            let resolution = cfg.interval_s as i64;
            let _ = tokio::task::spawn_blocking(move || {
                let conn = usage.conn_handle();
                let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                let _ = insert_sample(&conn, &sample, resolution);
                for (slot, pid, summary) in evicted {
                    crate::reserve_gate::release_drive_slot(&slot);
                    let _ = conn.execute(
                        "INSERT OR IGNORE INTO monitor_events (ts, kind, process, pid, source, summary)
                         VALUES (?1, 'drive_thrash_evict', ?2, ?3, 'thrash_guard', ?4)",
                        rusqlite::params![sample.ts, slot, pid, summary],
                    );
                }
            })
            .await;

            let now = now_epoch();
            if now - last_crash >= 30 {
                last_crash = now;
                let cur_oom = oom_kill_count();
                let oom_delta = match (cur_oom, oom_prev) {
                    (Some(cur), Some(prev)) if cur > prev => Some(cur - prev),
                    _ => None,
                };
                if let Some(cur) = cur_oom {
                    oom_prev = Some(cur);
                }
                let usage = state.usage.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let conn = usage.conn_handle();
                    let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                    let events = scan_crash_sources(now);
                    let _ = insert_events(&conn, &events);
                    if let Some(delta) = oom_delta {
                        let _ = record_oom_delta(&conn, now, delta, top.as_ref());
                    }
                })
                .await;
            }
            if now - last_prune >= 600 {
                last_prune = now;
                let usage = state.usage.clone();
                let (raw_hours, days) = (cfg.raw_retention_hours, cfg.retention_days);
                let _ = tokio::task::spawn_blocking(move || {
                    let conn = usage.conn_handle();
                    let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = prune_and_downsample(&conn, now, raw_hours, days);
                })
                .await;
            }
        }
    });
}
