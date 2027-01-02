// crates/locaility-server/src/control/db_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Host-privileged `GET` and `POST /admin/control/db` endpoints for database
//! footprint status, online `0600` backups, incremental compaction, and
//! two-phase idle-gated cluster-wide reset-to-zero (preflighting remote worker
//! locks and reachability before applying remote-first, then local).

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::OnceLock;

use axum::body::Bytes;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use crate::admin;
use crate::config::NodeConfig;
use crate::control::locks::{ExecutionLock, LockScope};
use crate::control::remote_node_api::forward_signed_node_control;
use crate::control::{
    compute_locks, execution_locked_response, host_forbidden_response, is_host_privilege_allowed,
    matching_locks, parse_json_object, resolve_dry_run, scrub_home_paths, state_dir_for,
};
use crate::db_ops::{
    backup_databases, compact_databases, inspect_status, reset_databases, DbResetOptions,
    LiveDbHandles,
};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::state::AppState;

static DB_MUTATION_GATE: OnceLock<Mutex<()>> = OnceLock::new();

fn db_mutation_gate() -> &'static Mutex<()> {
    DB_MUTATION_GATE.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Default, Deserialize)]
pub struct DbStatusQuery {
    #[serde(default)]
    pub include_nodes: Option<bool>,
    #[serde(default)]
    pub nodes: Option<String>,
}

fn scrubbed_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    let mut payload = json!({
        "error": {
            "code": code,
            "type": "gateway",
            "message": message.into(),
        }
    });
    scrub_home_paths(&mut payload);
    json_response(status, &payload)
}

fn resolve_target_nodes(
    state: &AppState,
    include_all: bool,
    explicit: Option<&BTreeSet<String>>,
) -> Result<BTreeMap<String, NodeConfig>, Response> {
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    let mut out = BTreeMap::new();
    if let Some(names) = explicit {
        for name in names {
            if name == "local" {
                continue;
            }
            let Some(ncfg) = cfg.nodes.get(name) else {
                return Err(
                    GatewayError::invalid_request(format!("unknown remote node '{name}'"))
                        .into_response(),
                );
            };
            if ncfg.enabled {
                out.insert(name.clone(), ncfg.clone());
            }
        }
        return Ok(out);
    }
    if include_all {
        for (name, ncfg) in &cfg.nodes {
            if name != "local" && ncfg.enabled {
                out.insert(name.clone(), ncfg.clone());
            }
        }
    }
    Ok(out)
}

fn parse_explicit_nodes_from_req(req: &Value) -> Option<BTreeSet<String>> {
    let arr = req.get("nodes").and_then(Value::as_array)?;
    let set: BTreeSet<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    (!set.is_empty()).then_some(set)
}

pub async fn get_db(
    State(state): State<AppState>,
    Query(q): Query<DbStatusQuery>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "inspecting host database state requires a valid admin token or a loopback client",
        );
    }
    let state_dir = match state_dir_for(&state) {
        Ok(d) => d,
        Err(resp) => return resp,
    };
    let explicit_q: Option<BTreeSet<String>> = q.nodes.as_deref().and_then(|raw| {
        let set: BTreeSet<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        (!set.is_empty()).then_some(set)
    });
    let targets = match resolve_target_nodes(
        &state,
        q.include_nodes.unwrap_or(false),
        explicit_q.as_ref(),
    ) {
        Ok(t) => t,
        Err(resp) => return resp,
    };

    let local_res = tokio::task::spawn_blocking(move || inspect_status(&state_dir)).await;
    let local_status = match local_res {
        Ok(Ok(st)) => st,
        Ok(Err(e)) => {
            return scrubbed_error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e)
        }
        Err(e) => {
            return scrubbed_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                format!("db status task failed: {e}"),
            )
        }
    };

    let mut nodes_out = Map::new();
    for (name, node_cfg) in targets {
        match forward_signed_node_control(&name, &node_cfg, "GET", "/control/db", Vec::new(), 10.0)
            .await
        {
            Ok((200..=299, mut body)) => {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("ok".into(), json!(true));
                }
                nodes_out.insert(name, body);
            }
            Ok((code, body)) => {
                nodes_out.insert(
                    name,
                    json!({ "ok": false, "status_code": code, "response": body }),
                );
            }
            Err((_, err_body)) => {
                nodes_out.insert(name, json!({ "ok": false, "error": err_body }));
            }
        }
    }

    let mut payload = json!({
        "local": local_status,
        "nodes": Value::Object(nodes_out),
    });
    scrub_home_paths(&mut payload);
    json_response(StatusCode::OK, &payload)
}

pub async fn post_db(
    State(state): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    if !admin::authorized(&state, &headers) {
        return unauthorized_response();
    }
    if !is_host_privilege_allowed(&state, &headers, peer) {
        return host_forbidden_response(
            "database maintenance and reset require a valid admin token or a loopback client",
        );
    }
    let state_dir = match state_dir_for(&state) {
        Ok(d) => d,
        Err(resp) => return resp,
    };
    let req = match parse_json_object(&body, false) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Some(action) = req.get("action").and_then(Value::as_str).map(str::trim) else {
        return GatewayError::invalid_request("missing 'action' field").into_response();
    };
    if !matches!(action, "backup" | "compact" | "reset") {
        return GatewayError::invalid_request(format!(
            "unsupported db action '{action}' (expected 'backup', 'compact', or 'reset')"
        ))
        .into_response();
    }
    let dry_run = if matches!(action, "backup" | "compact")
        && req.get("dry_run").is_none()
        && req.get("apply").is_none()
    {
        false
    } else {
        resolve_dry_run(&req)
    };
    let include_nodes = req
        .get("include_nodes")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit_nodes = parse_explicit_nodes_from_req(&req);
    let targets = match resolve_target_nodes(&state, include_nodes, explicit_nodes.as_ref()) {
        Ok(t) => t,
        Err(resp) => return resp,
    };
    let backup_flag = req.get("backup").and_then(Value::as_bool).unwrap_or(true);
    let seed_priors = req
        .get("seed_priors")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let include_queue = req
        .get("include_queue")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    // Serialize DB maintenance/reset mutations so lock checks and applies never race.
    let _op_guard = db_mutation_gate().lock().await;

    let active_locks = compute_locks(&state).await;
    let mut blocking_locks: Vec<ExecutionLock> =
        matching_locks(&[LockScope::Global], &active_locks)
            .into_iter()
            .cloned()
            .collect();

    // Phase 1: Preflight targeted remote workers before touching local or remote disk
    // whenever dry_run is true OR a destructive reset includes remote nodes.
    let mut preflight_errors = Map::new();
    if !targets.is_empty() && (dry_run || action == "reset") {
        let probe_body = serde_json::to_vec(&json!({
            "action": action,
            "dry_run": true,
        }))
        .unwrap_or_default();
        for (name, node_cfg) in &targets {
            match forward_signed_node_control(
                name,
                node_cfg,
                "POST",
                "/control/db",
                probe_body.clone(),
                10.0,
            )
            .await
            {
                Ok((200..=299, body)) => {
                    if let Some(arr) = body.get("blocking_locks").and_then(Value::as_array) {
                        for item in arr {
                            if let Ok(mut lk) =
                                serde_json::from_value::<ExecutionLock>(item.clone())
                            {
                                lk.scope = "node".to_string();
                                lk.target = Some(name.clone());
                                lk.reason = format!("worker '{name}': {}", lk.reason);
                                blocking_locks.push(lk);
                            }
                        }
                    }
                }
                Ok((code, body)) => {
                    preflight_errors.insert(
                        name.clone(),
                        json!({ "status_code": code, "response": body }),
                    );
                }
                Err((_, err_body)) => {
                    preflight_errors.insert(name.clone(), err_body);
                }
            }
        }
    }

    if dry_run {
        let mut preview = json!({
            "ok": preflight_errors.is_empty(),
            "dry_run": true,
            "action": action,
            "include_nodes": !targets.is_empty(),
            "blocking_locks": blocking_locks,
            "preflight_errors": Value::Object(preflight_errors),
        });
        scrub_home_paths(&mut preview);
        return json_response(StatusCode::OK, &preview);
    }

    if action == "reset" {
        if !blocking_locks.is_empty() {
            return execution_locked_response(&blocking_locks, None);
        }
        if !preflight_errors.is_empty() {
            let mut payload = json!({
                "error": {
                    "code": "worker_db_preflight_failed",
                    "type": "gateway",
                    "message": "one or more remote workers failed preflight; local database was not modified",
                },
                "nodes": Value::Object(preflight_errors),
            });
            scrub_home_paths(&mut payload);
            return json_response(StatusCode::BAD_GATEWAY, &payload);
        }
    }

    // Phase 2A: Apply on targeted remote workers FIRST so `node_health` cannot
    // re-inject stale pre-reset worker scorecards after the local DB is cleared.
    let mut nodes_out = Map::new();
    let mut all_nodes_ok = true;
    if !targets.is_empty() {
        let worker_body = serde_json::to_vec(&json!({
            "action": action,
            "backup": backup_flag,
            "seed_priors": seed_priors,
            "include_queue": include_queue,
            "dry_run": false,
        }))
        .unwrap_or_default();
        for (name, node_cfg) in &targets {
            match forward_signed_node_control(
                name,
                node_cfg,
                "POST",
                "/control/db",
                worker_body.clone(),
                30.0,
            )
            .await
            {
                Ok((200..=299, mut body)) => {
                    if let Some(obj) = body.as_object_mut() {
                        obj.insert("ok".into(), json!(true));
                    }
                    nodes_out.insert(name.clone(), body);
                }
                Ok((code, body)) => {
                    all_nodes_ok = false;
                    nodes_out.insert(
                        name.clone(),
                        json!({ "ok": false, "status_code": code, "response": body }),
                    );
                }
                Err((_, err_body)) => {
                    all_nodes_ok = false;
                    nodes_out.insert(name.clone(), json!({ "ok": false, "error": err_body }));
                }
            }
        }
        if action == "reset" && !all_nodes_ok {
            let mut err_payload = json!({
                "error": {
                    "code": "worker_db_reset_failed",
                    "type": "gateway",
                    "message": "remote worker reset failed; local coordinator database was left intact",
                },
                "nodes": Value::Object(nodes_out),
            });
            scrub_home_paths(&mut err_payload);
            return json_response(StatusCode::BAD_GATEWAY, &err_payload);
        }
    }

    // Phase 2B: Apply on local coordinator DB.
    let cfg_snap = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_for_local = state.clone();
    let act_owned = action.to_string();
    let local_res = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let clear_cb = || state_for_local.node_health.clear_scorecard_summaries();
        let live = LiveDbHandles {
            usage: &state_for_local.usage,
            task_holds: &state_for_local.task_holds,
            queue_store: &state_for_local.queue_store,
            on_clear_scorecard_summaries: Some(&clear_cb),
        };
        match act_owned.as_str() {
            "backup" => {
                let r = backup_databases(&state_dir, Some(&live))?;
                serde_json::to_value(r).map_err(|e| e.to_string())
            }
            "compact" => {
                let st = compact_databases(&state_dir, &cfg_snap.storage, Some(&live))?;
                serde_json::to_value(st).map_err(|e| e.to_string())
            }
            "reset" => {
                let opts = DbResetOptions {
                    backup: backup_flag,
                    seed_priors,
                    include_queue,
                };
                let rep = reset_databases(&state_dir, &opts, Some(&cfg_snap), Some(&live))?;
                serde_json::to_value(rep).map_err(|e| e.to_string())
            }
            _ => unreachable!(),
        }
    })
    .await;

    let local_val = match local_res {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            return scrubbed_error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", e)
        }
        Err(e) => {
            return scrubbed_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                format!("db action task failed: {e}"),
            )
        }
    };

    let status = if all_nodes_ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    let mut payload = json!({
        "ok": all_nodes_ok,
        "applied": true,
        "action": action,
        "local": local_val,
        "nodes": Value::Object(nodes_out),
    });
    scrub_home_paths(&mut payload);
    json_response(status, &payload)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use serde_json::{json, Value};

    use crate::control::remote_node_tests::{get_json, post_json, start_cluster};
    use crate::scorecard::store::{open_readwrite, seed_prior_if_absent};
    use crate::scorecard::{ModelScorecard, ScorecardKey};
    use crate::selector::Tier;
    use crate::task_holds::TaskRequest;
    use crate::usage::UsageRecord;

    #[tokio::test]
    async fn control_db_reset_enforces_idle_lock_and_lan_auth_and_fans_out_to_worker() {
        // 1. Unauthenticated non-loopback peer -> 403 control_host_forbidden.
        let lan_peer: SocketAddr = "198.51.100.44:54321".parse().unwrap();
        let lan_fx = start_cluster("db-lan-forbid", Some(lan_peer), false).await;
        let (st_get, body_get) = get_json(&lan_fx.coord_url, "/admin/control/db").await;
        assert_eq!(st_get, 403);
        assert_eq!(
            body_get.pointer("/error/code").and_then(Value::as_str),
            Some("control_host_forbidden")
        );
        let (st_post, body_post) = post_json(
            &lan_fx.coord_url,
            "/admin/control/db",
            &json!({"action": "reset", "dry_run": false}),
        )
        .await;
        assert_eq!(st_post, 403);
        assert_eq!(
            body_post.pointer("/error/code").and_then(Value::as_str),
            Some("control_host_forbidden")
        );

        // 2. Loopback cluster: seed rows on both coordinator and worker, verify 409 when busy.
        let fx = start_cluster("db-cluster-reset", None, true).await;
        assert!(
            fx.coord_state
                .usage
                .append(UsageRecord {
                    model: Some("alpha".into()),
                    ..Default::default()
                })
                .await
        );
        {
            let wconn = open_readwrite(&fx.worker_dir).unwrap();
            let mut card = ModelScorecard::weak_prior_from_score(
                ScorecardKey::new("local", "old_worker_fp", "alpha", Tier::Medium),
                0.8,
                5.0,
                "legacy",
                "2026-12-30T00:00:00Z",
            );
            card.total_runs = 12;
            card.is_seeded = true;
            seed_prior_if_absent(&wconn, &card).unwrap();
        }

        let hold_req = TaskRequest {
            id: "active-task-1".into(),
            pid: Some(std::process::id()),
            steps_declared: Some(2),
            step: Some(1),
        };
        fx.coord_state
            .task_holds
            .bind("active-task-1", "w1-slot1", "alpha", &hold_req)
            .await
            .expect("bind hold");
        let (busy_code, busy_body) = post_json(
            &fx.coord_url,
            "/admin/control/db",
            &json!({"action": "reset", "dry_run": false}),
        )
        .await;
        assert_eq!(
            busy_code, 409,
            "expected 409 while hold active: {busy_body}"
        );
        assert_eq!(
            busy_body.pointer("/error/code").and_then(Value::as_str),
            Some("execution_in_progress")
        );
        let _ = fx.coord_state.task_holds.release("active-task-1").await;

        // 2b. Including a legacy/unsupported worker fails preflight with 502 before wiping local!
        let (leg_code, leg_body) = post_json(
            &fx.coord_url,
            "/admin/control/db",
            &json!({
                "action": "reset",
                "nodes": ["w1", "legacy"],
                "dry_run": false
            }),
        )
        .await;
        assert_eq!(
            leg_code, 502,
            "expected 502 preflight failure on legacy node: {leg_body}"
        );
        assert_eq!(
            crate::db_ops::inspect_status(&fx.coord_dir)
                .unwrap()
                .table_rows
                .get("usage")
                .copied(),
            Some(1),
            "local DB must remain intact on remote preflight failure"
        );

        // 3. Once idle, reset targeting live worker w1 succeeds remote-first + local!
        let (rst_code, rst_body) = post_json(
            &fx.coord_url,
            "/admin/control/db",
            &json!({
                "action": "reset",
                "backup": true,
                "seed_priors": true,
                "nodes": ["w1"],
                "dry_run": false
            }),
        )
        .await;
        assert_eq!(
            rst_code, 200,
            "expected 200 on idle cluster reset: {rst_body}"
        );
        assert!(rst_body.pointer("/local/backup/backup_dir").is_some());
        assert_eq!(
            rst_body.pointer("/nodes/w1/ok").and_then(Value::as_bool),
            Some(true),
            "worker reset failed: {rst_body}"
        );
        assert!(rst_body
            .pointer("/nodes/w1/report/backup/backup_dir")
            .is_some());

        // 4. GET /admin/control/db?nodes=w1 shows 0 usage rows and incremental auto_vacuum on both.
        let (st_code, st_body) = get_json(&fx.coord_url, "/admin/control/db?nodes=w1").await;
        assert_eq!(st_code, 200, "status failed: {st_body}");
        assert_eq!(
            st_body
                .pointer("/local/table_rows/usage")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            st_body
                .pointer("/local/auto_vacuum_mode")
                .and_then(Value::as_str),
            Some("incremental")
        );
        assert_eq!(
            st_body
                .pointer("/nodes/w1/status/auto_vacuum_mode")
                .and_then(Value::as_str),
            Some("incremental")
        );

        // 5. storage.* config paths classify as HotReload.
        assert_eq!(
            crate::control::classify_config_path("storage.raw_retention_hours").0,
            crate::control::MutabilityTier::HotReload
        );
    }

    #[tokio::test]
    async fn cluster_reset_preflights_remote_worker_locks_before_wiping_local_db() {
        let fx = start_cluster("db-worker-busy-preflight", None, true).await;
        assert!(
            fx.coord_state
                .usage
                .append(UsageRecord {
                    model: Some("alpha".into()),
                    ..Default::default()
                })
                .await
        );

        // Hold worker's download_gate so worker /control/db reports a busy ExecutionLock!
        let worker_dl_guard = fx.worker_state.download_gate.lock().await;
        let (code, body) = post_json(
            &fx.coord_url,
            "/admin/control/db",
            &json!({
                "action": "reset",
                "backup": false,
                "nodes": ["w1"],
                "dry_run": false
            }),
        )
        .await;
        drop(worker_dl_guard);

        assert_eq!(
            code, 409,
            "worker lock must fail closed with 409 before wiping local DB: {body}"
        );
        let st = crate::db_ops::inspect_status(&fx.coord_dir).unwrap();
        assert_eq!(
            st.table_rows.get("usage").copied(),
            Some(1),
            "local usage row must NOT be wiped when remote worker preflight fails"
        );
    }
}
