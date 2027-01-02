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
    probe_lan_identity, EncryptedRequestOutcome, LanIdentityProbe, ERR_KEY_CHANGED, ERR_POST_SEND,
    ERR_PRE_ACCEPT,
};
use wire::{
    counter96, header_value, inner_dispatch, parse_request, read_frame, read_http_head,
    write_frame, write_http_json,
};

pub(super) const MAX_HEADER_BYTES: usize = 16 * 1024;
pub(super) const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
pub(super) const FRAME_AAD: &[u8] = b"locaility-lan-v1-frame";
pub(super) const TRANSCRIPT_DOMAIN: &[u8] = b"locaility-lan-v1\0";

/// Spawn the LAN listener. Returns the bound socket address and the join
/// handle for the accept loop task.
pub async fn spawn_lan_listener(
    bind_host: &str,
    port: u16,
    identity: NodeIdentity,
    allowed_cidrs: Vec<String>,
    inner_router: Option<axum::Router>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), String> {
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
            "role": "coordinator",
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
                return handle_connect_upgrade(stream, &identity, &hello, inner_router).await;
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

/// Complete the `locaility-lan-v1` upgrade handshake and then serve AEAD frames.
async fn handle_connect_upgrade(
    mut stream: TcpStream,
    identity: &Arc<NodeIdentity>,
    hello: &str,
    inner_router: Option<axum::Router>,
) -> Result<(), String> {
    let mut parts = hello.split('.');
    let _version = parts.next();
    let c_epk_b64 = parts.next().unwrap_or("");
    let c_nonce_b64 = parts.next().unwrap_or("");
    let Ok(c_epk_vec) = URL_SAFE_NO_PAD.decode(c_epk_b64) else {
        return write_upgrade_error(&mut stream).await;
    };
    let Ok(c_nonce_vec) = URL_SAFE_NO_PAD.decode(c_nonce_b64) else {
        return write_upgrade_error(&mut stream).await;
    };
    if c_epk_vec.len() != 32 || c_nonce_vec.len() != 16 {
        return write_upgrade_error(&mut stream).await;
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

    let mut seq_in: u64 = 0;
    let mut seq_out: u64 = 0;
    loop {
        let Some(payload) = read_frame(&mut stream).await? else {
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
        let plaintext = open(&k_c2s, &counter, FRAME_AAD, ciphertext, &tag)
            .map_err(|e| format!("open frame: {e}"))?;
        seq_in += 1;
        let req: Value =
            serde_json::from_slice(&plaintext).map_err(|e| format!("parse request frame: {e}"))?;
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("GET");
        let path = req.get("path").and_then(|v| v.as_str()).unwrap_or("/");
        let req_headers = req.get("headers");
        let body = req.get("body").cloned();
        let (status, resp_headers, resp_body, raw_b64) = inner_dispatch(
            identity,
            method,
            path,
            req_headers,
            body.as_ref(),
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
        write_frame(&mut stream, &k_s2c, &counter_out, &resp_bytes).await?;
        seq_out += 1;
    }
    Ok(())
}

async fn write_upgrade_error(stream: &mut TcpStream) -> Result<(), String> {
    write_http_json(
        stream,
        "400 Bad Request",
        &json!({"error":{"code":"bad_hello","message":"malformed X-Locaility-Lan-Hello header","type":"gateway"}}),
    )
    .await
}
