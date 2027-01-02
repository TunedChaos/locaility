// crates/locaility-server/src/node/node_rpc/handlers.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Signed, LAN-only, allowlist-guarded `/rpc/{start,stop,status,tunnel}` HTTP
//! handlers for `locaility-node` Mode B RPC sharding.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::header::{HeaderValue, CONNECTION, UPGRADE};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::net::TcpStream;

use super::{
    read_worker_cfg_val, resolve_rpc_server_bin, rpc_cache_bytes, spawn_loopback_rpc_session,
    RpcStartResponse,
};
use crate::node::{json_reply, reply, signature_guard, unauthorized, NodeState, MAX_REQUEST_BYTES};
use crate::node_auth::constant_time_eq;
use crate::node_busy::{check_worker_busy_for_shard, RpcStartRequest};
use crate::node_transport::{
    canonical_request_with_hash, generate_nonce, has_any_signature_header, hex_encode, hmac_sha256,
    sha256_hex, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP, SIGNATURE_PREFIX,
};
use crate::rpc_tunnel::protocol::{
    coordinator_allowed, derive_tunnel_keys, DEFAULT_DEAD_PEER_TIMEOUT, DEFAULT_HEARTBEAT_INTERVAL,
    HEADER_COORDINATOR_ID, HEADER_SERVER_NONCE, UPGRADE_PROTOCOL,
};
use crate::rpc_tunnel::server::{bridge_aead_tunnel, BridgeConfig};
use crate::runtime::{pid_alive, stop_pid};

pub(super) fn effective_allowed_coordinators(state: &NodeState) -> Vec<String> {
    let mut out = state.rpc.cli_allowed_coordinators.clone();
    if let Some(paired) = crate::lan::pairing::store::load_worker_credentials(&state.state_dir) {
        for item in &paired.allowed_coordinators {
            let t = item.trim();
            if !t.is_empty() && !out.iter().any(|e| e.eq_ignore_ascii_case(t)) {
                out.push(t.to_string());
            }
        }
    }
    let val = read_worker_cfg_val(&state.config_path);
    for arr_opt in [
        val.get("allowed_coordinators").and_then(Value::as_array),
        val.get("node")
            .and_then(|n| n.get("allowed_coordinators"))
            .and_then(Value::as_array),
    ] {
        let Some(arr) = arr_opt else { continue };
        for item in arr.iter().filter_map(Value::as_str) {
            let t = item.trim();
            if !t.is_empty() && !out.iter().any(|e| e.eq_ignore_ascii_case(t)) {
                out.push(t.to_string());
            }
        }
    }
    out
}

fn find_matching_signing_key(
    keys: &[String],
    method: &str,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Option<String> {
    let ts = headers.get(HEADER_TIMESTAMP)?.to_str().ok()?.trim();
    let nonce = headers.get(HEADER_NONCE)?.to_str().ok()?.trim();
    let sig_hdr = headers.get(HEADER_SIGNATURE)?.to_str().ok()?.trim();
    let provided_hex = sig_hdr.strip_prefix(SIGNATURE_PREFIX)?;
    let pq = uri.path_and_query().map(|x| x.as_str()).unwrap_or("/");
    let body_hash = sha256_hex(body);
    let canonical = canonical_request_with_hash(method, pq, ts, nonce, &body_hash);
    for k in keys {
        let expected_hex = hex_encode(&hmac_sha256(k.as_bytes(), canonical.as_bytes()));
        if constant_time_eq(expected_hex.as_bytes(), provided_hex.as_bytes()) {
            return Some(k.clone());
        }
    }
    None
}

pub(crate) async fn authorize_rpc_request(
    state: &NodeState,
    req: Request<Body>,
    path: &str,
    read_body: bool,
) -> Result<
    (
        axum::http::request::Parts,
        Bytes,
        IpAddr,
        Option<String>,
        String,
    ),
    Response,
> {
    if let Some(resp) = unauthorized(state, req.headers(), path) {
        return Err(resp);
    }
    let keys = state.signing_keys();
    if keys.is_empty() || !has_any_signature_header(req.headers()) {
        return Err(json_reply(
            StatusCode::UNAUTHORIZED,
            json!({
                "error": {
                    "code": "unauthorized",
                    "type": "gateway",
                    "message": "Mode B /rpc/* endpoints require bearer token and HMAC signature headers"
                }
            }),
        ));
    }
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
        .ok_or_else(|| {
            json_reply(
                StatusCode::FORBIDDEN,
                json!({
                    "error": {
                        "code": "coordinator_not_allowlisted",
                        "type": "gateway",
                        "message": "missing peer socket address for LAN-only RPC allowlist check"
                    }
                }),
            )
        })?;
    let (parts, body) = req.into_parts();
    let body_bytes = if read_body {
        axum::body::to_bytes(body, MAX_REQUEST_BYTES)
            .await
            .map_err(|_| {
                json_reply(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    json!({"error": {"code": "invalid_request", "message": "request body too large"}}),
                )
            })?
    } else {
        Bytes::new()
    };
    if let Some(resp) = signature_guard(
        state,
        parts.method.as_str(),
        &parts.uri,
        &parts.headers,
        &body_bytes,
        path,
    )
    .await
    {
        return Err(resp);
    }
    let matched_key = find_matching_signing_key(
        &keys,
        parts.method.as_str(),
        &parts.uri,
        &parts.headers,
        &body_bytes,
    )
    .unwrap_or_else(|| keys[0].clone());

    let hdr_coord = parts
        .headers
        .get(HEADER_COORDINATOR_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let allowlist = effective_allowed_coordinators(state);
    if !coordinator_allowed(&allowlist, hdr_coord.as_deref(), peer_ip) {
        return Err(json_reply(
            StatusCode::FORBIDDEN,
            json!({
                "error": {
                    "code": "coordinator_not_allowlisted",
                    "type": "gateway",
                    "message": "coordinator is not in worker node.allowed_coordinators or peer IP is non-LAN"
                }
            }),
        ));
    }
    Ok((parts, body_bytes, peer_ip, hdr_coord, matched_key))
}

pub(crate) fn validate_session_id(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.len() < 16 || s.len() > 128 {
        return Err("session_id must be 16..=128 characters".to_string());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("session_id contains invalid characters".to_string());
    }
    Ok(s.to_string())
}

pub async fn rpc_start(State(state): State<NodeState>, req: Request<Body>) -> Response {
    let (_parts, body_bytes, _peer_ip, hdr_coord, _key) =
        match authorize_rpc_request(&state, req, "/rpc/start", true).await {
            Ok(res) => res,
            Err(resp) => return resp,
        };
    let Ok(start_req) = serde_json::from_slice::<RpcStartRequest>(&body_bytes) else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"code": "invalid_request", "message": "invalid JSON body"}}),
        );
    };
    let session_id = match validate_session_id(&start_req.session_id) {
        Ok(id) => id,
        Err(msg) => {
            return json_reply(
                StatusCode::BAD_REQUEST,
                json!({"error": {"code": "invalid_request", "message": msg}}),
            );
        }
    };
    if !start_req.coordinator_id.trim().is_empty() {
        if let Some(ref hc) = hdr_coord {
            if !hc.eq_ignore_ascii_case(start_req.coordinator_id.trim()) {
                return json_reply(
                    StatusCode::FORBIDDEN,
                    json!({
                        "error": {
                            "code": "coordinator_not_allowlisted",
                            "message": "body coordinator_id does not match signed X-Locaility-Coordinator-Id header"
                        }
                    }),
                );
            }
        }
    }

    // Hold active session mutex across busy check + spawn so concurrent /rpc/start calls serialize.
    let mut active_guard = state.rpc.active.lock().await;
    if let Some(existing) = active_guard.as_ref() {
        if pid_alive(existing.pid) {
            if existing.session_id == session_id {
                let cache_bytes = rpc_cache_bytes(&state.state_dir);
                return reply(
                    &state,
                    StatusCode::OK,
                    json!({
                        "session_id": existing.session_id,
                        "usable_vram_gib": start_req.need_vram_gib,
                        "usable_ram_gib": start_req.need_ram_gib,
                        "device": existing.device,
                        "cache_enabled": existing.cache_enabled,
                        "rpc_cache_bytes": cache_bytes,
                    }),
                );
            }
            return json_reply(
                StatusCode::CONFLICT,
                json!({
                    "error": {
                        "code": "node_busy",
                        "reason": "rpc_shard_active",
                        "message": format!("worker is already serving RPC shard for model '{}'", existing.model)
                    }
                }),
            );
        }
        *active_guard = None;
    }

    if state.distributed.has_active_session().await {
        return json_reply(
            StatusCode::CONFLICT,
            json!({
                "error": {
                    "code": "node_busy",
                    "reason": "distributed_shard_active",
                    "message": "worker is already serving an experimental distributed session"
                }
            }),
        );
    }

    let budget = match check_worker_busy_for_shard(&state, &start_req).await {
        Ok(b) => b,
        Err(rej) => {
            return json_reply(
                StatusCode::CONFLICT,
                json!({
                    "error": {
                        "code": "node_busy",
                        "reason": rej.reason,
                        "message": rej.message,
                    }
                }),
            );
        }
    };

    let cfg_snap = state.rt.lock().await.cfg.clone();
    let Some(rpc_bin) = resolve_rpc_server_bin(&state, cfg_snap.server_bin.as_deref()) else {
        return json_reply(
            StatusCode::BAD_GATEWAY,
            json!({
                "error": {
                    "code": "backend_error",
                    "message": "rpc-server binary not found on worker; install llama.cpp rpc-server or set node.rpc_server_bin"
                }
            }),
        );
    };

    let coord_id = hdr_coord.unwrap_or_else(|| start_req.coordinator_id.clone());
    let sess = match spawn_loopback_rpc_session(
        &state,
        &cfg_snap,
        &rpc_bin,
        &start_req,
        session_id.clone(),
        coord_id,
        budget.cache_enabled,
    )
    .await
    {
        Ok(s) => s,
        Err(msg) => {
            return json_reply(
                StatusCode::BAD_GATEWAY,
                json!({"error": {"code": "backend_error", "message": msg}}),
            );
        }
    };
    let device = sess.device.clone();
    *active_guard = Some(sess);
    drop(active_guard);

    let resp = RpcStartResponse {
        session_id,
        node_id: state.node_id_opt(),
        usable_vram_gib: budget.usable_vram_gib,
        usable_ram_gib: budget.usable_ram_gib,
        device,
        cache_enabled: budget.cache_enabled,
        rpc_cache_bytes: rpc_cache_bytes(&state.state_dir),
    };
    reply(
        &state,
        StatusCode::OK,
        serde_json::to_value(resp).unwrap_or_else(|_| json!({})),
    )
}

pub(super) async fn rpc_stop(State(state): State<NodeState>, req: Request<Body>) -> Response {
    let (_parts, body_bytes, _peer_ip, _hdr_coord, _key) =
        match authorize_rpc_request(&state, req, "/rpc/stop", true).await {
            Ok(res) => res,
            Err(resp) => return resp,
        };
    let want_session = serde_json::from_slice::<Value>(&body_bytes)
        .ok()
        .and_then(|v| {
            v.get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let mut active_guard = state.rpc.active.lock().await;
    let should_stop = match (&*active_guard, want_session.as_deref()) {
        (Some(sess), Some(want)) => sess.session_id == want,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let stopped = if should_stop {
        if let Some(sess) = active_guard.take() {
            let pid = sess.pid;
            drop(active_guard);
            tokio::task::spawn_blocking(move || stop_pid(pid))
                .await
                .ok();
            true
        } else {
            false
        }
    } else {
        false
    };
    reply(
        &state,
        StatusCode::OK,
        json!({"ok": true, "stopped": stopped}),
    )
}

pub(super) async fn rpc_status(State(state): State<NodeState>, req: Request<Body>) -> Response {
    if let Err(resp) = authorize_rpc_request(&state, req, "/rpc/status", false).await {
        return resp;
    }
    let mut active_guard = state.rpc.active.lock().await;
    let cache_bytes = rpc_cache_bytes(&state.state_dir);
    let Some(sess) = active_guard.as_ref().cloned() else {
        return reply(
            &state,
            StatusCode::OK,
            json!({
                "active": false,
                "alive": false,
                "rpc_cache_bytes": cache_bytes,
            }),
        );
    };
    let alive = pid_alive(sess.pid);
    if !alive {
        *active_guard = None;
    }
    drop(active_guard);
    reply(
        &state,
        StatusCode::OK,
        json!({
            "active": alive,
            "alive": alive,
            "pid_alive": alive,
            "session_id": sess.session_id,
            "coordinator_id": sess.coordinator_id,
            "model": sess.model,
            "device": sess.device,
            "cache_enabled": sess.cache_enabled,
            "started_at_ms": sess.started_at_ms,
            "last_heartbeat_ms": sess.last_heartbeat_ms.load(Ordering::Relaxed),
            "rpc_cache_bytes": cache_bytes,
        }),
    )
}

fn query_param<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    query?
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
}

pub(super) async fn rpc_tunnel(State(state): State<NodeState>, req: Request<Body>) -> Response {
    let (parts, _empty, _peer_ip, _hdr_coord, matched_key) =
        match authorize_rpc_request(&state, req, "/rpc/tunnel", false).await {
            Ok(res) => res,
            Err(resp) => return resp,
        };
    let upgrade_ok = parts
        .headers
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case(UPGRADE_PROTOCOL));
    if !upgrade_ok {
        return json_reply(
            StatusCode::UPGRADE_REQUIRED,
            json!({
                "error": {
                    "code": "upgrade_required",
                    "message": format!("expected Upgrade: {UPGRADE_PROTOCOL}")
                }
            }),
        );
    }
    let query = parts.uri.query();
    let Some(want_session) = query_param(query, "session").filter(|s| !s.is_empty()) else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"code": "invalid_request", "message": "missing session query param"}}),
        );
    };
    let conn_id = query_param(query, "conn")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let Some(client_nonce) = parts
        .headers
        .get(HEADER_NONCE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return json_reply(
            StatusCode::UNAUTHORIZED,
            json!({"error": {"code": "unauthorized", "message": "missing X-Locaility-Nonce"}}),
        );
    };

    let sess = {
        let mut guard = state.rpc.active.lock().await;
        match guard.as_ref().cloned() {
            Some(s) if s.session_id == want_session && pid_alive(s.pid) => s,
            Some(s) if !pid_alive(s.pid) => {
                *guard = None;
                return json_reply(
                    StatusCode::GONE,
                    json!({"error": {"code": "rpc_session_exited", "message": "rpc-server exited"}}),
                );
            }
            _ => {
                return json_reply(
                    StatusCode::NOT_FOUND,
                    json!({"error": {"code": "session_not_found", "message": "unknown or inactive rpc session"}}),
                );
            }
        }
    };

    let server_nonce = generate_nonce();
    let keys = derive_tunnel_keys(
        matched_key.as_bytes(),
        &sess.session_id,
        conn_id,
        &client_nonce,
        &server_nonce,
    );

    let reassembled_req = Request::from_parts(parts, Body::empty());
    let on_upgrade = hyper::upgrade::on(reassembled_req);
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let _conn_guard = sess.conn_mutex.lock().await;
        if !pid_alive(sess.pid) {
            return;
        }
        let Ok(local_rpc) = TcpStream::connect(("127.0.0.1", sess.rpc_port)).await else {
            return;
        };
        let _ = local_rpc.set_nodelay(true);
        let _ = bridge_aead_tunnel(
            TokioIo::new(upgraded),
            local_rpc,
            BridgeConfig {
                send_key: keys.s2c_key,
                recv_key: keys.c2s_key,
                send_iv_prefix: keys.s2c_iv_prefix,
                recv_iv_prefix: keys.c2s_iv_prefix,
                heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
                dead_peer_timeout: DEFAULT_DEAD_PEER_TIMEOUT,
                last_heartbeat_ms: Some(Arc::clone(&sess.last_heartbeat_ms)),
                fail_on_remote_close: false,
            },
        )
        .await;
    });

    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    resp.headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    resp.headers_mut()
        .insert(UPGRADE, HeaderValue::from_static(UPGRADE_PROTOCOL));
    if let Ok(sn_val) = HeaderValue::from_str(&server_nonce) {
        resp.headers_mut().insert(HEADER_SERVER_NONCE, sn_val);
    }
    if let Some(id) = state.node_id_opt() {
        if let Ok(val) = HeaderValue::from_str(&id) {
            resp.headers_mut().insert("x-locaility-node-id", val);
        }
    }
    resp
}

pub fn rpc_routes() -> Router<NodeState> {
    Router::new()
        .route("/rpc/start", post(rpc_start))
        .route("/rpc/stop", post(rpc_stop))
        .route("/rpc/status", get(rpc_status))
        .route("/rpc/tunnel", get(rpc_tunnel))
}
