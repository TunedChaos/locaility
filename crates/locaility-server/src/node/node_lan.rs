// crates/locaility-server/src/node/node_lan.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M3: single-port `locaility-lan-v1` encrypted AEAD upgrade
//! (`/lan/identity` and `/lan/connect`) mounted on `locaility-node` so paired
//! workers serve `lan://<host>:18770` alongside `/rpc/tunnel` on one socket.

use std::net::SocketAddr;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::header::{HeaderValue, CONNECTION, UPGRADE};
use axum::http::{HeaderMap, Request, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hyper_util::rt::TokioIo;
use serde_json::json;

use crate::lan::identity::{IdentityRole, NodeIdentity};
use crate::lan::net_ifaces::is_allowed_lan_ip;
use crate::lan::transport::{compute_lan_upgrade_accept, serve_lan_aead_io};
use crate::lan::UPGRADE_LAN_PROTOCOL;
use crate::node::{json_reply, node_router_without_lan, NodeState};

pub fn worker_lan_routes() -> Router<NodeState> {
    Router::new()
        .route("/lan/identity", get(get_worker_lan_identity))
        .route("/lan/connect", get(get_worker_lan_connect))
        .route("/pair/revoke", post(post_worker_pair_revoke))
}

async fn post_worker_pair_revoke(
    State(state): State<NodeState>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(resp) = crate::node::unauthorized(&state, &headers, "/pair/revoke") {
        return resp;
    }
    if let Some(resp) =
        crate::node::signature_guard(&state, "POST", &uri, &headers, &body, "/pair/revoke").await
    {
        return resp;
    }
    if !body.is_empty() && crate::safe_json::parse_bounded_json_object(&body, 16 * 1024).is_err() {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"code": "invalid_request", "message": "malformed revoke payload"}}),
        );
    }
    let _ = crate::lan::pairing::revocation::worker_leave_local(&state.state_dir);
    state
        .revoked
        .store(true, std::sync::atomic::Ordering::SeqCst);
    state.rpc.stop_all().await;
    state.distributed.stop_all().await;
    json_reply(StatusCode::OK, json!({"revoked": true}))
}

async fn get_worker_lan_identity(State(state): State<NodeState>, headers: HeaderMap) -> Response {
    let identity = match NodeIdentity::load_or_generate(&state.state_dir, IdentityRole::Worker) {
        Ok(id) => id,
        Err(e) => {
            return json_reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": {"code": "identity_error", "message": e}}),
            );
        }
    };
    let mut body = json!({
        "status": "ok",
        "role": identity.role_str(),
        "id": identity.id(),
        "fingerprint": identity.fingerprint(),
        "public_key_b64": identity.public_key_b64(),
        "version": crate::kit::VERSION,
        "protocol_version": "1",
        "transport": "lan-aead-v1",
    });
    if let Some(challenge) = headers
        .get("x-locaility-challenge")
        .and_then(|v| v.to_str().ok())
    {
        let msg = format!("locaility-lan-id-v1:{challenge}");
        let sig = identity.sign(msg.as_bytes());
        body["challenge_signature_b64"] = json!(URL_SAFE_NO_PAD.encode(sig));
    }
    json_reply(StatusCode::OK, body)
}

async fn get_worker_lan_connect(State(state): State<NodeState>, req: Request<Body>) -> Response {
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());
    if let Some(ip) = peer_ip {
        if !is_allowed_lan_ip(ip, &[]) {
            return json_reply(
                StatusCode::FORBIDDEN,
                json!({"error": {"code": "lan_ip_forbidden", "message": "peer IP is outside allowed LAN networks"}}),
            );
        }
    }
    let upgrade_ok = req
        .headers()
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|u| u.eq_ignore_ascii_case(UPGRADE_LAN_PROTOCOL));
    let hello = req
        .headers()
        .get("x-locaility-lan-hello")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let (true, Some(hello)) = (upgrade_ok, hello) else {
        return json_reply(
            StatusCode::UPGRADE_REQUIRED,
            json!({"error": {"code": "encrypted_transport_required", "message": "Upgrade: locaility-lan-v1 required"}}),
        );
    };

    let identity = match NodeIdentity::load_or_generate(&state.state_dir, IdentityRole::Worker) {
        Ok(id) => id,
        Err(e) => {
            return json_reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": {"code": "identity_error", "message": e}}),
            );
        }
    };
    let Ok((accept, k_c2s, k_s2c)) = compute_lan_upgrade_accept(&identity, &hello) else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"code": "bad_hello", "message": "malformed X-Locaility-Lan-Hello header"}}),
        );
    };

    let on_upgrade = hyper::upgrade::on(req);
    let inner_app = node_router_without_lan(state, "127.0.0.1".to_string());
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let mut io = TokioIo::new(upgraded);
        let _ =
            serve_lan_aead_io(&mut io, peer_ip, &identity, &k_c2s, &k_s2c, Some(inner_app)).await;
    });

    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    resp.headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    resp.headers_mut()
        .insert(UPGRADE, HeaderValue::from_static(UPGRADE_LAN_PROTOCOL));
    if let Ok(hv) = HeaderValue::from_str(&accept) {
        resp.headers_mut().insert("x-locaility-lan-accept", hv);
    }
    resp
}
