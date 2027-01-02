// crates/locaility-server/src/lan/transport.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M1: `locaility-lan-v1` wire transport.
//!
//! The outer listener speaks a minimal HTTP/1.1 surface on a raw `TcpStream`:
//! plain `GET /lan/identity` for discovery, and an authenticated encrypted
//! upgrade (`GET /lan/connect` + `Upgrade: locaility-lan-v1`) that switches
//! the connection to length-prefixed ChaCha20-Poly1305 AEAD frames. Admin and
//! dashboard routes are never exposed on the LAN listener.

use std::net::SocketAddr;
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::lan::identity::{derive_aead_subkey, NodeIdentity};
use crate::lan::net_ifaces::is_allowed_lan_ip;
use crate::lan::UPGRADE_LAN_PROTOCOL;
use crate::node_transport::sha256;
use crate::rpc_tunnel::chacha20poly1305::{open, TAG_LEN};

#[path = "transport_wire.rs"]
mod wire;

#[allow(unused_imports)]
pub use wire::{
    client_get_encrypted_json, client_request_encrypted_ex, client_request_encrypted_json,
    client_request_encrypted_raw, probe_lan_identity, EncryptedRequestOutcome, LanIdentityProbe,
    ERR_KEY_CHANGED, ERR_POST_SEND, ERR_PRE_ACCEPT,
};
use wire::{
    counter96, header_value, inner_dispatch, parse_request, read_frame, read_http_head,
    write_frame, write_http_json,
};

pub(super) const MAX_HEADER_BYTES: usize = 16 * 1024;
pub(super) const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
pub(super) const FRAME_AAD: &[u8] = b"locaility-lan-v1-frame";
pub(super) const TRANSCRIPT_DOMAIN: &[u8] = b"locaility-lan-v1\0";

fn lan_http_bridge_runner(
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    payload: Vec<u8>,
    content_type: Option<String>,
    timeout_s: f64,
    expected_fingerprint: String,
) -> locaility_core::http_client::LanHttpFuture {
    Box::pin(async move {
        let rest = url
            .strip_prefix("lan://")
            .or_else(|| url.strip_prefix("LAN://"))
            .unwrap_or(url.as_str());
        let (authority, path_rest) = match rest.find(['/', '?']) {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let addr = tokio::net::lookup_host(authority)
            .await
            .map_err(|e| format!("resolve lan://{authority}: {e}"))?
            .next()
            .ok_or_else(|| format!("resolve lan://{authority}: no addresses"))?;
        let mut hdr_pairs: Vec<(&str, String)> = headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.clone()))
            .collect();
        if let Some(ref ct) = content_type {
            if !hdr_pairs
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                hdr_pairs.push(("Content-Type", ct.clone()));
            }
        }
        let dur = std::time::Duration::from_secs_f64(timeout_s.max(0.2));
        let raw_opt = if payload.is_empty()
            && (method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD"))
        {
            None
        } else {
            Some(payload.as_slice())
        };
        let outcome = tokio::time::timeout(
            dur,
            client_request_encrypted_raw(
                addr,
                &expected_fingerprint,
                &method,
                path_rest,
                &hdr_pairs,
                None,
                raw_opt,
            ),
        )
        .await
        .map_err(|_| format!("lan request to {url} timed out after {timeout_s:.1}s"))??;
        let mut hmap = axum::http::HeaderMap::new();
        for (hk, hv) in &outcome.headers {
            if let (Ok(hn), Ok(hval)) = (
                axum::http::HeaderName::from_bytes(hk.as_bytes()),
                axum::http::HeaderValue::from_str(hv),
            ) {
                hmap.insert(hn, hval);
            }
        }
        Ok((outcome.status, outcome.raw_bytes, hmap))
    })
}

/// Register the `locaility-lan-v1` encrypted transport handler in `locaility-core`
/// so `http_json_ca` / `http_raw_ca` transparently execute `lan://` worker requests.
pub fn ensure_lan_http_bridge_registered() {
    locaility_core::http_client::register_lan_http_handler(lan_http_bridge_runner);
}

/// Spawn the LAN listener. Returns the bound socket address and the join
/// handle for the accept loop task.
pub async fn spawn_lan_listener(
    bind_host: &str,
    port: u16,
    identity: NodeIdentity,
    allowed_cidrs: Vec<String>,
    inner_router: Option<axum::Router>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), String> {
    ensure_lan_http_bridge_registered();
    let bind_addr = format!("{bind_host}:{port}");
    let listener = TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| format!("bind {bind_addr}: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?;
    let identity = Arc::new(identity);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                continue;
            };
            let identity = Arc::clone(&identity);
            let cidrs = allowed_cidrs.clone();
            let router = inner_router.clone();
            tokio::spawn(async move {
                if let Err(e) = handle_connection(stream, peer, identity, cidrs, router).await {
                    eprintln!("lan connection error from {peer}: {e}");
                }
            });
        }
    });
    Ok((local_addr, task))
}

/// Spawn a test-only encrypted LAN server on 127.0.0.1 with an ephemeral port.
#[cfg(test)]
pub async fn spawn_test_encrypted_lan_server(
    identity: NodeIdentity,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), String> {
    spawn_lan_listener("127.0.0.1", 0, identity, Vec::new(), None).await
}

async fn handle_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    identity: Arc<NodeIdentity>,
    allowed_cidrs: Vec<String>,
    inner_router: Option<axum::Router>,
) -> Result<(), String> {
    if !is_allowed_lan_ip(peer.ip(), &allowed_cidrs) {
        write_http_json(
            &mut stream,
            "403 Forbidden",
            &json!({"error":{"code":"lan_ip_forbidden","message":"peer IP is outside allowed LAN networks","type":"gateway"}}),
        )
        .await?;
        return Ok(());
    }
    let head = read_http_head(&mut stream).await?;
    let Some((method, path, headers)) = parse_request(&head) else {
        write_http_json(
            &mut stream,
            "400 Bad Request",
            &json!({"error":{"code":"bad_request","message":"malformed HTTP request","type":"gateway"}}),
        )
        .await?;
        return Ok(());
    };
    let is_admin = path == "/admin"
        || path.starts_with("/admin/")
        || path == "/dashboard"
        || path.starts_with("/dashboard/");
    if is_admin {
        write_http_json(
            &mut stream,
            "403 Forbidden",
            &json!({"error":{"code":"lan_admin_forbidden","message":"admin and dashboard routes are loopback-only","type":"gateway"}}),
        )
        .await?;
        return Ok(());
    }
    if method == "GET" && path == "/lan/identity" {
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
        if let Some(challenge) = header_value(&headers, "x-locaility-challenge") {
            let msg = format!("locaility-lan-id-v1:{challenge}");
            let sig = identity.sign(msg.as_bytes());
            body["challenge_signature_b64"] = json!(URL_SAFE_NO_PAD.encode(sig));
        }
        write_http_json(&mut stream, "200 OK", &body).await?;
        return Ok(());
    }
    if method == "GET" && path == "/lan/connect" {
        let upgrade_ok = header_value(&headers, "upgrade").as_deref() == Some(UPGRADE_LAN_PROTOCOL);
        let hello = header_value(&headers, "x-locaility-lan-hello");
        if upgrade_ok {
            if let Some(hello) = hello {
                return handle_connect_upgrade(stream, peer.ip(), &identity, &hello, inner_router)
                    .await;
            }
        }
    }
    write_http_json(
        &mut stream,
        "426 Upgrade Required",
        &json!({"error":{"code":"encrypted_transport_required","message":"Upgrade: locaility-lan-v1 required on LAN listener","type":"gateway"}}),
    )
    .await
}

pub(crate) fn compute_lan_upgrade_accept(
    identity: &NodeIdentity,
    hello: &str,
) -> Result<(String, [u8; 32], [u8; 32]), String> {
    let mut parts = hello.split('.');
    let _version = parts.next();
    let c_epk_b64 = parts.next().unwrap_or("");
    let c_nonce_b64 = parts.next().unwrap_or("");
    let c_epk_vec = URL_SAFE_NO_PAD
        .decode(c_epk_b64)
        .map_err(|_| "malformed client epk".to_string())?;
    let c_nonce_vec = URL_SAFE_NO_PAD
        .decode(c_nonce_b64)
        .map_err(|_| "malformed client nonce".to_string())?;
    if c_epk_vec.len() != 32 || c_nonce_vec.len() != 16 {
        return Err("invalid client hello field lengths".to_string());
    }
    let mut c_epk = [0u8; 32];
    c_epk.copy_from_slice(&c_epk_vec);
    let mut c_nonce = [0u8; 16];
    c_nonce.copy_from_slice(&c_nonce_vec);

    let mut s_esk_bytes = [0u8; 32];
    let mut s_nonce = [0u8; 16];
    getrandom::fill(&mut s_esk_bytes).map_err(|e| format!("getrandom esk: {e}"))?;
    getrandom::fill(&mut s_nonce).map_err(|e| format!("getrandom nonce: {e}"))?;
    let s_esk = StaticSecret::from(s_esk_bytes);
    s_esk_bytes.fill(0);
    let s_epk = PublicKey::from(&s_esk).to_bytes();
    let server_pk = *identity.public_key_bytes();

    let mut transcript = Vec::with_capacity(TRANSCRIPT_DOMAIN.len() + 128);
    transcript.extend_from_slice(TRANSCRIPT_DOMAIN);
    transcript.extend_from_slice(&c_epk);
    transcript.extend_from_slice(&c_nonce);
    transcript.extend_from_slice(&s_epk);
    transcript.extend_from_slice(&s_nonce);
    transcript.extend_from_slice(&server_pk);
    let h = sha256(&transcript);
    let sig = identity.sign(&h);
    let shared = s_esk.diffie_hellman(&PublicKey::from(c_epk)).to_bytes();
    let k_c2s = derive_aead_subkey(&shared, &transcript, b"locaility-lan-v1-c2s");
    let k_s2c = derive_aead_subkey(&shared, &transcript, b"locaility-lan-v1-s2c");
    drop(s_esk);

    let accept = format!(
        "v1.{}.{}.{}.{}",
        URL_SAFE_NO_PAD.encode(s_epk),
        URL_SAFE_NO_PAD.encode(s_nonce),
        URL_SAFE_NO_PAD.encode(server_pk),
        URL_SAFE_NO_PAD.encode(sig),
    );
    Ok((accept, k_c2s, k_s2c))
}

pub(crate) async fn serve_lan_aead_io<S>(
    stream: &mut S,
    peer_ip: Option<std::net::IpAddr>,
    identity: &NodeIdentity,
    k_c2s: &[u8; 32],
    k_s2c: &[u8; 32],
    inner_router: Option<axum::Router>,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut seq_in: u64 = 0;
    let mut seq_out: u64 = 0;
    loop {
        let Some(payload) = read_frame(stream).await? else {
            break;
        };
        if payload.len() < TAG_LEN {
            return Err("frame shorter than AEAD tag".to_string());
        }
        let split = payload.len() - TAG_LEN;
        let (ciphertext, tag_bytes) = payload.split_at(split);
        let mut tag = [0u8; TAG_LEN];
        tag.copy_from_slice(tag_bytes);
        let counter = counter96(1, seq_in);
        let plaintext = open(k_c2s, &counter, FRAME_AAD, ciphertext, &tag)
            .map_err(|e| format!("open frame: {e}"))?;
        seq_in += 1;
        let req: Value =
            serde_json::from_slice(&plaintext).map_err(|e| format!("parse request frame: {e}"))?;
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("GET");
        let path = req.get("path").and_then(|v| v.as_str()).unwrap_or("/");
        let req_headers = req.get("headers");
        let body = req.get("body").cloned();
        let raw_body_b64 = req.get("raw_body_b64").and_then(Value::as_str);
        let (status, resp_headers, resp_body, raw_b64) = inner_dispatch(
            identity,
            peer_ip,
            method,
            path,
            req_headers,
            body.as_ref(),
            raw_body_b64,
            inner_router.clone(),
        )
        .await;
        let mut resp = json!({"status": status, "headers": resp_headers, "body": resp_body});
        if let Some(b64) = raw_b64 {
            resp["raw_b64"] = json!(b64);
        }
        let resp_bytes =
            serde_json::to_vec(&resp).map_err(|e| format!("serialize response: {e}"))?;
        let counter_out = counter96(2, seq_out);
        write_frame(stream, k_s2c, &counter_out, &resp_bytes).await?;
        seq_out += 1;
    }
    Ok(())
}

/// Complete the `locaility-lan-v1` upgrade handshake and then serve AEAD frames.
async fn handle_connect_upgrade(
    mut stream: TcpStream,
    peer_ip: std::net::IpAddr,
    identity: &Arc<NodeIdentity>,
    hello: &str,
    inner_router: Option<axum::Router>,
) -> Result<(), String> {
    let Ok((accept, k_c2s, k_s2c)) = compute_lan_upgrade_accept(identity, hello) else {
        return write_upgrade_error(&mut stream).await;
    };
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {UPGRADE_LAN_PROTOCOL}\r\nX-Locaility-Lan-Accept: {accept}\r\n\r\n"
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|e| format!("write 101: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("flush 101: {e}"))?;

    serve_lan_aead_io(
        &mut stream,
        Some(peer_ip),
        identity,
        &k_c2s,
        &k_s2c,
        inner_router,
    )
    .await
}

async fn write_upgrade_error(stream: &mut TcpStream) -> Result<(), String> {
    write_http_json(
        stream,
        "400 Bad Request",
        &json!({"error":{"code":"bad_hello","message":"malformed X-Locaility-Lan-Hello header","type":"gateway"}}),
    )
    .await
}
