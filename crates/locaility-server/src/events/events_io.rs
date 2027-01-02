// crates/locaility-server/src/events/events_io.rs
//! Event egress transports (issue #34): outbound webhook registry and
//! dispatcher, one-shot coordinator callbacks, worker event pusher, and the
//! local Unix socket NDJSON stream. All transports read from the same event
//! bus and never log secrets (tokens, keys, signatures).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::RwLock;

use crate::config::WebhookConfig;
use crate::events::{types_match, EventBus, GatewayEvent};
use crate::http_client;
use crate::node_transport;

// ---------------------------------------------------------------------------
// Webhook registry
// ---------------------------------------------------------------------------

/// Runtime webhook entries: a static config entry or one added through
/// POST /admin/webhooks. Secrets stay in env vars; only the env var names
/// are stored.
#[derive(Clone, serde::Serialize)]
pub struct RuntimeWebhook {
    pub id: String,
    pub url: String,
    pub events: Vec<String>,
    pub token_env: Option<String>,
    pub signing_key_env: Option<String>,
    pub allow_plaintext: bool,
    pub ca_cert: Option<String>,
    pub timeout_s: f64,
    pub cooldown_ms: u64,
}

impl RuntimeWebhook {
    fn from_config(cfg: &WebhookConfig) -> Self {
        Self {
            id: cfg.id.clone(),
            url: cfg.url.clone(),
            events: cfg.events.clone(),
            token_env: cfg.token_env.clone(),
            signing_key_env: cfg.signing_key_env.clone(),
            allow_plaintext: cfg.allow_plaintext,
            ca_cert: cfg.ca_cert.clone(),
            timeout_s: cfg.timeout_s,
            cooldown_ms: cfg.cooldown_ms,
        }
    }
}

/// The set of outbound webhooks. Static webhooks come from the config at
/// startup; the admin API can add and remove runtime ones. Disabled config
/// webhooks stay in the list (so they can be re-enabled) but are skipped.
#[derive(Default)]
pub struct WebhookRegistry {
    static_hooks: Vec<(WebhookConfig, RuntimeWebhook)>,
    runtime: RwLock<HashMap<String, RuntimeWebhook>>,
    disabled: RwLock<Vec<String>>,
    /// Last successful dispatch per webhook id (for cooldown).
    last_sent: Mutex<HashMap<String, Instant>>,
    delivery_count: AtomicU64,
    failure_count: AtomicU64,
}

impl WebhookRegistry {
    #[must_use]
    pub fn new(static_hooks: Vec<WebhookConfig>) -> Self {
        Self {
            static_hooks: static_hooks
                .into_iter()
                .map(|cfg| {
                    let rt = RuntimeWebhook::from_config(&cfg);
                    (cfg, rt)
                })
                .collect(),
            runtime: RwLock::new(HashMap::new()),
            disabled: RwLock::new(Vec::new()),
            last_sent: Mutex::new(HashMap::new()),
            delivery_count: AtomicU64::new(0),
            failure_count: AtomicU64::new(0),
        }
    }

    /// Every visible webhook (static enabled + runtime, minus disabled ids).
    pub async fn snapshot(&self) -> Vec<RuntimeWebhook> {
        let disabled = self.disabled.read().await;
        let runtime = self.runtime.read().await;
        let mut out: Vec<RuntimeWebhook> = self
            .static_hooks
            .iter()
            .filter(|(cfg, _)| cfg.enabled && !disabled.contains(&cfg.id))
            .map(|(_, rt)| rt.clone())
            .collect();
        for (id, rt) in runtime.iter() {
            if disabled.contains(id) {
                continue;
            }
            out.push(rt.clone());
        }
        out
    }

    /// Add or replace a runtime webhook. Returns Err when the URL fails
    /// transport validation.
    pub async fn add(&self, hook: RuntimeWebhook) -> Result<(), String> {
        node_transport::validate_node_transport_url(&hook.url, hook.allow_plaintext)?;
        self.disabled.write().await.retain(|id| id != &hook.id);
        self.runtime.write().await.insert(hook.id.clone(), hook);
        Ok(())
    }

    /// True when `id` names a webhook from the static config. The admin API
    /// rejects runtime additions that would shadow one.
    #[must_use]
    pub fn is_static(&self, id: &str) -> bool {
        self.static_hooks.iter().any(|(cfg, _)| cfg.id == id)
    }

    /// Remove a runtime webhook, or disable a static one. Returns whether
    /// anything matched.
    pub async fn remove(&self, id: &str) -> bool {
        if self.runtime.write().await.remove(id).is_some() {
            return true;
        }
        if self.static_hooks.iter().any(|(cfg, _)| cfg.id == id) {
            let mut disabled = self.disabled.write().await;
            if !disabled.iter().any(|d| d == id) {
                disabled.push(id.to_string());
            }
            return true;
        }
        false
    }

    /// True when the webhook should receive `event` (type filter plus
    /// cooldown window).
    pub async fn wants(&self, hook: &RuntimeWebhook, event: &GatewayEvent) -> bool {
        if !hook.events.is_empty() && !types_match(&hook.events, &event.event_type) {
            return false;
        }
        if hook.cooldown_ms > 0 {
            let last = self
                .last_sent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&hook.id)
                .copied();
            if let Some(last) = last {
                if last.elapsed() < Duration::from_millis(hook.cooldown_ms) {
                    return false;
                }
            }
        }
        true
    }

    /// Record a dispatch outcome for cooldown and delivery stats.
    pub fn record_result(&self, hook: &RuntimeWebhook, ok: bool) {
        if !ok {
            self.failure_count.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.delivery_count.fetch_add(1, Ordering::Relaxed);
        if hook.cooldown_ms > 0 {
            self.last_sent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(hook.id.clone(), Instant::now());
        }
    }

    /// Delivery counters for /admin/webhooks stats.
    pub fn counts(&self) -> (u64, u64) {
        (
            self.delivery_count.load(Ordering::Relaxed),
            self.failure_count.load(Ordering::Relaxed),
        )
    }
}

// ---------------------------------------------------------------------------
// Webhook dispatch
// ---------------------------------------------------------------------------

/// Build the auth headers for one webhook delivery. `token_env` adds a
/// bearer header; `signing_key_env` adds the coordinator signature headers
/// (issue #5 style, first non-empty key). Values are read from the
/// environment at send time and never logged or stored.
fn webhook_headers(hook: &RuntimeWebhook, body: &[u8]) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    if let Some(env) = hook
        .token_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(token) = std::env::var(env) {
            if !token.is_empty() {
                headers.push(("Authorization".to_string(), format!("Bearer {token}")));
            }
        }
    }
    if let Some(env) = hook
        .signing_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(keys) = std::env::var(env) {
            if let Some(key) = keys.split(',').map(str::trim).find(|k| !k.is_empty()) {
                headers.extend(node_transport::signed_request_headers(
                    "POST", &hook.url, body, key,
                ));
            }
        }
    }
    headers
}

/// Serialize an event for the wire. Serialization of a plain data struct
/// cannot fail in practice; fall back to an empty object.
fn event_bytes(event: &GatewayEvent) -> Vec<u8> {
    serde_json::to_vec(event).unwrap_or_else(|_| json!({}).to_string().into_bytes())
}

/// Send one event to one webhook. Returns Ok(true) on a 2xx response.
async fn send_webhook(hook: &RuntimeWebhook, event: &GatewayEvent) -> bool {
    let body = event_bytes(event);
    let headers = webhook_headers(hook, &body);
    match http_client::http_json_ca(
        "POST",
        &hook.url,
        &headers,
        body,
        hook.timeout_s,
        hook.ca_cert.as_deref(),
    )
    .await
    {
        Ok((status, _)) => {
            let ok = (200..300).contains(&status);
            if !ok {
                eprintln!("locaility: webhook '{}' returned status {status}", hook.id);
            }
            ok
        }
        Err(e) => {
            // e is a transport error string; it never contains secrets.
            eprintln!("locaility: webhook '{}' delivery failed: {e}", hook.id);
            false
        }
    }
}

/// Spawn the background webhook dispatcher. Subscribes to the bus and fans
/// each event out to every webhook whose filter and cooldown accept it.
/// Delivery runs under a semaphore so a slow webhook cannot spawn unbounded
/// tasks. Returns the join handle so shutdown can abort it.
pub fn spawn_webhook_dispatcher(
    bus: Arc<EventBus>,
    registry: Arc<WebhookRegistry>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let sem = Arc::new(tokio::sync::Semaphore::new(8));
        let mut rx = bus.subscribe();
        loop {
            let Ok(event) = rx.recv().await else {
                break;
            };
            let hooks = registry.snapshot().await;
            if hooks.is_empty() {
                continue;
            }
            let mut selected = Vec::new();
            for hook in hooks {
                if registry.wants(&hook, &event).await {
                    selected.push(hook);
                }
            }
            if selected.is_empty() {
                continue;
            }
            let registry = Arc::clone(&registry);
            let sem = Arc::clone(&sem);
            tokio::spawn(async move {
                let Ok(_permit) = sem.acquire().await else {
                    return;
                };
                for hook in selected {
                    let ok = send_webhook(&hook, &event).await;
                    registry.record_result(&hook, ok);
                }
            });
        }
    })
}

// ---------------------------------------------------------------------------
// Coordinator one-shot callbacks
// ---------------------------------------------------------------------------

/// Fire a one-shot callback after a task finishes. `url` may be http:// or
/// https://; plaintext is allowed only for loopback hosts (same rule as
/// node URLs). Failures are logged, never retried (the bus is the source of
/// truth for replay). The task-outcome wiring that calls this lands in Pass
/// A2, so it is unused until then.
pub async fn dispatch_one_shot_callback(url: &str, event: &GatewayEvent) -> bool {
    if let Err(e) = node_transport::validate_node_transport_url(url, false) {
        eprintln!("locaility: callback not dispatched: {e}");
        return false;
    }
    let body = if event.event_type == crate::events::TASK_CANCELLED {
        let mut val = serde_json::to_value(event).unwrap_or_default();
        if let Some(obj) = val.as_object_mut() {
            let reason = event
                .detail
                .get("cancel_reason")
                .and_then(|v| v.as_str())
                .unwrap_or("user_cancelled")
                .to_string();
            obj.insert("status".into(), serde_json::json!("cancelled"));
            obj.insert("do_not_resubmit".into(), serde_json::json!(true));
            obj.insert("cancel_reason".into(), serde_json::json!(reason));
        }
        serde_json::to_vec(&val).unwrap_or_else(|_| event_bytes(event))
    } else {
        event_bytes(event)
    };
    match http_client::http_json_bytes("POST", url, &[], body, 5.0).await {
        Ok((status, _)) => (200..300).contains(&status),
        Err(e) => {
            eprintln!("locaility: callback delivery failed: {e}");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Worker event pusher
// ---------------------------------------------------------------------------

/// Event types forwarded from a worker to its coordinator: slot lifecycle,
/// task outcomes, and the node readiness transitions. Everything else stays
/// local to the worker.
const FORWARDED_TYPES: [&str; 4] = [
    "slot.*",
    "task.*",
    crate::events::NODE_READY,
    crate::events::NODE_DRAINING,
];

/// Spawn the worker-mode event pusher. When the gateway runs with
/// `coordinator_event_url` set, matching bus events are forwarded to the
/// coordinator, signed with `signing_key` when one is configured. Failures
/// are logged once per outage, not per event.
pub fn spawn_worker_event_pusher(
    bus: Arc<EventBus>,
    coordinator_url: String,
    signing_key: Option<String>,
) {
    let down = Arc::new(AtomicBool::new(false));
    let forwarded: Vec<String> = FORWARDED_TYPES.iter().map(|s| (*s).to_string()).collect();
    tokio::spawn(async move {
        let mut rx = bus.subscribe();
        loop {
            let Ok(event) = rx.recv().await else {
                break;
            };
            if !crate::events::types_match(&forwarded, &event.event_type) {
                continue;
            }
            let body = event_bytes(&event);
            let mut headers: Vec<(&str, String)> = Vec::new();
            let signed: Vec<(String, String)> = match signing_key.as_deref() {
                Some(key) => {
                    node_transport::signed_request_headers("POST", &coordinator_url, &body, key)
                }
                None => Vec::new(),
            };
            for (k, v) in &signed {
                headers.push((k.as_str(), v.clone()));
            }
            match http_client::http_json_bytes("POST", &coordinator_url, &headers, body, 5.0).await
            {
                Ok((status, _)) if (200..300).contains(&status) => {
                    down.store(false, Ordering::Relaxed);
                }
                _ => {
                    if !down.swap(true, Ordering::Relaxed) {
                        eprintln!(
                            "locaility: coordinator event push failing for {coordinator_url}"
                        );
                    }
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Unix socket NDJSON stream
// ---------------------------------------------------------------------------

/// Spawn the local Unix socket event stream (issue #34). Each accepted
/// connection receives a snapshot of the ring buffer followed by live events
/// as NDJSON lines. The socket file is removed if stale, its parent
/// directory is created, and the file is restricted to 0600. Returns None on
/// non-Unix platforms.
#[cfg(unix)]
pub fn spawn_unix_socket(
    bus: Arc<EventBus>,
    path: &std::path::Path,
) -> Option<tokio::task::JoinHandle<()>> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && std::fs::create_dir_all(parent).is_err() {
            eprintln!(
                "locaility: cannot create event socket directory {}",
                parent.display()
            );
            return None;
        }
    }
    // Remove a stale socket left by a previous run.
    if path.exists() && std::fs::remove_file(path).is_err() {
        eprintln!(
            "locaility: cannot remove stale event socket {}",
            path.display()
        );
        return None;
    }
    let path = path.to_path_buf();
    Some(tokio::spawn(async move {
        let listener = match tokio::net::UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!(
                    "locaility: cannot bind event socket {}: {e}",
                    path.display()
                );
                return;
            }
        };
        #[allow(clippy::unnecessary_cast)]
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        eprintln!("locaility: event socket listening on {}", path.display());
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let bus = Arc::clone(&bus);
            tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let (reader, writer) = stream.into_split();
                // This stream is send-only; drop the read half.
                drop(reader);
                let mut writer = writer;
                let mut rx = bus.subscribe();
                // Snapshot first so late joiners see recent history.
                for ev in bus.replay_since(0, &crate::events::EventFilter::default()) {
                    if write_event_line(&mut writer, &ev).await.is_err() {
                        return;
                    }
                }
                loop {
                    match rx.recv().await {
                        Ok(ev) => {
                            if write_event_line(&mut writer, &ev).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                let _ = writer.shutdown().await;
            });
        }
    }))
}

#[cfg(unix)]
async fn write_event_line(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    event: &GatewayEvent,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut line = serde_json::to_vec(event).unwrap_or_default();
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}

/// Non-Unix stub: the event socket is unavailable, nothing is spawned.
#[cfg(not(unix))]
#[must_use]
pub fn spawn_unix_socket(
    _bus: Arc<EventBus>,
    _path: &std::path::Path,
) -> Option<tokio::task::JoinHandle<()>> {
    None
}
