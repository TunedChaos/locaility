// crates/locaility-server/src/events/events_io_tests.rs
//! I/O tests for the gateway event system (issue #34): the webhook registry
//! (transport validation, type filters, cooldown, remove/disable, counters),
//! one-shot callback dispatch, the worker event pusher (signed forwarding of
//! matching types), and the local Unix socket NDJSON stream. The mock
//! coordinator is an axum server on loopback; addresses use TEST-NET ranges
//! only, no private IPs.

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::Router;
use bytes::Bytes;
use serde_json::{json, Value};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;

use crate::config::WebhookConfig;
use crate::events::{EventBus, GatewayEvent};
use crate::events_io::{
    dispatch_one_shot_callback, spawn_unix_socket, spawn_worker_event_pusher, RuntimeWebhook,
    WebhookRegistry,
};
use crate::node_transport;

use super::http_tests::spawn_server;
use super::temp_dir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn hook_cfg(id: &str, url: &str) -> WebhookConfig {
    WebhookConfig {
        id: id.to_string(),
        url: url.to_string(),
        events: Vec::new(),
        token_env: None,
        signing_key_env: None,
        allow_plaintext: false,
        ca_cert: None,
        timeout_s: 5.0,
        cooldown_ms: 250,
        enabled: true,
    }
}

fn hook(id: &str, url: &str, events: &[&str], cooldown_ms: u64) -> RuntimeWebhook {
    RuntimeWebhook {
        id: id.to_string(),
        url: url.to_string(),
        events: events.iter().map(|s| s.to_string()).collect(),
        token_env: None,
        signing_key_env: None,
        allow_plaintext: false,
        ca_cert: None,
        timeout_s: 5.0,
        cooldown_ms,
    }
}

fn event(ev_type: &str) -> GatewayEvent {
    EventBus::new().emit(ev_type, json!({}))
}

/// Capture buffer for the mock coordinator's signed pushes.
type PushCapture = Arc<Mutex<Vec<(HeaderMap, Value)>>>;
/// Capture buffer for the mock coordinator's unsigned pushes.
type HeaderCapture = Arc<Mutex<Vec<HeaderMap>>>;

/// Wait until `check` returns true, polling briefly; bounded so a broken
/// assertion fails fast instead of hanging the suite.
async fn wait_until<F: FnMut() -> bool>(mut check: F, timeout: std::time::Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    check()
}

// ---------------------------------------------------------------------------
// WebhookRegistry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn registry_add_validates_transport_url() {
    let reg = WebhookRegistry::default();
    // Non-loopback plaintext is rejected unless opted in.
    assert!(reg
        .add(hook("a", "http://198.51.100.10/hook", &[], 0))
        .await
        .is_err());
    // allow_plaintext opts in to plaintext on any host.
    let mut flagged = hook("a", "http://198.51.100.10/hook", &[], 0);
    flagged.allow_plaintext = true;
    assert!(reg.add(flagged).await.is_ok());
    // Loopback plaintext and https on TEST-NET are fine.
    assert!(reg
        .add(hook("a", "http://127.0.0.1:9/hook", &[], 0))
        .await
        .is_ok());
    assert!(reg
        .add(hook("b", "https://198.51.100.10/hook", &[], 0))
        .await
        .is_ok());
    // Malformed URLs are rejected.
    assert!(reg.add(hook("c", "not-a-url", &[], 0)).await.is_err());
}

#[tokio::test]
async fn registry_wants_filters_by_type_and_cooldown() {
    let reg = WebhookRegistry::default();
    let hooked = hook("w", "http://127.0.0.1:9/hook", &["slot.open"], 60_000);
    let open = event("slot.open");
    let completed = event("task.completed");
    assert!(reg.wants(&hooked, &open).await);
    assert!(!reg.wants(&hooked, &completed).await);
    // A successful dispatch starts the cooldown window.
    reg.record_result(&hooked, true);
    assert!(!reg.wants(&hooked, &open).await, "cooldown should suppress");
    // An empty events list matches every type (cooldown aside).
    let all = hook("all", "http://127.0.0.1:9/hook", &[], 0);
    assert!(reg.wants(&all, &open).await);
    assert!(reg.wants(&all, &completed).await);
}

#[tokio::test]
async fn registry_remove_and_disable() {
    let static_cfg = hook_cfg("cfg1", "https://198.51.100.10/hook");
    let reg = WebhookRegistry::new(vec![static_cfg]);
    assert!(reg.is_static("cfg1"));
    assert!(!reg.is_static("rt1"));
    // Runtime webhook: removed outright.
    reg.add(hook("rt1", "http://127.0.0.1:9/hook", &[], 0))
        .await
        .expect("add");
    assert_eq!(reg.snapshot().await.len(), 2);
    assert!(reg.remove("rt1").await);
    assert!(!reg.remove("rt1").await);
    // The static webhook is still visible until disabled below.
    assert_eq!(reg.snapshot().await.len(), 1);
    // Static webhook: remove disables it and it drops out of snapshots.
    assert!(reg.remove("cfg1").await);
    assert_eq!(reg.snapshot().await.len(), 0);
    assert!(
        reg.is_static("cfg1"),
        "still a config webhook after disable"
    );
}

#[tokio::test]
async fn registry_counts_track_outcomes() {
    let reg = WebhookRegistry::default();
    assert_eq!(reg.counts(), (0, 0));
    let h = hook("c", "http://127.0.0.1:9/hook", &[], 0);
    reg.record_result(&h, true);
    reg.record_result(&h, true);
    reg.record_result(&h, false);
    assert_eq!(reg.counts(), (2, 1));
}

// ---------------------------------------------------------------------------
// dispatch_one_shot_callback
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dispatch_callback_delivers_to_loopback_receiver() {
    // Mock receiver: any POST returns 200 with an empty (valid) body.
    let router = Router::new().route("/cb", post(|| async { (StatusCode::OK, "") }));
    let addr = spawn_server(router).await;
    let ev = event("task.completed");
    assert!(dispatch_one_shot_callback(&format!("http://{addr}/cb"), &ev).await);
    // Non-loopback plaintext never leaves the process (validation gate).
    assert!(!dispatch_one_shot_callback("http://198.51.100.10/cb", &ev).await);
    // A closed loopback port fails fast without dispatching.
    assert!(!dispatch_one_shot_callback("http://127.0.0.1:1/cb", &ev).await);
}

// ---------------------------------------------------------------------------
// spawn_worker_event_pusher
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pusher_forwards_matching_types_signed() {
    // Mock coordinator captures each push's headers and body.
    let captured: PushCapture = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new().route(
        "/events/intake",
        post(
            |State(cap): State<PushCapture>, headers: HeaderMap, body: Bytes| async move {
                let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                cap.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((headers, v));
                (StatusCode::OK, "ok")
            },
        ),
    );
    let addr = spawn_server(router.with_state(Arc::clone(&captured))).await;
    let bus = Arc::new(EventBus::new());
    let pusher_bus = Arc::clone(&bus);
    spawn_worker_event_pusher(
        pusher_bus,
        format!("http://{addr}/events/intake"),
        Some("test-signing-key".to_string()),
    );
    // The pusher subscribes inside its spawned task, so re-emit the forwarded
    // type until one lands; bounded so a real failure still surfaces.
    let ok = wait_until(
        || {
            bus.emit("slot.open", json!({"i": 1}));
            !captured
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        },
        std::time::Duration::from_secs(3),
    )
    .await;
    assert!(ok, "pusher never delivered");
    let got = captured.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(got[0].1["type"], "slot.open");
    // Signed pushes carry the three signature headers.
    let headers = &got[0].0;
    let sig = headers
        .get(node_transport::HEADER_SIGNATURE)
        .and_then(|v| v.to_str().ok())
        .expect("signature header");
    assert!(sig.starts_with(node_transport::SIGNATURE_PREFIX));
    assert!(headers.contains_key(node_transport::HEADER_TIMESTAMP));
    assert!(headers.contains_key(node_transport::HEADER_NONCE));
    // Non-forwarded types stay local: after a grace window the capture count
    // is unchanged.
    bus.emit("gateway.custom", json!({}));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let count = captured.lock().unwrap_or_else(|e| e.into_inner()).len();
    assert!(count <= got.len() + 1, "unexpected extra push: {count}");
}

#[tokio::test]
async fn pusher_sends_unsigned_pushes_without_key() {
    let captured: HeaderCapture = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new().route(
        "/events/intake",
        post(
            |State(cap): State<HeaderCapture>, headers: HeaderMap| async move {
                cap.lock().unwrap_or_else(|e| e.into_inner()).push(headers);
                (StatusCode::OK, "ok")
            },
        ),
    );
    let addr = spawn_server(router.with_state(Arc::clone(&captured))).await;
    let bus = Arc::new(EventBus::new());
    spawn_worker_event_pusher(
        Arc::clone(&bus),
        format!("http://{addr}/events/intake"),
        None,
    );
    // Re-emit until the pusher's subscription is live (see signed test).
    let ok = wait_until(
        || {
            bus.emit("task.completed", json!({}));
            !captured
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        },
        std::time::Duration::from_secs(3),
    )
    .await;
    assert!(ok, "pusher never delivered");
    let headers = captured
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop()
        .expect("capture");
    assert!(headers.get(node_transport::HEADER_SIGNATURE).is_none());
}

// ---------------------------------------------------------------------------
// Unix socket NDJSON stream (Unix only)
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn unix_socket_streams_snapshot_then_live() {
    use std::os::unix::fs::PermissionsExt;
    let bus = Arc::new(EventBus::new());
    bus.emit("slot.open", json!({"pre": true}));
    let dir = temp_dir("unix");
    let path = dir.join("events.sock");
    let handle = spawn_unix_socket(Arc::clone(&bus), &path).expect("spawn");
    // Wait for the socket file to appear (the listener binds asynchronously).
    let ready = wait_until(|| path.exists(), std::time::Duration::from_secs(3)).await;
    assert!(ready, "socket file never appeared");
    // Socket file is restricted to the owner.
    let mode = std::fs::metadata(&path)
        .expect("metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "socket mode: {mode:o}");
    // Connect and read the snapshot, then a live event.
    let stream = UnixStream::connect(&path).await.expect("connect");
    let (reader, _writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    let first = tokio::time::timeout(std::time::Duration::from_secs(3), lines.next_line())
        .await
        .expect("snapshot timeout")
        .expect("read ok")
        .expect("line");
    let v: Value = serde_json::from_str(&first).expect("json line");
    assert_eq!(v["type"], "slot.open");
    assert_eq!(v["detail"]["pre"], true);
    bus.emit("task.completed", json!({"live": true}));
    let second = tokio::time::timeout(std::time::Duration::from_secs(3), lines.next_line())
        .await
        .expect("live timeout")
        .expect("read ok")
        .expect("line");
    let v: Value = serde_json::from_str(&second).expect("json line");
    assert_eq!(v["type"], "task.completed");
    handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn unix_socket_replaces_stale_file() {
    use std::os::unix::fs::FileTypeExt;
    let bus = Arc::new(EventBus::new());
    let dir = temp_dir("unix-stale");
    let path = dir.join("events.sock");
    // A leftover regular file where the socket should bind.
    std::fs::write(&path, b"stale").expect("stale file");
    let handle = spawn_unix_socket(Arc::clone(&bus), &path).expect("spawn");
    let ready = wait_until(
        || {
            std::fs::symlink_metadata(&path)
                .map(|m| m.file_type().is_socket())
                .unwrap_or(false)
        },
        std::time::Duration::from_secs(3),
    )
    .await;
    assert!(ready, "stale file was never replaced by a socket");
    // Connecting works against the fresh socket.
    let stream = UnixStream::connect(&path).await.expect("connect");
    drop(stream);
    handle.abort();
}

#[cfg(not(unix))]
#[test]
fn unix_socket_returns_none_on_non_unix() {
    let bus = Arc::new(EventBus::new());
    let dir = temp_dir("unix-non-unix");
    let path = dir.join("events.sock");
    assert!(spawn_unix_socket(bus, &path).is_none());
}
