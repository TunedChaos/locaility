// crates/locaility-server/src/lan/transport_wire.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Inner AEAD framing, HTTP header helpers, inner LAN router dispatch, and
//! client handshake + key-pin verification for `locaility-lan-v1`.

use std::net::SocketAddr;

use axum::body::Body;
use axum::http::{Method, Request};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use http_body_util::BodyExt;
use hyper::service::Service;
use hyper_util::service::TowerToHyperService;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::lan::identity::{derive_aead_subkey, fingerprint_of_pubkey, NodeIdentity};
use crate::lan::UPGRADE_LAN_PROTOCOL;
use crate::node_transport::sha256;
use crate::rpc_tunnel::chacha20poly1305::{open, seal, COUNTER_96_LEN, TAG_LEN};

use super::{FRAME_AAD, MAX_FRAME_BYTES, MAX_HEADER_BYTES, TRANSCRIPT_DOMAIN};

pub(super) fn counter96(dir: u8, seq: u64) -> [u8; COUNTER_96_LEN] {
    let mut out = [0u8; COUNTER_96_LEN];
    out[0] = dir;
    out[4..12].copy_from_slice(&seq.to_le_bytes());
    out
}

pub(super) async fn read_http_head(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while buf.len() < MAX_HEADER_BYTES {
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| format!("read http header: {e}"))?;
        if n == 0 {
            return Err("eof reading http header".to_string());
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            return Ok(buf);
        }
    }
    Err("http header exceeds 16 KiB limit".to_string())
}

pub(super) type HeaderPair = (String, String);
pub(super) type ParsedRequest = (String, String, Vec<HeaderPair>);

pub(super) fn parse_request(head: &[u8]) -> Option<ParsedRequest> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_ascii_uppercase();
    let path = parts.next()?.to_string();
    let _proto = parts.next()?;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (k, v) = line.split_once(':')?;
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    Some((method, path, headers))
}

pub(super) fn parse_response(head: &[u8]) -> Option<(u16, Vec<(String, String)>)> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next()?;
    let mut parts = status_line.split_whitespace();
    let _http = parts.next()?;
    let code: u16 = parts.next()?.parse().ok()?;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let (k, v) = line.split_once(':')?;
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    Some((code, headers))
}

pub(super) fn header_value(headers: &[(String, String)], key_lower: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k == key_lower)
        .map(|(_, v)| v.clone())
}

pub(super) async fn write_http_json(
    stream: &mut TcpStream,
    status_line: &str,
    body: &Value,
) -> Result<(), String> {
    let payload = serde_json::to_vec(body).map_err(|e| format!("json encode: {e}"))?;
    let head = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|e| format!("write response head: {e}"))?;
    stream
        .write_all(&payload)
        .await
        .map_err(|e| format!("write response body: {e}"))?;
    stream.flush().await.map_err(|e| format!("flush: {e}"))
}

pub(super) async fn read_frame(stream: &mut TcpStream) -> Result<Option<Vec<u8>>, String> {
    let mut len_buf = [0u8; 4];
    match stream.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(format!("read frame len: {e}")),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if !(TAG_LEN..=MAX_FRAME_BYTES + TAG_LEN).contains(&len) {
        return Err(format!("invalid AEAD frame length {len}"));
    }
    let mut payload = vec![0u8; len];
    stream
        .read_exact(&mut payload)
        .await
        .map_err(|e| format!("read frame payload: {e}"))?;
    Ok(Some(payload))
}

pub(super) async fn write_frame(
    stream: &mut TcpStream,
    key: &[u8; 32],
    counter: &[u8; COUNTER_96_LEN],
    plaintext: &[u8],
) -> Result<(), String> {
    if plaintext.len() > MAX_FRAME_BYTES {
        return Err("plaintext exceeds max LAN AEAD frame size".to_string());
    }
    let (ciphertext, tag) = seal(key, counter, FRAME_AAD, plaintext);
    let total = u32::try_from(ciphertext.len() + TAG_LEN)
        .map_err(|_| "AEAD frame length overflow".to_string())?;
    stream
        .write_all(&total.to_be_bytes())
        .await
        .map_err(|e| format!("write frame len: {e}"))?;
    stream
        .write_all(&ciphertext)
        .await
        .map_err(|e| format!("write ciphertext: {e}"))?;
    stream
        .write_all(&tag)
        .await
        .map_err(|e| format!("write tag: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("flush frame: {e}"))
}

pub(super) async fn inner_dispatch(
    identity: &NodeIdentity,
    method: &str,
    path: &str,
    body: Option<&Value>,
    router: Option<axum::Router>,
) -> (u16, Value) {
    let clean_path = path.split('?').next().unwrap_or(path);
    if clean_path == "/admin"
        || clean_path.starts_with("/admin/")
        || clean_path == "/dashboard"
        || clean_path.starts_with("/dashboard/")
    {
        return (
            403,
            json!({
                "error": {
                    "code": "lan_admin_forbidden",
                    "message": "admin and dashboard routes are not exposed on the LAN listener",
                    "type": "gateway"
                }
            }),
        );
    }
    if method.eq_ignore_ascii_case("GET") && clean_path == "/lan/identity" {
        return (
            200,
            json!({
                "status": "ok",
                "role": "coordinator",
                "id": identity.id(),
                "fingerprint": identity.fingerprint(),
                "public_key_b64": identity.public_key_b64(),
                "version": crate::kit::VERSION,
                "protocol_version": "1",
                "transport": "lan-aead-v1",
            }),
        );
    }
    if let Some(app) = router {
        let parsed_method = Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET);
        let payload = body
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::to_vec(v).ok())
            .unwrap_or_default();
        let mut builder = Request::builder()
            .method(parsed_method)
            .uri(path)
            .header("Host", "127.0.0.1");
        if !payload.is_empty() {
            builder = builder.header("Content-Type", "application/json");
        }
        if let Ok(req) = builder.body(Body::from(payload)) {
            let svc = TowerToHyperService::new(app);
            let Ok(resp) = svc.call(req).await;
            let code = resp.status().as_u16();
            let raw = resp
                .into_body()
                .collect()
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            let val = serde_json::from_slice::<Value>(&raw)
                .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&raw) }));
            return (code, val);
        }
    }
    if method.eq_ignore_ascii_case("GET") && clean_path == "/health" {
        return (
            200,
            json!({
                "status": "ok",
                "version": crate::kit::VERSION,
                "role": "coordinator",
                "id": identity.id(),
            }),
        );
    }
    (
        404,
        json!({
            "error": {
                "code": "not_found",
                "message": "route not found on LAN listener",
                "type": "gateway"
            }
        }),
    )
}

#[allow(dead_code)]
pub async fn client_request_encrypted_json(
    addr: SocketAddr,
    expected_fingerprint: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let mut stream = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("connect {addr}: {e}"))?;

    let mut c_esk_bytes = [0u8; 32];
    let mut c_nonce = [0u8; 16];
    getrandom::fill(&mut c_esk_bytes).map_err(|e| format!("getrandom esk: {e}"))?;
    getrandom::fill(&mut c_nonce).map_err(|e| format!("getrandom nonce: {e}"))?;
    let c_esk = StaticSecret::from(c_esk_bytes);
    c_esk_bytes.fill(0);
    let c_epk = PublicKey::from(&c_esk).to_bytes();

    let hello = format!(
        "v1.{}.{}",
        URL_SAFE_NO_PAD.encode(c_epk),
        URL_SAFE_NO_PAD.encode(c_nonce)
    );
    let req = format!(
        "GET /lan/connect HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: {UPGRADE_LAN_PROTOCOL}\r\nX-Locaility-Lan-Hello: {hello}\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("write upgrade request: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("flush upgrade: {e}"))?;

    let resp_head = read_http_head(&mut stream).await?;
    let (status, headers) =
        parse_response(&resp_head).ok_or_else(|| "malformed upgrade response".to_string())?;
    if status != 101 {
        return Err(format!(
            "LAN upgrade rejected with HTTP {status} (expected 101)"
        ));
    }
    let accept = header_value(&headers, "x-locaility-lan-accept")
        .ok_or_else(|| "missing X-Locaility-Lan-Accept header".to_string())?;
    let parts: Vec<&str> = accept.split('.').collect();
    if parts.len() != 5 || parts[0] != "v1" {
        return Err("malformed X-Locaility-Lan-Accept header".to_string());
    }
    let s_epk_vec = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|e| format!("decode server epk: {e}"))?;
    let s_nonce_vec = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|e| format!("decode server nonce: {e}"))?;
    let server_pk_vec = URL_SAFE_NO_PAD
        .decode(parts[3])
        .map_err(|e| format!("decode server pubkey: {e}"))?;
    let sig_vec = URL_SAFE_NO_PAD
        .decode(parts[4])
        .map_err(|e| format!("decode server sig: {e}"))?;
    if s_epk_vec.len() != 32
        || s_nonce_vec.len() != 16
        || server_pk_vec.len() != 32
        || sig_vec.len() != 64
    {
        return Err("invalid field lengths in X-Locaility-Lan-Accept".to_string());
    }
    let mut s_epk = [0u8; 32];
    s_epk.copy_from_slice(&s_epk_vec);
    let mut s_nonce = [0u8; 16];
    s_nonce.copy_from_slice(&s_nonce_vec);
    let mut server_pk = [0u8; 32];
    server_pk.copy_from_slice(&server_pk_vec);

    let actual_fp = fingerprint_of_pubkey(&server_pk);
    let expected = expected_fingerprint.trim();
    if !expected.is_empty() && actual_fp != expected {
        return Err(format!(
            "coordinator fingerprint pin mismatch: expected {expected}, got {actual_fp}"
        ));
    }

    let mut transcript = Vec::with_capacity(TRANSCRIPT_DOMAIN.len() + 128);
    transcript.extend_from_slice(TRANSCRIPT_DOMAIN);
    transcript.extend_from_slice(&c_epk);
    transcript.extend_from_slice(&c_nonce);
    transcript.extend_from_slice(&s_epk);
    transcript.extend_from_slice(&s_nonce);
    transcript.extend_from_slice(&server_pk);
    let h = sha256(&transcript);
    if !NodeIdentity::verify_pubkey(&server_pk, &h, &sig_vec) {
        return Err(
            "coordinator Ed25519 proof-of-possession signature verification failed".to_string(),
        );
    }

    let shared = c_esk.diffie_hellman(&PublicKey::from(s_epk)).to_bytes();
    let k_c2s = derive_aead_subkey(&shared, &transcript, b"locaility-lan-v1-c2s");
    let k_s2c = derive_aead_subkey(&shared, &transcript, b"locaility-lan-v1-s2c");

    let req_frame = serde_json::to_vec(&json!({
        "method": method,
        "path": path,
        "body": body.cloned().unwrap_or(Value::Null),
    }))
    .map_err(|e| format!("encode request frame: {e}"))?;
    write_frame(&mut stream, &k_c2s, &counter96(1, 0), &req_frame).await?;

    let resp_payload = read_frame(&mut stream)
        .await?
        .ok_or_else(|| "unexpected EOF waiting for encrypted response frame".to_string())?;
    let split = resp_payload.len() - TAG_LEN;
    let (ciphertext, tag_bytes) = resp_payload.split_at(split);
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(tag_bytes);
    let plaintext = open(&k_s2c, &counter96(2, 0), FRAME_AAD, ciphertext, &tag)
        .map_err(|e| format!("decrypt response frame: {e}"))?;
    let parsed: Value =
        serde_json::from_slice(&plaintext).map_err(|e| format!("parse response JSON: {e}"))?;
    let resp_status = parsed.get("status").and_then(Value::as_u64).unwrap_or(500) as u16;
    let resp_body = parsed.get("body").cloned().unwrap_or(Value::Null);
    Ok((resp_status, resp_body))
}

#[allow(dead_code)]
pub async fn client_get_encrypted_json(
    addr: SocketAddr,
    expected_fingerprint: &str,
    path: &str,
) -> Result<(u16, Value), String> {
    client_request_encrypted_json(addr, expected_fingerprint, "GET", path, None).await
}
