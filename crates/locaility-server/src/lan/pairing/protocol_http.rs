// crates/locaility-server/src/lan/pairing/protocol_http.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coordinator `/pair/request`, `/pair/poll`, and loopback admin
//! `/admin/nodes/pairing*` HTTP handlers.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::admin::authorized;
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::events::{PAIR_APPROVED, PAIR_EXPIRED, PAIR_REJECTED, PAIR_REQUESTED};
use crate::hardware_caps::{node_live_device_budget_gib, probe_remote_hardware, NodeCapability};
use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::pairing::audit::{append_audit_event, read_audit_entries, AuditRecordInput};
use crate::lan::pairing::revocation::{
    load_revoked_tombstones, revoke_paired_worker_live, InFlightRevokePolicy,
};
use crate::lan::pairing::sas_crypto::accept_worker_handshake_on_coordinator;
use crate::lan::pairing::store::{
    approve_pending_in_store, list_active_pending, load_approved_nodes, poll_request_for_worker,
    register_pending_request, reject_pending_in_store, update_approved_node_slots, NewPendingInput,
    StorePollOutcome,
};
use crate::node_discovery::{discovered_names, paired_names, state_dir_for_state};
use crate::resources::Reserves;
use crate::safe_json::parse_bounded_json_object;
use crate::state::AppState;

fn now_unix_u64() -> u64 {
    u64::try_from(crate::node_transport::now_unix_s().max(0)).unwrap_or(0)
}

fn static_and_discovered_sets(state: &AppState) -> (BTreeSet<String>, BTreeSet<String>) {
    let disc = discovered_names(state);
    let paired = paired_names(state);
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    let static_set: BTreeSet<String> = cfg
        .nodes
        .keys()
        .filter(|k| !disc.contains(*k) && !paired.contains(*k))
        .cloned()
        .collect();
    (static_set, disc)
}

fn extract_peer_ip(headers: &HeaderMap) -> IpAddr {
    headers
        .get("x-locaility-internal-peer-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<IpAddr>().ok())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

fn coordinator_event_url_for_state(state: &AppState) -> Option<String> {
    let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
    if cfg.gateway.lan.enabled {
        let host = cfg
            .gateway
            .lan
            .advertise_host
            .as_deref()
            .unwrap_or(cfg.gateway.lan.host.as_str())
            .trim();
        let port = cfg.gateway.lan.port;
        if !host.is_empty() && host != "0.0.0.0" && host != "::" {
            return Some(format!("lan://{host}:{port}/admin/nodes/events"));
        }
    }
    None
}

pub(crate) fn derive_paired_worker_slots_json(
    node_name: &str,
    cap: &NodeCapability,
    reserves: &Reserves,
) -> Vec<Value> {
    let mut slots = Vec::new();
    let gpu_budget = node_live_device_budget_gib(&cap.info, "gpu", reserves).unwrap_or(0.0);
    if gpu_budget >= 0.5 {
        let rounded = (gpu_budget * 10.0).floor() / 10.0;
        slots.push(json!({
            "name": format!("{node_name}-gpu"),
            "node": node_name,
            "role": "general",
            "device": "gpu",
            "memory_gib": rounded,
            "max_concurrency": 1,
        }));
    }
    let cpu_budget = node_live_device_budget_gib(&cap.info, "cpu", reserves).unwrap_or(0.0);
    if slots.is_empty() && cpu_budget >= 1.0 {
        let rounded = (cpu_budget * 10.0).floor() / 10.0;
        slots.push(json!({
            "name": format!("{node_name}-cpu"),
            "node": node_name,
            "role": "general",
            "device": "cpu",
            "memory_gib": rounded,
            "max_concurrency": 1,
        }));
    }
    slots
}

pub async fn post_pair_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req_obj = match parse_bounded_json_object(&body, 64 * 1024) {
        Ok(v) => v,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let get_str = |k: &str| {
        req_obj
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let Some(proposed_name) = get_str("proposed_name") else {
        return GatewayError::invalid_request("missing proposed_name").into_response();
    };
    let Some(worker_url) = get_str("worker_url") else {
        return GatewayError::invalid_request("missing worker_url").into_response();
    };
    let version = get_str("version").unwrap_or("unknown");
    let Some(worker_pubkey_b64) = get_str("worker_pubkey_b64") else {
        return GatewayError::invalid_request("missing worker_pubkey_b64").into_response();
    };
    let Some(worker_epk_b64) = get_str("worker_epk_b64") else {
        return GatewayError::invalid_request("missing worker_epk_b64").into_response();
    };
    let Some(worker_nonce_b64) = get_str("worker_nonce_b64") else {
        return GatewayError::invalid_request("missing worker_nonce_b64").into_response();
    };
    let Some(request_sig_b64) = get_str("request_sig_b64") else {
        return GatewayError::invalid_request("missing request_sig_b64").into_response();
    };
    let hardware_summary = req_obj
        .get("hardware_summary")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let state_dir = state_dir_for_state(&state);
    let coord_id = match NodeIdentity::load_or_generate(&state_dir, IdentityRole::Coordinator) {
        Ok(id) => id,
        Err(e) => return GatewayError::backend_error(e).into_response(),
    };
    let raw_tok = match crate::crypto::generate_hex_token_32b() {
        Ok(t) => t,
        Err(e) => return GatewayError::backend_error(e).into_response(),
    };
    let request_id = format!("pair_{}", &raw_tok[..20]);

    let accepted = match accept_worker_handshake_on_coordinator(
        &coord_id,
        &request_id,
        worker_pubkey_b64,
        worker_epk_b64,
        worker_nonce_b64,
        proposed_name,
        worker_url,
        version,
        request_sig_b64,
    ) {
        Ok(a) => a,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    let (static_nodes, disc_nodes) = static_and_discovered_sets(&state);
    let peer_ip = extract_peer_ip(&headers);
    let now_s = now_unix_u64();

    let rec = match register_pending_request(
        &state_dir,
        &static_nodes,
        &disc_nodes,
        NewPendingInput {
            request_id: request_id.clone(),
            worker_id: accepted.worker_id.clone(),
            worker_pubkey_b64: worker_pubkey_b64.to_string(),
            fingerprint: accepted.worker_fingerprint.clone(),
            proposed_name: proposed_name.to_string(),
            worker_url: worker_url.to_string(),
            version: version.to_string(),
            source_ip: peer_ip,
            hardware_summary,
            sas_code: accepted.sas_code,
            pair_key_material: accepted.pair_key_material,
            transcript_hash: accepted.transcript_hash,
            now_unix_s: now_s,
        },
    ) {
        Ok(r) => r,
        Err(e) if e.starts_with("rate_limited:") => {
            return json_response(
                StatusCode::TOO_MANY_REQUESTS,
                &json!({"error": {"code": "rate_limited", "message": e, "type": "gateway"}}),
            );
        }
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    let _ = append_audit_event(
        &state_dir,
        Some(&state.events),
        AuditRecordInput {
            event: PAIR_REQUESTED,
            actor: "worker",
            peer_id: Some(&rec.worker_id),
            peer_name: Some(&rec.proposed_name),
            fingerprint: Some(&rec.fingerprint),
            source_ip: Some(&rec.source_ip),
            reason: rec.previously_revoked.then_some("previously_revoked"),
        },
    );

    json_response(
        StatusCode::ACCEPTED,
        &json!({
            "state": "pending",
            "request_id": rec.request_id,
            "coordinator_id": coord_id.id(),
            "coordinator_fingerprint": coord_id.fingerprint(),
            "coord_pubkey_b64": accepted.coord_pubkey_b64,
            "coord_epk_b64": accepted.coord_epk_b64,
            "coord_nonce_b64": accepted.coord_nonce_b64,
            "coord_sig_b64": accepted.coord_sig_b64,
            "expires_at_unix_s": rec.expires_at_unix_s,
            "name_conflict": rec.name_conflict,
            "conflict_source": rec.conflict_source,
            "previously_revoked": rec.previously_revoked,
        }),
    )
}

pub async fn post_pair_poll(
    State(state): State<AppState>,
    _headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req_obj = match parse_bounded_json_object(&body, 16 * 1024) {
        Ok(v) => v,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let Some(request_id) = req_obj
        .get("request_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return GatewayError::invalid_request("missing request_id").into_response();
    };
    let Some(timestamp_s) = req_obj.get("timestamp_unix_s").and_then(Value::as_u64) else {
        return GatewayError::invalid_request("missing timestamp_unix_s").into_response();
    };
    let Some(sig_b64) = req_obj
        .get("poll_sig_b64")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return GatewayError::invalid_request("missing poll_sig_b64").into_response();
    };

    let state_dir = state_dir_for_state(&state);
    let now_s = now_unix_u64();
    match poll_request_for_worker(&state_dir, request_id, timestamp_s, sig_b64, now_s) {
        Ok(StorePollOutcome::Pending) => {
            json_response(StatusCode::OK, &json!({"state": "pending"}))
        }
        Ok(StorePollOutcome::Approved {
            sealed_credentials_b64,
        }) => json_response(
            StatusCode::OK,
            &json!({
                "state": "approved",
                "sealed_credentials_b64": sealed_credentials_b64,
            }),
        ),
        Ok(StorePollOutcome::Rejected { reason }) => json_response(
            StatusCode::OK,
            &json!({
                "state": "rejected",
                "reason": reason,
            }),
        ),
        Ok(StorePollOutcome::Expired) => {
            let _ = append_audit_event(
                &state_dir,
                Some(&state.events),
                AuditRecordInput {
                    event: PAIR_EXPIRED,
                    actor: "system",
                    peer_id: Some(request_id),
                    peer_name: None,
                    fingerprint: None,
                    source_ip: None,
                    reason: Some("pairing_ttl_expired"),
                },
            );
            json_response(StatusCode::OK, &json!({"state": "expired"}))
        }
        Err(e) => json_response(
            StatusCode::UNAUTHORIZED,
            &json!({"error": {"code": "invalid_poll_auth", "message": e, "type": "gateway"}}),
        ),
    }
}

pub async fn get_admin_pairing(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let state_dir = state_dir_for_state(&state);
    let now_s = now_unix_u64();
    let pending: Vec<Value> = list_active_pending(&state_dir, now_s)
        .into_iter()
        .map(|r| r.to_public_admin_json(now_s))
        .collect();
    let approved: Vec<Value> = load_approved_nodes(&state_dir)
        .into_values()
        .map(|n| {
            json!({
                "name": n.name,
                "worker_id": n.worker_id,
                "fingerprint": n.fingerprint,
                "url": n.url,
                "approved_at": n.approved_at,
                "slot_count": n.slots_json.len(),
            })
        })
        .collect();
    let revoked_nodes: Vec<Value> = load_revoked_tombstones(&state_dir)
        .into_values()
        .map(|t| {
            json!({
                "fingerprint": t.fingerprint,
                "worker_id": t.worker_id,
                "last_name": t.last_name,
                "revoked_at": t.revoked_at,
                "actor": t.actor,
                "reason": t.reason,
            })
        })
        .collect();
    let audit: Vec<Value> = read_audit_entries(&state_dir, 25)
        .into_iter()
        .filter_map(|e| serde_json::to_value(e).ok())
        .collect();
    json_response(
        StatusCode::OK,
        &json!({
            "pending": pending,
            "paired_nodes": approved,
            "revoked_nodes": revoked_nodes,
            "audit": audit,
        }),
    )
}

pub async fn finalize_live_paired_node(
    state: &AppState,
    state_dir: &Path,
    node_name: &str,
) -> (bool, Option<String>) {
    let _ = crate::node_discovery::discover_into(state);
    let (node_opt, timeout_s, reserves) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.nodes.get(node_name).cloned(),
            cfg.gateway.node_health_timeout_s.max(2.0),
            cfg.reserves(),
        )
    };
    let Some(node_cfg) = node_opt else {
        return (false, Some("overridden by static node entry".to_string()));
    };
    state.node_health.ensure_node(node_name, &node_cfg.url);

    let mut healthy = false;
    let mut probe_err = None;
    match crate::node_health::probe_once(node_name, &node_cfg, timeout_s).await {
        Ok(ver) => {
            healthy = true;
            if state
                .node_health
                .record_probe_ok_with_version(node_name, ver.as_deref())
            {
                state.scheduler.mark_node_up(node_name);
            }
        }
        Err(e) => {
            probe_err = Some(e);
        }
    }

    match probe_remote_hardware(node_name, &node_cfg, timeout_s).await {
        Ok(cap) => {
            let slots_json = derive_paired_worker_slots_json(node_name, &cap, &reserves);
            if !slots_json.is_empty() {
                let _ = update_approved_node_slots(state_dir, node_name, slots_json);
                let _ = crate::node_discovery::discover_into(state);
            }
            state.scheduler.update_node_capability(node_name, cap);
            healthy = true;
        }
        Err(e) => {
            if probe_err.is_none() {
                probe_err = Some(e);
            }
        }
    }
    (healthy, probe_err)
}

/// Hydrate reserve-honoring slots for an approved paired worker once its live
/// `/hardware` endpoint becomes reachable (e.g. when `locaility-node` starts
/// after `locaility node approve`). No-op if the worker already has slots.
pub(crate) fn hydrate_paired_slots_from_capability(
    state_dir: &Path,
    cfg_lock: &std::sync::Arc<std::sync::RwLock<crate::config::Config>>,
    scheduler: &crate::scheduler::Scheduler,
    node_name: &str,
    cap: &NodeCapability,
) {
    let has_cfg_slots = cfg_lock
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .slots
        .iter()
        .any(|s| s.node.as_deref() == Some(node_name));
    if has_cfg_slots {
        return;
    }
    let approved_map = load_approved_nodes(state_dir);
    let Some(entry) = approved_map.get(node_name) else {
        return;
    };
    if !entry.slots_json.is_empty() {
        return;
    }
    let reserves = cfg_lock
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .reserves();
    let slots_json = derive_paired_worker_slots_json(node_name, cap, &reserves);
    if slots_json.is_empty() {
        return;
    }
    let _ = update_approved_node_slots(state_dir, node_name, slots_json.clone());
    let parsed: Vec<crate::config::SlotConfig> = slots_json
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect();
    if parsed.is_empty() {
        return;
    }
    {
        let mut cfg = cfg_lock.write().unwrap_or_else(|e| e.into_inner());
        for sc in &parsed {
            if !cfg.slots.iter().any(|s| s.name == sc.name) {
                cfg.slots.push(sc.clone());
            }
        }
    }
    scheduler.upsert_paired_slots(&parsed);
}

pub(crate) async fn hydrate_unslotted_paired_nodes(state: &AppState) {
    let state_dir = state_dir_for_state(state);
    let approved_map = load_approved_nodes(&state_dir);
    if approved_map.is_empty() {
        return;
    }
    let (candidates, timeout_s) = {
        let cfg = state.config.read().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (name, entry) in &approved_map {
            if !entry.slots_json.is_empty() {
                continue;
            }
            let already = cfg
                .slots
                .iter()
                .any(|s| s.node.as_deref() == Some(name.as_str()));
            if !already {
                if let Some(ncfg) = cfg.nodes.get(name) {
                    out.push((name.clone(), ncfg.clone()));
                }
            }
        }
        (out, cfg.gateway.node_health_timeout_s.max(2.0))
    };
    for (name, ncfg) in candidates {
        if let Ok(ver) = crate::node_health::probe_once(&name, &ncfg, timeout_s).await {
            if state
                .node_health
                .record_probe_ok_with_version(&name, ver.as_deref())
            {
                state.scheduler.mark_node_up(&name);
            }
        }
        if let Ok(cap) = probe_remote_hardware(&name, &ncfg, timeout_s).await {
            hydrate_paired_slots_from_capability(
                &state_dir,
                &state.config,
                &state.scheduler,
                &name,
                &cap,
            );
            state.scheduler.update_node_capability(&name, cap);
        }
    }
}

pub async fn post_admin_pairing_approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let req_obj = if body.is_empty() {
        json!({})
    } else {
        match parse_bounded_json_object(&body, 16 * 1024) {
            Ok(v) => v,
            Err(e) => return GatewayError::invalid_request(e).into_response(),
        }
    };
    let sas_code = req_obj.get("code").and_then(Value::as_str);
    let fingerprint = req_obj.get("fingerprint").and_then(Value::as_str);
    let as_name = req_obj.get("as_name").and_then(Value::as_str);

    let state_dir = state_dir_for_state(&state);
    let coord_id = match NodeIdentity::load_or_generate(&state_dir, IdentityRole::Coordinator) {
        Ok(cid) => cid,
        Err(e) => return GatewayError::backend_error(e).into_response(),
    };
    let coord_uuid = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .host_uuid();
    let event_url = coordinator_event_url_for_state(&state);
    let (static_nodes, disc_nodes) = static_and_discovered_sets(&state);
    let now_s = now_unix_u64();

    let approved = match approve_pending_in_store(
        &state_dir,
        &static_nodes,
        &disc_nodes,
        &id,
        sas_code,
        fingerprint,
        as_name,
        &coord_id.id(),
        &coord_uuid,
        &coord_id.fingerprint(),
        event_url,
        now_s,
    ) {
        Ok(a) => a,
        Err(e) if e.contains("conflict") => {
            return json_response(
                StatusCode::CONFLICT,
                &json!({"error": {"code": "node_name_conflict", "message": e, "type": "gateway"}}),
            );
        }
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };

    let _ = append_audit_event(
        &state_dir,
        Some(&state.events),
        AuditRecordInput {
            event: PAIR_APPROVED,
            actor: "admin",
            peer_id: Some(&approved.worker_id),
            peer_name: Some(&approved.name),
            fingerprint: Some(&approved.fingerprint),
            source_ip: None,
            reason: None,
        },
    );

    let (probed_ok, probe_note) =
        finalize_live_paired_node(&state, &state_dir, &approved.name).await;

    json_response(
        StatusCode::OK,
        &json!({
            "approved": true,
            "node": {
                "name": approved.name,
                "worker_id": approved.worker_id,
                "fingerprint": approved.fingerprint,
                "url": approved.url,
                "source": "paired",
                "probed_ok": probed_ok,
                "probe_note": probe_note,
            }
        }),
    )
}

pub async fn post_admin_pairing_reject(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let req_obj = if body.is_empty() {
        json!({})
    } else {
        match parse_bounded_json_object(&body, 16 * 1024) {
            Ok(v) => v,
            Err(e) => return GatewayError::invalid_request(e).into_response(),
        }
    };
    let reason = req_obj.get("reason").and_then(Value::as_str);
    let state_dir = state_dir_for_state(&state);
    let now_s = now_unix_u64();

    match reject_pending_in_store(&state_dir, &id, reason, now_s) {
        Ok(rec) => {
            let _ = append_audit_event(
                &state_dir,
                Some(&state.events),
                AuditRecordInput {
                    event: PAIR_REJECTED,
                    actor: "admin",
                    peer_id: Some(&rec.worker_id),
                    peer_name: Some(&rec.proposed_name),
                    fingerprint: Some(&rec.fingerprint),
                    source_ip: Some(&rec.source_ip),
                    reason: rec.reject_reason.as_deref(),
                },
            );
            json_response(
                StatusCode::OK,
                &json!({
                    "rejected": true,
                    "request_id": rec.request_id,
                    "proposed_name": rec.proposed_name,
                }),
            )
        }
        Err(e) => GatewayError::invalid_request(e).into_response(),
    }
}

pub async fn post_admin_pairing_revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Response {
    if !authorized(&state, &headers) {
        return unauthorized_response();
    }
    let req_obj = if body.is_empty() {
        json!({})
    } else {
        match parse_bounded_json_object(&body, 16 * 1024) {
            Ok(v) => v,
            Err(e) => return GatewayError::invalid_request(e).into_response(),
        }
    };
    let policy = match InFlightRevokePolicy::parse(req_obj.get("in_flight").and_then(Value::as_str))
    {
        Ok(p) => p,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let reason = req_obj.get("reason").and_then(Value::as_str);

    match revoke_paired_worker_live(&state, &id, policy, "admin", reason).await {
        Ok(outcome) => json_response(
            StatusCode::OK,
            &json!({
                "revoked": true,
                "node": {
                    "name": outcome.name,
                    "worker_id": outcome.worker_id,
                    "fingerprint": outcome.fingerprint,
                    "in_flight_policy": outcome.in_flight_policy,
                    "cancelled_requests": outcome.cancelled_requests,
                    "notified_worker": outcome.notified_worker,
                }
            }),
        ),
        Err(e) if e.contains("not found") => json_response(
            StatusCode::NOT_FOUND,
            &json!({"error": {"code": "not_found", "message": e, "type": "invalid_request_error"}}),
        ),
        Err(e) => GatewayError::invalid_request(e).into_response(),
    }
}
