// crates/locaility-server/src/sharding/health.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 3 Mode B per-shard health monitoring, `< 1s` dead-peer tunnel &
//! `llama-server` teardown attribution, and `503` / OpenAI SSE
//! `shard_node_unavailable` responses.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{json, Value};

use crate::config::{Config, NodeConfig};
use crate::error::json_response;
use crate::http_client::http_json_ca;
use crate::node_health::NodeHealth;
use crate::node_transport::coordinator_headers;
use crate::rpc_tunnel::protocol::{
    DEFAULT_DEAD_PEER_TIMEOUT, DEFAULT_HEARTBEAT_INTERVAL, HEADER_COORDINATOR_ID,
};
use crate::scheduler::{slot_by_name, Scheduler};
use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct ShardDropNotice {
    pub node: String,
    pub reason: String,
    pub at_ms: u64,
}

static LAST_SHARD_DROPS: OnceLock<Mutex<HashMap<String, ShardDropNotice>>> = OnceLock::new();

fn shard_drops() -> &'static Mutex<HashMap<String, ShardDropNotice>> {
    LAST_SHARD_DROPS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Resolve tunnel heartbeat interval and dead-peer timeout (honoring optional
/// fast test env overrides `LOCAILITY_RPC_HEARTBEAT_MS` / `LOCAILITY_RPC_DEAD_PEER_MS`).
pub fn effective_heartbeat_and_dead_peer() -> (Duration, Duration) {
    let hb = std::env::var("LOCAILITY_RPC_HEARTBEAT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms >= 40)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_HEARTBEAT_INTERVAL);
    let dead = std::env::var("LOCAILITY_RPC_DEAD_PEER_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms >= 120)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_DEAD_PEER_TIMEOUT);
    (hb, dead.max(hb * 2))
}

/// Record the specific remote node that triggered a sharded session teardown.
pub fn record_shard_drop(slot_name: &str, node: &str, reason: &str) {
    let mut map = shard_drops().lock().unwrap_or_else(|e| e.into_inner());
    map.insert(
        slot_name.to_string(),
        ShardDropNotice {
            node: node.to_string(),
            reason: reason.to_string(),
            at_ms: now_ms(),
        },
    );
}

/// Clear any stale drop notice when a sharded slot reloads cleanly.
pub fn clear_shard_drop(slot_name: &str) {
    let mut map = shard_drops().lock().unwrap_or_else(|e| e.into_inner());
    map.remove(slot_name);
}

/// Identify which participating remote shard node dropped on `slot_name`.
pub fn recent_shard_drop_node(
    slot_name: &str,
    shard_nodes: &[String],
    node_health: &NodeHealth,
) -> String {
    let cutoff = now_ms().saturating_sub(30_000);
    if let Some(notice) = shard_drops()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(slot_name)
        .cloned()
    {
        if notice.at_ms >= cutoff && !notice.node.trim().is_empty() {
            if !notice.reason.is_empty() {
                eprintln!(
                    "locaility-gateway: sharded slot '{slot_name}' lost node '{}': {}",
                    notice.node, notice.reason
                );
            }
            return notice.node;
        }
    }
    if let Some(down) = shard_nodes
        .iter()
        .find(|n| n.as_str() != "local" && node_health.is_node_down(n))
    {
        return down.clone();
    }
    shard_nodes
        .iter()
        .find(|n| n.as_str() != "local")
        .cloned()
        .unwrap_or_else(|| "remote-shard".to_string())
}

/// HTTP `503 Service Unavailable` OpenAI-compatible response for a dropped shard node.
pub fn shard_unavailable_response(dropped_node: &str, model: &str, slot_name: &str) -> Response {
    let body = json!({
        "error": {
            "message": format!(
                "shard node '{dropped_node}' dropped while serving '{model}' on slot '{slot_name}'"
            ),
            "type": "server_error",
            "code": "shard_node_unavailable",
        }
    });
    json_response(StatusCode::SERVICE_UNAVAILABLE, &body)
}

/// OpenAI-shaped SSE error chunk emitted when a shard node drops mid-stream.
pub fn shard_stream_error_event(dropped_node: &str, model: &str) -> String {
    let payload = json!({
        "error": {
            "message": format!(
                "shard node '{dropped_node}' dropped mid-stream while serving '{model}'"
            ),
            "type": "server_error",
            "code": "shard_node_unavailable",
        }
    });
    format!(
        "data: {}\n\n",
        serde_json::to_string(&payload).unwrap_or_default()
    )
}

/// Mark the dropped remote shard node down, invalidate the sharded slot, and
/// trigger asynchronous teardown of local tunnels + surviving workers.
pub fn mark_failed_sharded_slot(
    state: &AppState,
    slot_name: &str,
    shard_nodes: &[String],
    reason: &str,
) -> String {
    let dropped_node = recent_shard_drop_node(slot_name, shard_nodes, &state.node_health);
    if dropped_node != "local" {
        if state.node_health.mark_node_down_now(&dropped_node, reason) {
            eprintln!("locaility-gateway: shard node '{dropped_node}' marked down ({reason})");
        }
        state.scheduler.mark_node_down(&dropped_node);
    }
    state.scheduler.invalidate_slot(slot_name);
    let ctrl = state.controller.clone();
    let sname = slot_name.to_string();
    let expected_session = super::orchestrator::try_active_session_id(&sname);
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let sdir = state.usage.state_dir().to_path_buf();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            if let Some(expected) = expected_session {
                super::orchestrator::teardown_session_if_matches(&cfg, &sdir, &sname, &expected)
                    .await;
            } else {
                ctrl.unload_or_reap(None, &sname).await;
            }
        });
    }
    dropped_node
}

async fn probe_one_worker_rpc_status(
    coordinator_id: &str,
    session_id: &str,
    node_name: &str,
    node: &NodeConfig,
) -> Result<(), String> {
    let url = format!("{}/rpc/status", node.url.trim_end_matches('/'));
    let mut hdrs = coordinator_headers(
        &node.token_env,
        node.signing_key_env.as_deref(),
        "GET",
        &url,
        &[],
    );
    hdrs.push((
        HEADER_COORDINATOR_ID.to_string(),
        coordinator_id.to_string(),
    ));
    let (status, body) = http_json_ca("GET", &url, &hdrs, Vec::new(), 3.0, node.ca_cert.as_deref())
        .await
        .map_err(|e| format!("worker '{node_name}' /rpc/status failed: {e}"))?;
    if status != 200 {
        return Err(format!("worker '{node_name}' /rpc/status HTTP {status}"));
    }
    let active = body.get("active").and_then(Value::as_bool).unwrap_or(false);
    let alive = body
        .get("pid_alive")
        .or_else(|| body.get("alive"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let reported_sid = body.get("session_id").and_then(Value::as_str).unwrap_or("");
    if !active || !alive || reported_sid != session_id {
        return Err(format!(
            "worker '{node_name}' rpc-server session exited (active={active}, pid_alive={alive})"
        ));
    }
    Ok(())
}

/// Non-intrusive background `/rpc/status` check for active sharded sessions
/// (never opens competing TCP connections to worker `rpc_port`).
pub async fn probe_active_worker_rpc_sessions(
    cfg: &Config,
    scheduler: &Scheduler,
    health: &NodeHealth,
) {
    super::distributed_exec::probe_active_experimental_sessions(cfg, scheduler, health).await;
    let sessions = super::orchestrator::snapshot_active_shards().await;
    if sessions.is_empty() {
        return;
    }
    let coord_id = cfg.host_uuid();
    for (slot_name, session_id, state_dir, workers) in sessions {
        for (rname, rcfg) in &workers {
            let probe_res = if health.is_node_down(rname) {
                Err(format!("worker '{rname}' is marked down"))
            } else {
                probe_one_worker_rpc_status(&coord_id, &session_id, rname, rcfg).await
            };
            if let Err(reason) = probe_res {
                record_shard_drop(&slot_name, rname, &reason);
                if health.is_node_down(rname) {
                    scheduler.mark_node_down(rname);
                }
                super::orchestrator::teardown_session_if_matches(
                    cfg,
                    &state_dir,
                    &slot_name,
                    &session_id,
                )
                .await;
                scheduler.invalidate_slot(&slot_name);
                break;
            }
        }
    }
}

impl Scheduler {
    /// Participating `shard_nodes` for `slot_name` (empty for Mode A single-node slots).
    pub fn slot_shard_nodes(&self, slot_name: &str) -> Vec<String> {
        let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        match slot_by_name(&st, slot_name) {
            Some(idx) => st.slots[idx].shard_nodes.clone(),
            None => Vec::new(),
        }
    }
}
