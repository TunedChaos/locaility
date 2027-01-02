// gateway/src/events/events_http_tests.rs
//! HTTP-level tests for the gateway event system (issue #34): the node-side
//! /events, /events/ws and /events/wait endpoints over real loopback servers,
//! and the admin webhook/event-intake handlers called directly. No tower or
//! ServiceExt dependency: requests are raw HTTP/1.1 over TcpListener, and SSE
//! bodies are read until the expected frame arrives. Addresses use the
//! TEST-NET ranges only; no private IPs.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::events::EventBus;
use crate::events_admin::{node_events_intake, webhook_add, webhook_remove, webhooks_list};
use crate::events_node::{node_events_sse, node_events_wait, node_events_ws};
use crate::kit::test_env::{lock_env, EnvGuard};
use crate::node::{self, NodeState};

use super::app_state;

// ---------------------------------------------------------------------------
// Helpers (shared with events_io_tests via pub(crate))
// ---------------------------------------------------------------------------

/// Serve `router` on a loopback TcpListener in the background; returns its
/// address.
pub(crate) async fn spawn_server(router: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    addr
}

/// One raw HTTP/1.1 request over a fresh connection; returns
/// `(status, body)`. Only for responses that terminate (JSON); SSE streams
/// need `sse_get` instead.
pub(crate) async fn raw_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &[u8],
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write");
    if !body.is_empty() {
        stream.write_all(body).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read");
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, rest.to_string())
}

/// Send a GET and read only until the response head terminates (enough for
/// the 101 upgrade verdict; the upgraded stream stays open).
pub(crate) async fn raw_head(addr: SocketAddr, path: &str, extra: &[(&str, &str)]) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n");
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write");
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    for _ in 0..20 {
        match tokio::time::timeout(Duration::from_millis(150), stream.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) => break,
            Ok(Ok(n)) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

/// SSE GET: read until `needle` appears in the accumulated bytes (or the
/// attempts run out). The replay portion of the stream arrives immediately.
pub(crate) async fn sse_get(
    addr: SocketAddr,
    path: &str,
    extra: &[(&str, &str)],
    needle: &str,
) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write");
    let mut buf = String::new();
    let mut tmp = [0u8; 8192];
    for _ in 0..15 {
        match tokio::time::timeout(Duration::from_millis(200), stream.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) => break,
            Ok(Ok(n)) => {
                buf.push_str(&String::from_utf8_lossy(&tmp[..n]));
                if buf.contains(needle) {
                    break;
                }
            }
            Err(_) => continue,
        }
    }
    buf
}

/// Consume an axum Response body as JSON (direct handler-call tests).
pub(crate) async fn json_body(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body bytes");
    serde_json::from_slice(&bytes).expect("json body")
}

/// The node event router under test, with the three event routes.
fn node_router(state: NodeState) -> Router {
    Router::new()
        .route("/events", get(node_events_sse))
        .route("/events/ws", get(node_events_ws))
        .route("/events/wait", get(node_events_wait))
        .with_state(state)
}

/// WebSocket upgrade handshake headers (a valid base64 key of the right
/// shape; the server only needs them to accept the upgrade).
fn ws_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("upgrade", "websocket"),
        ("connection", "Upgrade"),
        ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ("sec-websocket-version", "13"),
    ]
}

// ---------------------------------------------------------------------------
// Node /events (SSE)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_sse_rejects_without_token() {
    let bus = Arc::new(EventBus::new());
    let state = node::test_state(Arc::clone(&bus), Some("tok"), Some("gpu-a"));
    let addr = spawn_server(node_router(state)).await;
    let (status, body) = raw_request(addr, "GET", "/events", &[], &[]).await;
    assert_eq!(status, 401);
    assert!(body.contains("unauthorized"), "body: {body}");
}

#[tokio::test]
async fn node_sse_replays_ring_with_filter_and_last_event_id() {
    let bus = Arc::new(EventBus::new());
    bus.emit("slot.open", json!({"i": 1}));
    bus.emit("task.completed", json!({"i": 2}));
    let state = node::test_state(Arc::clone(&bus), Some("tok"), Some("gpu-a"));
    let addr = spawn_server(node_router(state)).await;
    let auth = [("authorization", "Bearer tok")];
    // Type filter narrows the replay to slot events.
    let body = sse_get(addr, "/events?types=slot.*", &auth, "event: slot.open").await;
    assert!(body.contains("event: slot.open"), "body: {body}");
    assert!(body.contains("id: 1"), "body: {body}");
    assert!(!body.contains("task.completed"), "body: {body}");
    // Last-Event-ID resumes after the given seq: only seq 2 replays.
    let mut extra = auth.to_vec();
    extra.push(("last-event-id", "1"));
    let body = sse_get(addr, "/events", &extra, "event: task.completed").await;
    assert!(body.contains("event: task.completed"), "body: {body}");
    assert!(!body.contains("id: 1\n"), "body: {body}");
}

// ---------------------------------------------------------------------------
// Node /events/wait
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_wait_resolves_from_ring_immediately() {
    let bus = Arc::new(EventBus::new());
    bus.emit("slot.open", json!({}));
    let state = node::test_state(Arc::clone(&bus), Some("tok"), None);
    let addr = spawn_server(node_router(state)).await;
    let (status, body) = raw_request(
        addr,
        "GET",
        "/events/wait?types=slot.open&timeout_s=1",
        &[("authorization", "Bearer tok")],
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["matched"], true);
    assert_eq!(v["immediate"], true);
    assert_eq!(v["event"]["type"], "slot.open");
    assert_eq!(v["event"]["seq"], 1);
}

#[tokio::test]
async fn node_wait_times_out_with_timeout_flag() {
    let bus = Arc::new(EventBus::new());
    let state = node::test_state(Arc::clone(&bus), Some("tok"), None);
    let addr = spawn_server(node_router(state)).await;
    let (status, body) = raw_request(
        addr,
        "GET",
        "/events/wait?types=task.completed&timeout_s=0.2",
        &[("authorization", "Bearer tok")],
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(v["matched"], false);
    assert_eq!(v["timeout"], true);
}

#[tokio::test]
async fn node_wait_rejects_without_token() {
    let bus = Arc::new(EventBus::new());
    let state = node::test_state(Arc::clone(&bus), Some("tok"), None);
    let addr = spawn_server(node_router(state)).await;
    let (status, _) = raw_request(addr, "GET", "/events/wait?timeout_s=0.1", &[], &[]).await;
    assert_eq!(status, 401);
}

// ---------------------------------------------------------------------------
// Node /events/ws (upgrade handshake only; no tungstenite dependency)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_ws_upgrade_rejects_bad_token() {
    let bus = Arc::new(EventBus::new());
    let state = node::test_state(Arc::clone(&bus), Some("tok"), None);
    let addr = spawn_server(node_router(state)).await;
    let mut extra = ws_headers();
    extra.push(("authorization", "Bearer wrong"));
    let head = raw_head(addr, "/events/ws", &extra).await;
    assert!(head.starts_with("HTTP/1.1 401"), "head: {head}");
}

#[tokio::test]
async fn node_ws_upgrade_accepts_valid_token() {
    let bus = Arc::new(EventBus::new());
    let state = node::test_state(Arc::clone(&bus), Some("tok"), None);
    let addr = spawn_server(node_router(state)).await;
    let mut extra = ws_headers();
    extra.push(("authorization", "Bearer tok"));
    let head = raw_head(addr, "/events/ws", &extra).await;
    assert!(head.starts_with("HTTP/1.1 101"), "head: {head}");
}

// ---------------------------------------------------------------------------
// Admin webhook CRUD (direct handler calls; default config needs no auth)
// ---------------------------------------------------------------------------

fn bytes_body(v: &Value) -> Bytes {
    Bytes::from(serde_json::to_vec(v).expect("serialize"))
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // env lock must span the handler awaits
async fn webhooks_list_add_and_remove_roundtrip() {
    let _lock = lock_env();
    let _guard = EnvGuard::remove("LOCAILITY_ADMIN_TOKEN");
    let state = app_state();
    let v = json_body(webhooks_list(State(state.clone()), HeaderMap::new()).await).await;
    assert_eq!(v["webhooks"].as_array().expect("array").len(), 0);
    assert_eq!(v["delivered"], 0);
    // Add a runtime webhook on loopback plaintext (allowed).
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(
            &json!({"id": "rt1", "url": "http://127.0.0.1:9/hook", "events": ["slot.open"]}),
        ),
    )
    .await;
    assert_eq!(resp.status(), 201);
    let v = json_body(resp).await;
    assert_eq!(v["added"], "rt1");
    assert_eq!(v["webhook"]["id"], "rt1");
    let v = json_body(webhooks_list(State(state.clone()), HeaderMap::new()).await).await;
    assert_eq!(v["webhooks"].as_array().expect("array").len(), 1);
    assert_eq!(v["webhooks"][0]["id"], "rt1");
    // Remove it, then removing again is a 404.
    let resp = webhook_remove(
        State(state.clone()),
        HeaderMap::new(),
        axum::extract::Path("rt1".to_string()),
    )
    .await;
    assert_eq!(resp.status(), 200);
    let resp = webhook_remove(
        State(state.clone()),
        HeaderMap::new(),
        axum::extract::Path("rt1".to_string()),
    )
    .await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // env lock must span the handler awaits
async fn webhook_add_validates_url_and_required_fields() {
    let _lock = lock_env();
    let _guard = EnvGuard::remove("LOCAILITY_ADMIN_TOKEN");
    let state = app_state();
    // Issue #53: runtime webhook hosts must be loopback or listed in
    // gateway.webhook_allowed_hosts.
    state
        .config
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .webhook_allowed_hosts = vec!["198.51.100.10".to_string()];
    // Non-loopback plaintext is rejected without the opt-in flag.
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(&json!({"id": "x", "url": "http://198.51.100.10/hook"})),
    )
    .await;
    assert_eq!(resp.status(), 400);
    // allow_plaintext opts in to plaintext on any allowed host.
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(
            &json!({"id": "x", "url": "http://198.51.100.10/hook", "allow_plaintext": true}),
        ),
    )
    .await;
    assert_eq!(resp.status(), 201);
    // https on the allowlisted TEST-NET host is fine.
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(&json!({"id": "x", "url": "https://198.51.100.10/hook"})),
    )
    .await;
    assert_eq!(resp.status(), 201);
    // Issue #53: a non-loopback host outside the allowlist is rejected.
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(&json!({"id": "x", "url": "https://203.0.113.9/hook"})),
    )
    .await;
    assert_eq!(resp.status(), 400);
    // Issue #53: runtime env vars must be namespaced under LOCAILITY_WEBHOOK_.
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(&json!({
            "id": "x", "url": "http://127.0.0.1:9/hook", "token_env": "SOME_OTHER_VAR"
        })),
    )
    .await;
    assert_eq!(resp.status(), 400);
    // Issue #53: runtime hooks cannot set ca_cert.
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(&json!({
            "id": "x", "url": "http://127.0.0.1:9/hook", "ca_cert": "/tmp/ca.pem"
        })),
    )
    .await;
    assert_eq!(resp.status(), 400);
    // Missing id or url is a 400.
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(&json!({"url": "https://a.test/h"})),
    )
    .await;
    assert_eq!(resp.status(), 400);
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(&json!({"id": "y"})),
    )
    .await;
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // env lock must span the handler awaits
async fn webhook_admin_endpoints_require_token_when_env_set() {
    let _lock = lock_env();
    let _guard = EnvGuard::set("LOCAILITY_ADMIN_TOKEN", "secret-token");
    let state = app_state();
    // Issue #53: allowlist the test host so the authorized path reaches the
    // registry instead of the URL allowlist check.
    state
        .config
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .webhook_allowed_hosts = vec!["198.51.100.10".to_string()];
    // No header: 401.
    let resp = webhook_add(
        State(state.clone()),
        HeaderMap::new(),
        bytes_body(&json!({"id": "z", "url": "https://198.51.100.10/hook"})),
    )
    .await;
    assert_eq!(resp.status(), 401);
    // With the bearer header: allowed.
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        "Bearer secret-token".parse().expect("header"),
    );
    let resp = webhook_add(
        State(state.clone()),
        headers,
        bytes_body(&json!({"id": "z", "url": "https://198.51.100.10/hook"})),
    )
    .await;
    assert_eq!(resp.status(), 201);
}

// ---------------------------------------------------------------------------
// POST /admin/nodes/events (worker-to-coordinator intake)
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::await_holding_lock)] // env lock must span the handler awaits
async fn node_events_intake_reemits_with_fresh_seq() {
    let _lock = lock_env();
    let _guard = EnvGuard::remove("LOCAILITY_ADMIN_TOKEN");
    let state = app_state();
    let uri = Uri::from_static("/admin/nodes/events");
    let body =
        bytes_body(&json!({"node": "w1", "type": "slot.open", "slot": "s1", "detail": {"k": "v"}}));
    let resp = node_events_intake(State(state.clone()), HeaderMap::new(), uri.clone(), body).await;
    assert_eq!(resp.status(), 200);
    let v = json_body(resp).await;
    assert_eq!(v["accepted"], true);
    assert_eq!(v["seq"], 1);
    assert_eq!(v["type"], "slot.open");
    // The event landed on the bus with its context fields.
    let ring = state
        .events
        .replay_since(0, &crate::events::EventFilter::default());
    assert_eq!(ring.len(), 1);
    assert_eq!(ring[0].slot.as_deref(), Some("s1"));
    assert_eq!(ring[0].node.as_deref(), Some("w1"));
    assert_eq!(ring[0].detail["k"], "v");
    // A second push gets the next seq.
    let body = bytes_body(&json!({"node": "w1", "type": "task.completed", "task_id": "t9"}));
    let resp = node_events_intake(State(state.clone()), HeaderMap::new(), uri.clone(), body).await;
    assert_eq!(resp.status(), 200);
    let v = json_body(resp).await;
    assert_eq!(v["seq"], 2);
    // node.draining marks the node down and emits node.down; node.ready marks it up.
    let body = bytes_body(&json!({"node": "w1", "type": "node.draining", "reason": "bye"}));
    let resp = node_events_intake(State(state.clone()), HeaderMap::new(), uri.clone(), body).await;
    assert_eq!(resp.status(), 200);
    assert!(state.node_health.is_node_down("w1"));
    let body =
        bytes_body(&json!({"node": "w1", "type": "node.ready", "detail": {"version": "0.9.5"}}));
    let resp = node_events_intake(State(state.clone()), HeaderMap::new(), uri.clone(), body).await;
    assert_eq!(resp.status(), 200);
    assert!(!state.node_health.is_node_down("w1"));
    let snap = state.node_health.snapshot(&[]);
    let w1 = snap.iter().find(|e| e["name"] == "w1").unwrap();
    assert_eq!(w1["version"], json!("0.9.5"));
    // A legacy node.ready omitting version preserves the previously known version.
    let body = bytes_body(&json!({"node": "w1", "type": "node.ready"}));
    let resp = node_events_intake(State(state.clone()), HeaderMap::new(), uri, body).await;
    assert_eq!(resp.status(), 200);
    let snap = state.node_health.snapshot(&[]);
    let w1 = snap.iter().find(|e| e["name"] == "w1").unwrap();
    assert_eq!(w1["version"], json!("0.9.5"));
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // env lock must span the handler awaits
async fn node_events_intake_validates_fields_and_type() {
    let _lock = lock_env();
    let _guard = EnvGuard::remove("LOCAILITY_ADMIN_TOKEN");
    let state = app_state();
    let uri = Uri::from_static("/admin/nodes/events");
    let resp = node_events_intake(
        State(state.clone()),
        HeaderMap::new(),
        uri.clone(),
        bytes_body(&json!({"node": "w1"})),
    )
    .await;
    assert_eq!(resp.status(), 400);
    let resp = node_events_intake(
        State(state.clone()),
        HeaderMap::new(),
        uri.clone(),
        bytes_body(&json!({"type": "node.ready"})),
    )
    .await;
    assert_eq!(resp.status(), 400);
    let resp = node_events_intake(
        State(state.clone()),
        HeaderMap::new(),
        uri,
        bytes_body(&json!({"node": "w1", "type": "bogus.type"})),
    )
    .await;
    assert_eq!(resp.status(), 400);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // env lock must span the handler awaits
async fn node_events_intake_rejects_unauthorized_push() {
    let _lock = lock_env();
    let _guard = EnvGuard::set("LOCAILITY_ADMIN_TOKEN", "secret-token");
    let state = app_state();
    let uri = Uri::from_static("/admin/nodes/events");
    // Admin token set but not presented, and no signature headers: 401.
    let body = bytes_body(&json!({"type": "slot.open"}));
    let resp = node_events_intake(State(state.clone()), HeaderMap::new(), uri, body).await;
    assert_eq!(resp.status(), 401);
    assert_eq!(state.events.latest_seq(), 0);
}
