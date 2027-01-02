// crates/locaility-domain/src/energy/fleet.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinator-side distributed worker energy polling (`GET /energy`),
//! `node_energy_samples` SQLite persistence, and multi-node fleet wall-power
//! rollups for `GET /admin/energy`, `GET /admin/nodes`, and `/dashboard`.

use std::collections::BTreeMap;
use std::sync::Mutex;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::report::{range_start, segment_kwh, RangeSummary};
use super::store::{integrate, EnergySample, WhState};
use super::{EnergyConfig, EnergyReading};
use crate::config::NodeConfig;
use crate::usage::UsageDb;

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

/// Stored row in `node_energy_samples` (`PRIMARY KEY (node, ts)`).
#[derive(Debug, Clone, Serialize)]
pub struct NodeEnergyRow {
    pub node: String,
    pub ts: i64,
    pub gpu_w: Option<f64>,
    pub cpu_w: Option<f64>,
    pub total_w: Option<f64>,
    pub wall_w: Option<f64>,
    pub tare_w: Option<f64>,
    pub interval_s: f64,
    pub gpu_wh: f64,
    pub cpu_wh: f64,
    pub wall_wh: f64,
    pub cpu_estimated: bool,
    pub ups_state: Option<String>,
    pub battery_pct: Option<f64>,
}

static FLEET_LATEST: Mutex<BTreeMap<String, NodeEnergySnapshot>> = Mutex::new(BTreeMap::new());
static LOCAL_LATEST_SAMPLE: Mutex<Option<EnergySample>> = Mutex::new(None);

pub fn publish_local_sample(s: &EnergySample) {
    let mut g = LOCAL_LATEST_SAMPLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *g = Some(*s);
}

pub fn latest_local_sample() -> Option<EnergySample> {
    *LOCAL_LATEST_SAMPLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub fn latest_remote_snapshot(node: &str) -> Option<NodeEnergySnapshot> {
    let g = FLEET_LATEST.lock().unwrap_or_else(|e| e.into_inner());
    g.get(node).cloned()
}

pub fn clear_runtime_snapshots() {
    let mut ls = LOCAL_LATEST_SAMPLE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *ls = None;
    let mut fl = FLEET_LATEST.lock().unwrap_or_else(|e| e.into_inner());
    fl.clear();
}

/// Sum measured Wh across `"local"` and remote `shard_nodes` during a sharded request.
pub fn estimate_sharded_measured_wh(
    conn: &Connection,
    shard_nodes: &[String],
    latency_ms: Option<i64>,
) -> Option<f64> {
    let ms = latency_ms.filter(|&v| v > 0)? as f64;
    let hours = ms / 3_600_000.0;
    let nodes = crate::sharding::split::normalize_shard_nodes(shard_nodes);
    let mut sum_w = 0.0;
    let mut any = false;
    for node in &nodes {
        let w_opt: Option<f64> = if node == "local" {
            conn.query_row(
                "SELECT COALESCE(wall_w, total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
                 FROM energy_samples ORDER BY ts DESC LIMIT 1",
                [],
                |r| r.get::<_, Option<f64>>(0),
            )
            .ok()
            .flatten()
        } else {
            conn.query_row(
                "SELECT CASE
                            WHEN wall_w IS NOT NULL THEN MAX(0.0, wall_w - COALESCE(tare_w, 0.0))
                            ELSE COALESCE(total_w, gpu_w + COALESCE(cpu_w, 0.0), gpu_w, cpu_w)
                        END
                 FROM node_energy_samples WHERE node = ?1 ORDER BY ts DESC LIMIT 1",
                rusqlite::params![node],
                |r| r.get::<_, Option<f64>>(0),
            )
            .ok()
            .flatten()
        };
        if let Some(w) = w_opt.filter(|v| v.is_finite() && *v > 0.0) {
            sum_w += w;
            any = true;
        }
    }
    any.then_some((sum_w * hours).max(0.0))
}

#[doc(hidden)]
pub fn clear_fleet_snapshots() {
    clear_runtime_snapshots();
}

/// Probe a remote `locaility-node` worker's signed `GET /energy` endpoint.
pub async fn probe_remote_node_energy(
    name: &str,
    node: &NodeConfig,
    timeout_s: f64,
) -> Result<NodeEnergySnapshot, String> {
    crate::node_transport::validate_node_transport_url(&node.url, node.allow_plaintext)?;
    let url = format!("{}/energy", node.url.trim_end_matches('/'));
    let hdrs = crate::node_transport::coordinator_headers(
        &node.token_env,
        node.signing_key_env.as_deref(),
        "GET",
        &url,
        &[],
    );
    let (status, body) = crate::http_client::http_json_ca(
        "GET",
        &url,
        &hdrs,
        Vec::new(),
        timeout_s,
        node.ca_cert.as_deref(),
    )
    .await?;
    if status != 200 {
        return Err(format!("energy endpoint returned HTTP {status}"));
    }
    crate::node_auth::verify_worker_identity(
        node.node_id.as_deref(),
        None,
        body.get("node_id").and_then(Value::as_str),
        name,
    )?;
    let snap: NodeEnergySnapshot = serde_json::from_value(body)
        .map_err(|e| format!("invalid /energy payload from '{name}': {e}"))?;
    {
        let mut g = FLEET_LATEST.lock().unwrap_or_else(|e| e.into_inner());
        g.insert(name.to_string(), snap.clone());
    }
    Ok(snap)
}

/// Insert or update one remote node sample row (`ON CONFLICT(node, ts)`).
pub fn insert_node_sample(conn: &Connection, r: &NodeEnergyRow) -> Result<(), String> {
    conn.execute(
        "INSERT INTO node_energy_samples
           (node, ts, gpu_w, cpu_w, total_w, wall_w, tare_w, interval_s,
            gpu_wh, cpu_wh, wall_wh, cpu_estimated, ups_state, battery_pct)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(node, ts) DO UPDATE SET
           gpu_w=excluded.gpu_w, cpu_w=excluded.cpu_w, total_w=excluded.total_w,
           wall_w=excluded.wall_w, tare_w=excluded.tare_w, interval_s=excluded.interval_s,
           gpu_wh=excluded.gpu_wh, cpu_wh=excluded.cpu_wh, wall_wh=excluded.wall_wh,
           cpu_estimated=excluded.cpu_estimated, ups_state=excluded.ups_state,
           battery_pct=excluded.battery_pct",
        rusqlite::params![
            r.node,
            r.ts,
            r.gpu_w,
            r.cpu_w,
            r.total_w,
            r.wall_w,
            r.tare_w,
            r.interval_s,
            r.gpu_wh,
            r.cpu_wh,
            r.wall_wh,
            i64::from(r.cpu_estimated),
            r.ups_state,
            r.battery_pct,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn map_node_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NodeEnergyRow> {
    Ok(NodeEnergyRow {
        node: row.get(0)?,
        ts: row.get(1)?,
        gpu_w: row.get(2)?,
        cpu_w: row.get(3)?,
        total_w: row.get(4)?,
        wall_w: row.get(5)?,
        tare_w: row.get(6)?,
        interval_s: row.get(7)?,
        gpu_wh: row.get(8)?,
        cpu_wh: row.get(9)?,
        wall_wh: row.get(10)?,
        cpu_estimated: row.get::<_, i64>(11).unwrap_or(0) != 0,
        ups_state: row.get(12)?,
        battery_pct: row.get(13)?,
    })
}

pub fn distinct_remote_nodes(conn: &Connection) -> Vec<String> {
    let Ok(mut stmt) =
        conn.prepare("SELECT DISTINCT node FROM node_energy_samples ORDER BY node ASC")
    else {
        return Vec::new();
    };
    stmt.query_map([], |r| r.get::<_, String>(0))
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

pub fn node_sample_before(conn: &Connection, node: &str, ts: i64) -> Option<NodeEnergyRow> {
    conn.query_row(
        "SELECT node, ts, gpu_w, cpu_w, total_w, wall_w, tare_w, interval_s,
                gpu_wh, cpu_wh, wall_wh, cpu_estimated, ups_state, battery_pct
         FROM node_energy_samples WHERE node = ?1 AND ts <= ?2 ORDER BY ts DESC LIMIT 1",
        rusqlite::params![node, ts],
        map_node_row,
    )
    .ok()
}

pub fn node_samples_in_range(
    conn: &Connection,
    node: &str,
    from: i64,
    to: i64,
) -> Vec<NodeEnergyRow> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT node, ts, gpu_w, cpu_w, total_w, wall_w, tare_w, interval_s,
                gpu_wh, cpu_wh, wall_wh, cpu_estimated, ups_state, battery_pct
         FROM node_energy_samples WHERE node = ?1 AND ts >= ?2 AND ts <= ?3 ORDER BY ts ASC",
    ) else {
        return Vec::new();
    };
    stmt.query_map(rusqlite::params![node, from, to], map_node_row)
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
}

/// Poll enabled remote nodes and persist integrated rows using the coordinator's
/// `now` clock (avoiding cross-host clock skew).
pub async fn poll_and_store_remote_nodes(
    nodes: Vec<(String, NodeConfig)>,
    usage: &UsageDb,
    now: i64,
    interval_s: u64,
    prev_map: &mut BTreeMap<String, (i64, EnergyReading, WhState)>,
) {
    let keep: Vec<String> = nodes.iter().map(|(n, _)| n.clone()).collect();
    {
        let mut g = FLEET_LATEST.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|k, _| keep.contains(k));
    }
    prev_map.retain(|k, _| keep.contains(k));

    let mut rows_to_insert = Vec::new();
    for (name, node) in nodes {
        let timeout = node.timeout_s.clamp(0.5, 5.0);
        let Ok(snap) = probe_remote_node_energy(&name, &node, timeout).await else {
            continue;
        };
        let reading = EnergyReading {
            gpu_w: snap.gpu_w,
            cpu_w: snap.cpu_w,
            generation_w: None,
            cpu_estimated: snap.cpu_estimated,
            wall_w: snap.wall_w,
        };
        let prev = prev_map.remove(&name);
        let (wh, elapsed) = integrate(prev, now, reading, interval_s);
        prev_map.insert(name.clone(), (now, reading, wh));
        rows_to_insert.push(NodeEnergyRow {
            node: name,
            ts: now,
            gpu_w: snap.gpu_w,
            cpu_w: snap.cpu_w,
            total_w: snap.total_w,
            wall_w: snap.wall_w,
            tare_w: snap.tare_w,
            interval_s: elapsed.max(0.0),
            gpu_wh: wh.gpu_wh,
            cpu_wh: wh.cpu_wh,
            wall_wh: wh.wall_wh,
            cpu_estimated: snap.cpu_estimated,
            ups_state: snap.ups_state,
            battery_pct: snap.battery_pct,
        });
    }
    if rows_to_insert.is_empty() {
        return;
    }
    let usage = usage.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let conn = usage.conn_handle();
        let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
        for row in &rows_to_insert {
            let _ = insert_node_sample(&conn, row);
        }
    })
    .await;
}

fn node_row_to_sample(r: &NodeEnergyRow) -> EnergySample {
    EnergySample {
        ts: r.ts,
        gpu_w: r.gpu_w,
        cpu_w: r.cpu_w,
        total_w: r.total_w,
        generation_w: None,
        net_w: None,
        interval_s: r.interval_s,
        gpu_wh: r.gpu_wh,
        cpu_wh: r.cpu_wh,
        generation_wh: 0.0,
        cpu_estimated: r.cpu_estimated,
        wall_w: r.wall_w,
        wall_wh: r.wall_wh,
    }
}

/// Sum effective remote-node kWh over `[since_epoch, now]` for net-of-electricity ROI.
pub fn remote_fleet_kwh_for_window(conn: &Connection, since_epoch: Option<i64>, now: i64) -> f64 {
    let start = since_epoch.unwrap_or(0);
    let mut sum_kwh = 0.0;
    for node in distinct_remote_nodes(conn) {
        let base = node_sample_before(conn, &node, start).map(|r| node_row_to_sample(&r));
        let raw_rows = node_samples_in_range(conn, &node, start, now);
        if raw_rows.is_empty() {
            continue;
        }
        let samples: Vec<EnergySample> = raw_rows.iter().map(node_row_to_sample).collect();
        let covered: f64 = raw_rows.iter().map(|r| r.interval_s.max(0.0)).sum();
        let tare_w = raw_rows
            .last()
            .and_then(|r| r.tare_w)
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or(0.0);
        let wall_seen = samples.iter().any(|s| s.wall_w.is_some())
            || base.as_ref().is_some_and(|b| b.wall_w.is_some());
        if wall_seen {
            if let Some(wk) = segment_kwh(base.as_ref().map(|b| b.wall_wh), &samples, |s| s.wall_wh)
            {
                sum_kwh += (wk - (tare_w * (covered / 3600.0)) / 1000.0).max(0.0);
            }
        } else {
            let gk = segment_kwh(base.as_ref().map(|b| b.gpu_wh), &samples, |s| s.gpu_wh);
            let ck = segment_kwh(base.as_ref().map(|b| b.cpu_wh), &samples, |s| s.cpu_wh);
            sum_kwh += gk.unwrap_or(0.0) + ck.unwrap_or(0.0);
        }
    }
    sum_kwh
}

/// Build per-remote-node energy summaries and fleet totals for `GET /admin/energy`.
pub fn summarize_nodes_and_fleet(
    conn: &Connection,
    cfg: &EnergyConfig,
    local_latest: Option<&EnergySample>,
    local_summary: &RangeSummary,
    range: &str,
    now: i64,
) -> (Vec<Value>, Value) {
    let start = range_start(range, now).unwrap_or(0);
    let node_names = distinct_remote_nodes(conn);

    let mut nodes_out = Vec::new();
    let mut fleet_wall_w = local_latest.and_then(|s| s.wall_w).unwrap_or(0.0);
    let mut any_wall_w = local_latest.and_then(|s| s.wall_w).is_some();
    let mut fleet_total_w = local_latest.and_then(|s| s.total_w).unwrap_or(0.0);
    let mut any_total_w = local_latest.and_then(|s| s.total_w).is_some();
    let mut fleet_wall_kwh = local_summary.wall_kwh.unwrap_or(0.0);
    let mut any_wall_kwh = local_summary.wall_kwh.is_some();
    let mut fleet_host_wall_kwh = local_summary
        .host_wall_kwh
        .or(local_summary.wall_kwh)
        .unwrap_or(0.0);
    let mut fleet_total_kwh = local_summary.total_kwh.unwrap_or(0.0);
    let mut any_total_kwh = local_summary.total_kwh.is_some();

    for node in &node_names {
        let base = node_sample_before(conn, node, start).map(|r| node_row_to_sample(&r));
        let raw_rows = node_samples_in_range(conn, node, start, now);
        let samples: Vec<EnergySample> = raw_rows.iter().map(node_row_to_sample).collect();
        let covered: f64 = raw_rows.iter().map(|r| r.interval_s.max(0.0)).sum();
        let latest_db = raw_rows
            .last()
            .cloned()
            .or_else(|| node_sample_before(conn, node, now));

        let wall_w = latest_db.as_ref().and_then(|r| r.wall_w);
        let total_w = latest_db.as_ref().and_then(|r| r.total_w);
        let tare_w = latest_db
            .as_ref()
            .and_then(|r| r.tare_w)
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or(0.0);
        let host_wall_w = wall_w.map(|w| (w - tare_w).max(0.0));
        let ups_state = latest_db.as_ref().and_then(|r| r.ups_state.clone());
        let battery_pct = latest_db.as_ref().and_then(|r| r.battery_pct);

        let wall_seen = samples.iter().any(|s| s.wall_w.is_some())
            || base.as_ref().is_some_and(|b| b.wall_w.is_some());
        let wall_kwh = if wall_seen {
            segment_kwh(base.as_ref().map(|b| b.wall_wh), &samples, |s| s.wall_wh)
        } else {
            None
        };
        let host_wall_kwh =
            wall_kwh.map(|wk| (wk - (tare_w * (covered / 3600.0)) / 1000.0).max(0.0));
        let gpu_kwh = segment_kwh(base.as_ref().map(|b| b.gpu_wh), &samples, |s| s.gpu_wh);
        let cpu_kwh = segment_kwh(base.as_ref().map(|b| b.cpu_wh), &samples, |s| s.cpu_wh);
        let total_kwh = match (gpu_kwh, cpu_kwh) {
            (Some(g), Some(c)) => Some(g + c),
            (Some(g), None) => Some(g),
            (None, Some(c)) => Some(c),
            _ => None,
        };
        let wall_cost = cfg
            .cost_per_kwh
            .zip(host_wall_kwh.or(wall_kwh))
            .map(|(rate, kwh)| kwh * rate);

        if let Some(w) = wall_w {
            fleet_wall_w += w;
            any_wall_w = true;
        }
        if let Some(tw) = total_w {
            fleet_total_w += tw;
            any_total_w = true;
        }
        if let Some(wk) = wall_kwh {
            fleet_wall_kwh += wk;
            fleet_host_wall_kwh += host_wall_kwh.unwrap_or(wk);
            any_wall_kwh = true;
        }
        if let Some(tk) = total_kwh {
            fleet_total_kwh += tk;
            any_total_kwh = true;
        }

        nodes_out.push(json!({
            "node": node,
            "wall_w": wall_w,
            "host_wall_w": host_wall_w,
            "total_w": total_w,
            "ups_state": ups_state,
            "battery_pct": battery_pct,
            "wall_kwh": wall_kwh,
            "host_wall_kwh": host_wall_kwh,
            "total_kwh": total_kwh,
            "wall_cost": wall_cost,
        }));
    }

    let fleet_wall_cost = if any_wall_kwh {
        cfg.cost_per_kwh.map(|rate| fleet_host_wall_kwh * rate)
    } else {
        None
    };
    let fleet = json!({
        "reporting_nodes": 1 + nodes_out.len(),
        "wall_w": any_wall_w.then_some(fleet_wall_w),
        "total_w": any_total_w.then_some(fleet_total_w),
        "wall_kwh": any_wall_kwh.then_some(fleet_wall_kwh),
        "host_wall_kwh": any_wall_kwh.then_some(fleet_host_wall_kwh),
        "total_kwh": any_total_kwh.then_some(fleet_total_kwh),
        "wall_cost": fleet_wall_cost,
    });
    (nodes_out, fleet)
}
