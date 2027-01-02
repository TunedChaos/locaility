// crates/locaility-server/src/lan/admin_api.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M2: loopback admin endpoints `GET /admin/coordinators` and
//! `POST /admin/coordinators` powering the Dashboard coordinator discovery,
//! advertising toggle, selection, editable fallback order, trust pinning,
//! forget, and reconnect controls.

use std::path::{Path, PathBuf};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::admin::{authorized, reload_from_disk};
use crate::error::{json_response, unauthorized_response, GatewayError};
use crate::lan::cli::build_status_json;
use crate::lan::cli_client::candidate_to_json;
use crate::lan::client_store::{
    ClientCoordinatorStore, SelectionMode, TrustMode, TrustedCoordinatorPin,
};
use crate::lan::failover::verify_and_update_roaming_pin;
use crate::lan::resolver::{
    active_local_lan_ips, discover_all_candidates, extract_url_host_port, is_loopback_url,
    parse_endpoint_socket_addr, pick_nearest_healthy, resolve_effective_target, ResolveInputs,
};
use crate::lan::transport::probe_lan_identity;
use crate::state::AppState;

fn state_dir_for(state: &AppState) -> PathBuf {
    state
        .config_path
        .as_ref()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(crate::resources::state_dir)
}

fn require_admin_check(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    if !authorized(state, headers) {
        return Err(unauthorized_response());
    }
    Ok(())
}

async fn build_coordinators_payload(state: &AppState, state_dir: &Path) -> Value {
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let store = ClientCoordinatorStore::load_or_default(state_dir);
    let adv = build_status_json(state_dir).unwrap_or_else(|_| json!({}));
    let candidates = discover_all_candidates(state_dir, &cfg, None, None, None).await;
    let local_ips = active_local_lan_ips();
    let nearest_id = pick_nearest_healthy(&candidates, &local_ips).map(|c| c.id.clone());
    let local_url = format!("http://{}:{}", cfg.gateway.host, cfg.gateway.port);
    let env_url = std::env::var("LOCAILITY_GATEWAY_URL").ok();
    let (eff_url, eff_src, eff_err) = match resolve_effective_target(&ResolveInputs {
        cli_coordinator: None,
        cli_fingerprint: None,
        env_gateway_url: env_url.as_deref(),
        store: &store,
        local_gateway_url: &local_url,
    }) {
        Ok(r) => (Some(r.url), Some(r.source), None),
        Err(e) => (None, None, Some(e)),
    };

    let trusted: Vec<Value> = store
        .trusted
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "url": p.url,
                "fingerprint": p.fingerprint,
                "trust_status": p.trust_mode.badge(p.allow_plaintext),
                "allow_plaintext": p.allow_plaintext,
                "source": p.source,
                "pinned_at": p.pinned_at,
            })
        })
        .collect();
    let rows: Vec<Value> = candidates
        .iter()
        .map(|c| candidate_to_json(c, &store, nearest_id.as_deref()))
        .collect();

    json!({
        "advertising": adv,
        "selection": {
            "mode": store.mode.as_str(),
            "selected_id": store.selected_id,
            "selected_url": store.selected_url,
            "effective_url": eff_url,
            "effective_source": eff_src,
            "error": eff_err,
            "fallback_order": store.fallback_order,
            "failback_cooldown_s": store.failback_cooldown_s,
            "sticky_target_id": store.sticky_target_id,
            "dns_domain": store.dns_domain,
            "it_config_file": store.it_config_file,
            "it_config_url": store.it_config_url,
            "require_pinned": store.require_pinned,
        },
        "nearest_healthy_id": nearest_id,
        "trusted": trusted,
        "coordinators": rows,
    })
}

pub async fn get_coordinators(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_admin_check(&state, &headers) {
        return resp;
    }
    let state_dir = state_dir_for(&state);
    let body = build_coordinators_payload(&state, &state_dir).await;
    json_response(StatusCode::OK, &body)
}

#[derive(Debug, Default)]
pub struct CoordinatorAdminRequest {
    pub action: String,
    pub target: Option<String>,
    pub fingerprint: Option<String>,
    pub confirm_tofu: bool,
    pub allow_plaintext: bool,
    pub fallback_order: Option<Vec<String>>,
    pub dns_domain: Option<String>,
    pub it_config_file: Option<String>,
    pub it_config_url: Option<String>,
    pub all: bool,
    pub advertise: Option<bool>,
    pub enable_lan_listener: bool,
    pub display_name: Option<String>,
    pub advertise_host: Option<String>,
    pub port: Option<u16>,
}

impl CoordinatorAdminRequest {
    fn from_safe_value(v: &Value) -> Result<Self, String> {
        let str_opt = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let bool_or = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        let fallback_order = match v.get("fallback_order") {
            Some(Value::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or("fallback_order items must be strings")?;
                    out.push(s.to_string());
                }
                Some(out)
            }
            Some(Value::Null) | None => None,
            _ => return Err("fallback_order must be an array of strings".to_string()),
        };
        let port = match v.get("port") {
            Some(Value::Number(n)) => {
                let raw = n
                    .as_u64()
                    .filter(|&p| (1..=65535).contains(&p))
                    .ok_or("port must be an integer in 1..=65535")?;
                Some(raw as u16)
            }
            Some(Value::Null) | None => None,
            _ => return Err("port must be an integer in 1..=65535".to_string()),
        };
        Ok(Self {
            action: str_opt("action").unwrap_or_default(),
            target: str_opt("target"),
            fingerprint: str_opt("fingerprint"),
            confirm_tofu: bool_or("confirm_tofu"),
            allow_plaintext: bool_or("allow_plaintext"),
            fallback_order,
            dns_domain: str_opt("dns_domain"),
            it_config_file: str_opt("it_config_file"),
            it_config_url: str_opt("it_config_url"),
            all: bool_or("all"),
            advertise: v.get("advertise").and_then(Value::as_bool),
            enable_lan_listener: bool_or("enable_lan_listener"),
            display_name: str_opt("display_name"),
            advertise_host: str_opt("advertise_host"),
            port,
        })
    }
}

pub async fn post_coordinators(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = require_admin_check(&state, &headers) {
        return resp;
    }
    let val = match crate::safe_json::parse_bounded_json_object(&body, 64 * 1024) {
        Ok(v) => v,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let req = match CoordinatorAdminRequest::from_safe_value(&val) {
        Ok(r) => r,
        Err(e) => return GatewayError::invalid_request(e).into_response(),
    };
    let state_dir = state_dir_for(&state);
    let action = req.action.trim().to_ascii_lowercase();

    match action.as_str() {
        "select" => handle_select(&state, &state_dir, req).await,
        "set_fallbacks" => handle_set_fallbacks(&state, &state_dir, req).await,
        "forget" => handle_forget(&state, &state_dir, req).await,
        "reconnect" => handle_reconnect(&state, &state_dir).await,
        "advertise" => handle_advertise(&state, &state_dir, req).await,
        other => GatewayError::invalid_request(format!(
            "unknown /admin/coordinators action '{other}' (expected select, set_fallbacks, forget, reconnect, or advertise)"
        ))
        .into_response(),
    }
}

async fn handle_select(
    state: &AppState,
    state_dir: &Path,
    req: CoordinatorAdminRequest,
) -> Response {
    let Some(raw_target) = req
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return GatewayError::invalid_request("target is required for action 'select'")
            .into_response();
    };
    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    if let Some(d) = req.dns_domain {
        let t = d.trim();
        store.dns_domain = if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        };
    }
    if let Some(f) = req.it_config_file {
        let t = f.trim();
        store.it_config_file = if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        };
    }
    if let Some(u) = req.it_config_url {
        let t = u.trim();
        if !t.is_empty() {
            if let Err(e) = crate::lan::it_discovery::validate_it_config_url(t) {
                return GatewayError::invalid_request(e).into_response();
            }
            store.it_config_url = Some(t.to_string());
        } else {
            store.it_config_url = None;
        }
    }

    if raw_target.eq_ignore_ascii_case("local") {
        store.mode = SelectionMode::Local;
        store.selected_id = None;
        store.selected_url = None;
    } else if raw_target.eq_ignore_ascii_case("auto") {
        store.mode = SelectionMode::Auto;
        store.selected_id = None;
        store.selected_url = None;
    } else {
        let cfg = state
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let candidates = discover_all_candidates(state_dir, &cfg, None, None, None).await;
        let matched = candidates.iter().find(|c| {
            !c.is_local
                && (c.id.eq_ignore_ascii_case(raw_target)
                    || c.name.eq_ignore_ascii_case(raw_target)
                    || c.url
                        .trim_end_matches('/')
                        .eq_ignore_ascii_case(raw_target.trim_end_matches('/')))
        });

        let (pin_id, pin_name, pin_url, live_fp, src) = if let Some(c) = matched {
            (
                c.id.clone(),
                c.name.clone(),
                c.url.clone(),
                c.fingerprint.clone(),
                c.source.clone(),
            )
        } else {
            let Some((scheme, _, _)) = extract_url_host_port(raw_target) else {
                return GatewayError::invalid_request(format!(
                    "coordinator '{raw_target}' not found"
                ))
                .into_response();
            };
            if scheme == "http" && !is_loopback_url(raw_target) && !req.allow_plaintext {
                return GatewayError::invalid_request(
                    "plaintext http:// beyond loopback is refused unless allow_plaintext is explicitly confirmed",
                )
                .into_response();
            }
            let norm_url = if raw_target.contains("://") {
                raw_target.to_string()
            } else {
                format!("lan://{raw_target}")
            };
            let probed = match parse_endpoint_socket_addr(&norm_url) {
                Ok(addr) => probe_lan_identity(addr, 2.0).await.ok(),
                Err(_) => None,
            };
            let fp = probed
                .as_ref()
                .filter(|p| p.challenge_verified)
                .map(|p| p.fingerprint.clone())
                .or_else(|| req.fingerprint.clone());
            let id = probed
                .as_ref()
                .map(|p| p.id.clone())
                .or_else(|| {
                    fp.as_ref()
                        .filter(|s| s.starts_with("sha256:") && s.len() == 71)
                        .map(|s| s["sha256:".len()..][..32].to_string())
                })
                .unwrap_or_else(|| norm_url.clone());
            (
                id,
                "remote-coordinator".to_string(),
                norm_url,
                fp,
                "manual".to_string(),
            )
        };

        if let Some(existing) = store
            .find_trusted(&pin_id)
            .or_else(|| store.find_trusted(&pin_url))
        {
            if let Some(ref lfp) = live_fp {
                if !existing.fingerprint.is_empty() && lfp != &existing.fingerprint {
                    let _ = crate::lan::pairing::audit::append_audit_event(
                        state_dir,
                        Some(&state.events),
                        crate::lan::pairing::audit::AuditRecordInput {
                            event: crate::events::COORDINATOR_KEY_CHANGED,
                            actor: "client_select",
                            peer_id: Some(&existing.id),
                            peer_name: Some(&existing.name),
                            fingerprint: Some(lfp),
                            source_ip: None,
                            reason: Some("pinned_coordinator_fingerprint_changed"),
                        },
                    );
                    return json_response(
                        StatusCode::CONFLICT,
                        &json!({
                            "error": {
                                "code": "coordinator_key_changed",
                                "message": format!(
                                    "coordinator '{}' presented changed fingerprint {} (expected pinned {}); forget the old pin first before trusting a new key",
                                    existing.name, lfp, existing.fingerprint
                                ),
                                "type": "conflict"
                            }
                        }),
                    );
                }
            }
        } else if !req.allow_plaintext {
            let Some(fp) = live_fp.clone().or_else(|| req.fingerprint.clone()) else {
                return GatewayError::invalid_request(
                    "coordinator Ed25519 fingerprint could not be verified; provide expected fingerprint",
                )
                .into_response();
            };
            if let Some(exp) = req
                .fingerprint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if exp != fp {
                    return json_response(
                        StatusCode::CONFLICT,
                        &json!({
                            "error": {
                                "code": "fingerprint_mismatch",
                                "message": format!("expected {exp}, got {fp}"),
                                "type": "conflict"
                            }
                        }),
                    );
                }
            } else if store.require_pinned {
                return GatewayError::invalid_request(
                    "IT policy requires pre-pinned fingerprints; TOFU is disabled",
                )
                .into_response();
            } else if !req.confirm_tofu {
                return json_response(
                    StatusCode::CONFLICT,
                    &json!({
                        "error": {
                            "code": "tofu_confirmation_required",
                            "message": format!("confirm fingerprint {fp} before trusting coordinator '{pin_name}'"),
                            "fingerprint": fp,
                            "type": "conflict"
                        }
                    }),
                );
            }
            let tm = if req.fingerprint.is_some() {
                TrustMode::Pinned
            } else {
                TrustMode::Tofu
            };
            store.upsert_trusted(TrustedCoordinatorPin {
                id: pin_id.clone(),
                name: pin_name,
                url: pin_url.clone(),
                fingerprint: fp,
                trust_mode: tm,
                allow_plaintext: false,
                source: src,
                pinned_at: crate::clock::utc_now_iso(),
            });
        } else {
            store.upsert_trusted(TrustedCoordinatorPin {
                id: pin_id.clone(),
                name: pin_name,
                url: pin_url.clone(),
                fingerprint: live_fp.unwrap_or_default(),
                trust_mode: TrustMode::PlaintextConsent,
                allow_plaintext: true,
                source: src,
                pinned_at: crate::clock::utc_now_iso(),
            });
        }
        store.mode = SelectionMode::Manual;
        store.selected_id = Some(pin_id);
        store.selected_url = Some(pin_url);
    }

    if let Some(fbs) = req.fallback_order {
        store.fallback_order = fbs;
    }
    if let Err(e) = store.save(state_dir) {
        return GatewayError::invalid_request(e).into_response();
    }
    let body = build_coordinators_payload(state, state_dir).await;
    json_response(StatusCode::OK, &body)
}

async fn handle_set_fallbacks(
    state: &AppState,
    state_dir: &Path,
    req: CoordinatorAdminRequest,
) -> Response {
    let Some(fbs) = req.fallback_order else {
        return GatewayError::invalid_request("fallback_order array is required").into_response();
    };
    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    for item in &fbs {
        if !item.eq_ignore_ascii_case("local") && store.find_trusted(item).is_none() {
            return GatewayError::invalid_request(format!(
                "fallback coordinator '{item}' is not in trusted pins"
            ))
            .into_response();
        }
    }
    store.fallback_order = fbs;
    if let Err(e) = store.save(state_dir) {
        return GatewayError::invalid_request(e).into_response();
    }
    let body = build_coordinators_payload(state, state_dir).await;
    json_response(StatusCode::OK, &body)
}

async fn handle_forget(
    state: &AppState,
    state_dir: &Path,
    req: CoordinatorAdminRequest,
) -> Response {
    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    if req.all {
        store.forget_all();
    } else if let Some(t) = req
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !store.forget(t) {
            return GatewayError::invalid_request(format!("trusted coordinator '{t}' not found"))
                .into_response();
        }
    } else {
        return GatewayError::invalid_request("target or all=true is required for forget")
            .into_response();
    }
    if let Err(e) = store.save(state_dir) {
        return GatewayError::invalid_request(e).into_response();
    }
    let body = build_coordinators_payload(state, state_dir).await;
    json_response(StatusCode::OK, &body)
}

async fn handle_reconnect(state: &AppState, state_dir: &Path) -> Response {
    let mut store = ClientCoordinatorStore::load_or_default(state_dir);
    store.sticky_target_id = None;
    store.sticky_since_unix_s = None;

    // If a pinned coordinator changed IP on mDNS/DNS, verify Ed25519 key before updating URL.
    if let Some(sel_id) = store.selected_id.clone() {
        let cfg = state
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let candidates = discover_all_candidates(state_dir, &cfg, None, None, None).await;
        if let Some(cand) = candidates.iter().find(|c| c.id == sel_id) {
            if let Err(e) = verify_and_update_roaming_pin(&mut store, &sel_id, &cand.url).await {
                let _ = crate::lan::pairing::audit::append_audit_event(
                    state_dir,
                    Some(&state.events),
                    crate::lan::pairing::audit::AuditRecordInput {
                        event: crate::events::COORDINATOR_KEY_CHANGED,
                        actor: "client_reconnect",
                        peer_id: Some(&sel_id),
                        peer_name: Some(&cand.name),
                        fingerprint: cand.fingerprint.as_deref(),
                        source_ip: None,
                        reason: Some(&e),
                    },
                );
                return json_response(
                    StatusCode::CONFLICT,
                    &json!({
                        "error": {
                            "code": "coordinator_key_changed",
                            "message": e,
                            "type": "conflict"
                        }
                    }),
                );
            }
        }
    }
    let _ = store.save(state_dir);
    let body = build_coordinators_payload(state, state_dir).await;
    json_response(StatusCode::OK, &body)
}

async fn handle_advertise(
    state: &AppState,
    state_dir: &Path,
    req: CoordinatorAdminRequest,
) -> Response {
    let want_on = req.advertise.unwrap_or(true);
    let res = crate::lan::cli::apply_advertise_toggle_from_admin(
        state_dir,
        want_on,
        req.enable_lan_listener,
        req.port,
        req.display_name,
        req.advertise_host,
    );
    match res {
        Ok(()) => {
            let _ = reload_from_disk(state).await;
            let body = build_coordinators_payload(state, state_dir).await;
            json_response(StatusCode::OK, &body)
        }
        Err((needs_confirm, msg)) => {
            let code = if needs_confirm {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            json_response(
                code,
                &json!({
                    "error": {
                        "code": if needs_confirm { "lan_listener_confirmation_required" } else { "advertise_failed" },
                        "message": msg,
                        "type": "gateway"
                    }
                }),
            )
        }
    }
}
