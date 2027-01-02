// crates/locaility-server/src/lan/transport_wire.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Inner AEAD framing, HTTP header helpers, inner LAN router dispatch, and
//! client handshake + key-pin verification for `locaility-lan-v1`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Method, Request};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use http_body_util::BodyExt;
use hyper::service::Service;
use hyper_util::service::TowerToHyperService;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::lan::identity::{derive_aead_subkey, fingerprint_of_pubkey, NodeIdentity};
use crate::lan::UPGRADE_LAN_PROTOCOL;
use crate::node_transport::{hex_encode, sha256};
use crate::rpc_tunnel::chacha20poly1305::{open, seal, COUNTER_96_LEN, TAG_LEN};

use super::{FRAME_AAD, MAX_FRAME_BYTES, MAX_HEADER_BYTES, TRANSCRIPT_DOMAIN};

pub const ERR_PRE_ACCEPT: &str = "ERR_PRE_ACCEPT:";
pub const ERR_KEY_CHANGED: &str = "ERR_KEY_CHANGED:";
pub const ERR_POST_SEND: &str = "ERR_POST_SEND:";

#[derive(Debug, Clone)]
pub struct EncryptedRequestOutcome {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
    pub raw_bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct LanIdentityProbe {
    pub id: String,
    pub fingerprint: String,
    pub version: String,
    pub protocol_version: String,
    pub role: String,
    pub rtt_ms: u64,
    pub challenge_verified: bool,
}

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

pub(super) async fn read_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<Option<Vec<u8>>, String> {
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

pub(super) async fn write_frame<S: AsyncWrite + Unpin>(
    stream: &mut S,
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

fn is_safe_forwarded_header(key_lower: &str) -> bool {
    if key_lower == "x-locaility-internal-peer-ip" {
        return false;
    }
    key_lower.starts_with("x-locaility-")
        || matches!(
            key_lower,
            "accept" | "authorization" | "content-type" | "idempotency-key" | "anthropic-version"
        )
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn inner_dispatch(
    identity: &NodeIdentity,
    peer_ip: Option<std::net::IpAddr>,
    method: &str,
    path: &str,
    req_headers: Option<&Value>,
    body: Option<&Value>,
    raw_body_b64: Option<&str>,
    router: Option<axum::Router>,
) -> (u16, BTreeMap<String, String>, Value, Option<String>) {
    let mut resp_hdrs = BTreeMap::new();
    let clean_path = path.split('?').next().unwrap_or(path);
    if clean_path == "/admin"
        || clean_path.starts_with("/admin/")
        || clean_path == "/dashboard"
        || clean_path.starts_with("/dashboard/")
    {
        return (
            403,
            resp_hdrs,
            json!({
                "error": {
                    "code": "lan_admin_forbidden",
                    "message": "admin and dashboard routes are not exposed on the LAN listener",
                    "type": "gateway"
                }
            }),
            None,
        );
    }
    if method.eq_ignore_ascii_case("GET") && clean_path == "/lan/identity" {
        return (
            200,
            resp_hdrs,
            json!({
                "status": "ok",
                "role": identity.role_str(),
                "id": identity.id(),
                "fingerprint": identity.fingerprint(),
                "public_key_b64": identity.public_key_b64(),
                "version": crate::kit::VERSION,
                "protocol_version": "1",
                "transport": "lan-aead-v1",
            }),
            None,
        );
    }
    if let Some(app) = router {
        let parsed_method = Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET);
        let payload = if let Some(b64) = raw_body_b64 {
            URL_SAFE_NO_PAD.decode(b64).unwrap_or_default()
        } else {
            body.filter(|v| !v.is_null())
                .and_then(|v| serde_json::to_vec(v).ok())
                .unwrap_or_default()
        };
        let mut builder = Request::builder()
            .method(parsed_method)
            .uri(path)
            .header("Host", "127.0.0.1");
        if let Some(ip) = peer_ip {
            if let Ok(hv) = HeaderValue::from_str(&ip.to_string()) {
                builder = builder.header("x-locaility-internal-peer-ip", hv);
            }
        }
        let mut has_ct = false;
        if let Some(obj) = req_headers.and_then(Value::as_object) {
            for (k, v) in obj {
                let lower = k.trim().to_ascii_lowercase();
                if !is_safe_forwarded_header(&lower) {
                    continue;
                }
                if lower == "content-type" {
                    has_ct = true;
                }
                if let (Ok(hn), Some(hv_str)) =
                    (HeaderName::from_bytes(lower.as_bytes()), v.as_str())
                {
                    if let Ok(hv) = HeaderValue::from_str(hv_str) {
                        builder = builder.header(hn, hv);
                    }
                }
            }
        }
        if !payload.is_empty() && !has_ct {
            builder = builder.header("Content-Type", "application/json");
        }
        if let Ok(req) = builder.body(Body::from(payload)) {
            let svc = TowerToHyperService::new(app);
            let Ok(resp) = svc.call(req).await;
            let code = resp.status().as_u16();
            for (hk, hv) in resp.headers() {
                if let Ok(vs) = hv.to_str() {
                    resp_hdrs.insert(hk.as_str().to_ascii_lowercase(), vs.to_string());
                }
            }
            let raw = resp
                .into_body()
                .collect()
                .await
                .map(|c| c.to_bytes())
                .unwrap_or_default();
            if let Ok(val) = serde_json::from_slice::<Value>(&raw) {
                return (code, resp_hdrs, val, None);
            }
            let b64 = URL_SAFE_NO_PAD.encode(&raw);
            let val = json!({ "raw": String::from_utf8_lossy(&raw) });
            return (code, resp_hdrs, val, Some(b64));
        }
    }
    if method.eq_ignore_ascii_case("GET") && clean_path == "/health" {
        return (
            200,
            resp_hdrs,
            json!({
                "status": "ok",
                "version": crate::kit::VERSION,
                "role": "coordinator",
                "id": identity.id(),
            }),
            None,
        );
    }
    (
        404,
        resp_hdrs,
        json!({
            "error": {
                "code": "not_found",
                "message": "route not found on LAN listener",
                "type": "gateway"
            }
        }),
        None,
    )
}

/// Probe `GET /lan/identity` with a fresh 16-byte CSPRNG challenge nonce and
/// verify Ed25519 proof-of-possession without sending any secrets or prompts.
pub async fn probe_lan_identity(
    addr: SocketAddr,
    timeout_s: f64,
) -> Result<LanIdentityProbe, String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| format!("getrandom challenge: {e}"))?;
    let challenge = hex_encode(&nonce);
    let dur = Duration::from_secs_f64(timeout_s.max(0.2));
    let started = Instant::now();

    let mut stream = tokio::time::timeout(dur, TcpStream::connect(addr))
        .await
        .map_err(|_| format!("connect {addr} timed out"))?
        .map_err(|e| format!("connect {addr}: {e}"))?;
    let req = format!(
        "GET /lan/identity HTTP/1.1\r\nHost: {addr}\r\nX-Locaility-Challenge: {challenge}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("write identity probe: {e}"))?;
    let mut raw = Vec::new();
    tokio::time::timeout(dur, stream.read_to_end(&mut raw))
        .await
        .map_err(|_| "read identity probe timed out".to_string())?
        .map_err(|e| format!("read identity probe: {e}"))?;
    let rtt_ms = started.elapsed().as_millis() as u64;

    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed /lan/identity HTTP response".to_string())?;
    let (code, _) = parse_response(&raw[..split + 4])
        .ok_or_else(|| "malformed /lan/identity status line".to_string())?;
    if code != 200 {
        return Err(format!("/lan/identity returned HTTP {code}"));
    }
    let body: Value = serde_json::from_slice(&raw[split + 4..])
        .map_err(|e| format!("parse /lan/identity JSON: {e}"))?;

    let pk_b64 = body
        .get("public_key_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| "/lan/identity missing public_key_b64".to_string())?;
    let pk_vec = URL_SAFE_NO_PAD
        .decode(pk_b64)
        .map_err(|e| format!("decode public_key_b64: {e}"))?;
    if pk_vec.len() != 32 {
        return Err("invalid Ed25519 public key length".to_string());
    }
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&pk_vec);
    let computed_fp = fingerprint_of_pubkey(&pk);
    let declared_fp = body
        .get("fingerprint")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !declared_fp.is_empty() && declared_fp != computed_fp {
        return Err("declared fingerprint does not match public key".to_string());
    }
    let sig_ok = body
        .get("challenge_signature_b64")
        .and_then(Value::as_str)
        .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
        .is_some_and(|sig| {
            let msg = format!("locaility-lan-id-v1:{challenge}");
            NodeIdentity::verify_pubkey(&pk, msg.as_bytes(), &sig)
        });

    Ok(LanIdentityProbe {
        id: crate::lan::identity::id_of_pubkey(&pk),
        fingerprint: computed_fp,
        version: body
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        protocol_version: body
            .get("protocol_version")
            .and_then(Value::as_str)
            .unwrap_or("1")
            .to_string(),
        role: body
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("coordinator")
            .to_string(),
        rtt_ms,
        challenge_verified: sig_ok,
    })
}

pub async fn client_request_encrypted_ex(
    addr: SocketAddr,
    expected_fingerprint: &str,
    method: &str,
    path: &str,
    extra_headers: &[(&str, String)],
    body: Option<&Value>,
) -> Result<EncryptedRequestOutcome, String> {
    client_request_encrypted_raw(
        addr,
        expected_fingerprint,
        method,
        path,
        extra_headers,
        body,
        None,
    )
    .await
}

pub async fn client_request_encrypted_raw(
    addr: SocketAddr,
    expected_fingerprint: &str,
    method: &str,
    path: &str,
    extra_headers: &[(&str, String)],
    body: Option<&Value>,
    raw_body: Option<&[u8]>,
) -> Result<EncryptedRequestOutcome, String> {
    let mut stream = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("{ERR_PRE_ACCEPT} connect {addr}: {e}"))?;

    let mut c_esk_bytes = [0u8; 32];
    let mut c_nonce = [0u8; 16];
    getrandom::fill(&mut c_esk_bytes)
        .map_err(|e| format!("{ERR_PRE_ACCEPT} getrandom esk: {e}"))?;
    getrandom::fill(&mut c_nonce).map_err(|e| format!("{ERR_PRE_ACCEPT} getrandom nonce: {e}"))?;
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
        .map_err(|e| format!("{ERR_PRE_ACCEPT} write upgrade request: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("{ERR_PRE_ACCEPT} flush upgrade: {e}"))?;

    let resp_head = read_http_head(&mut stream)
        .await
        .map_err(|e| format!("{ERR_PRE_ACCEPT} {e}"))?;
    let (status, headers) = parse_response(&resp_head)
        .ok_or_else(|| format!("{ERR_PRE_ACCEPT} malformed upgrade response"))?;
    if status != 101 {
        return Err(format!(
            "{ERR_PRE_ACCEPT} LAN upgrade rejected with HTTP {status} (expected 101)"
        ));
    }
    let accept = header_value(&headers, "x-locaility-lan-accept")
        .ok_or_else(|| format!("{ERR_PRE_ACCEPT} missing X-Locaility-Lan-Accept header"))?;
    let parts: Vec<&str> = accept.split('.').collect();
    if parts.len() != 5 || parts[0] != "v1" {
        return Err(format!(
            "{ERR_PRE_ACCEPT} malformed X-Locaility-Lan-Accept header"
        ));
    }
    let s_epk_vec = URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|e| format!("{ERR_PRE_ACCEPT} decode server epk: {e}"))?;
    let s_nonce_vec = URL_SAFE_NO_PAD
        .decode(parts[2])
        .map_err(|e| format!("{ERR_PRE_ACCEPT} decode server nonce: {e}"))?;
    let server_pk_vec = URL_SAFE_NO_PAD
        .decode(parts[3])
        .map_err(|e| format!("{ERR_PRE_ACCEPT} decode server pubkey: {e}"))?;
    let sig_vec = URL_SAFE_NO_PAD
        .decode(parts[4])
        .map_err(|e| format!("{ERR_PRE_ACCEPT} decode server sig: {e}"))?;
    if s_epk_vec.len() != 32
        || s_nonce_vec.len() != 16
        || server_pk_vec.len() != 32
        || sig_vec.len() != 64
    {
        return Err(format!(
            "{ERR_PRE_ACCEPT} invalid field lengths in X-Locaility-Lan-Accept"
        ));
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
            "{ERR_KEY_CHANGED} coordinator_key_changed: coordinator fingerprint pin mismatch at {addr}"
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
        return Err(format!(
            "{ERR_KEY_CHANGED} coordinator Ed25519 proof-of-possession signature verification failed"
        ));
    }

    let shared = c_esk.diffie_hellman(&PublicKey::from(s_epk)).to_bytes();
    let k_c2s = derive_aead_subkey(&shared, &transcript, b"locaility-lan-v1-c2s");
    let k_s2c = derive_aead_subkey(&shared, &transcript, b"locaility-lan-v1-s2c");

    let mut hdr_obj = serde_json::Map::new();
    for (k, v) in extra_headers {
        hdr_obj.insert((*k).to_string(), Value::String(v.clone()));
    }
    let mut frame_json = json!({
        "method": method,
        "path": path,
        "headers": Value::Object(hdr_obj),
        "body": body.cloned().unwrap_or(Value::Null),
    });
    if let Some(raw) = raw_body {
        frame_json["raw_body_b64"] = Value::String(URL_SAFE_NO_PAD.encode(raw));
    }
    let req_frame = serde_json::to_vec(&frame_json)
        .map_err(|e| format!("{ERR_PRE_ACCEPT} encode request frame: {e}"))?;
    write_frame(&mut stream, &k_c2s, &counter96(1, 0), &req_frame)
        .await
        .map_err(|e| format!("{ERR_POST_SEND} {e}"))?;

    let resp_payload = read_frame(&mut stream)
        .await
        .map_err(|e| format!("{ERR_POST_SEND} {e}"))?
        .ok_or_else(|| format!("{ERR_POST_SEND} unexpected EOF waiting for encrypted response"))?;
    let split = resp_payload.len() - TAG_LEN;
    let (ciphertext, tag_bytes) = resp_payload.split_at(split);
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(tag_bytes);
    let plaintext = open(&k_s2c, &counter96(2, 0), FRAME_AAD, ciphertext, &tag)
        .map_err(|e| format!("{ERR_POST_SEND} decrypt response frame: {e}"))?;
    let parsed: Value = serde_json::from_slice(&plaintext)
        .map_err(|e| format!("{ERR_POST_SEND} parse response JSON: {e}"))?;
    let resp_status = parsed.get("status").and_then(Value::as_u64).unwrap_or(500) as u16;
    let mut resp_headers = BTreeMap::new();
    if let Some(hobj) = parsed.get("headers").and_then(Value::as_object) {
        for (hk, hv) in hobj {
            if let Some(vs) = hv.as_str() {
                resp_headers.insert(hk.to_ascii_lowercase(), vs.to_string());
            }
        }
    }
    let resp_body = parsed.get("body").cloned().unwrap_or(Value::Null);
    let raw_bytes = parsed
        .get("raw_b64")
        .and_then(Value::as_str)
        .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
        .unwrap_or_else(|| serde_json::to_vec(&resp_body).unwrap_or_default());
    Ok(EncryptedRequestOutcome {
        status: resp_status,
        headers: resp_headers,
        body: resp_body,
        raw_bytes,
    })
}

pub async fn client_request_encrypted_json(
    addr: SocketAddr,
    expected_fingerprint: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    let out =
        client_request_encrypted_ex(addr, expected_fingerprint, method, path, &[], body).await?;
    Ok((out.status, out.body))
}

#[allow(dead_code)]
pub async fn client_get_encrypted_json(
    addr: SocketAddr,
    expected_fingerprint: &str,
    path: &str,
) -> Result<(u16, Value), String> {
    client_request_encrypted_json(addr, expected_fingerprint, "GET", path, None).await
}
