// gateway/src/node.rs
//! Native Rust worker node agent (locaility-node) for Mode A multi-machine pooling.
//! Request signing and replay protection live in crate::node_transport (issue #5).

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::header::HeaderValue;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::config::{Config, ModelSpec, SlotConfig};
use crate::events::{EventBus, EventFields, NODE_DRAINING, NODE_READY};
use crate::node_auth::{check_bearer_reason, parse_tokens};
use crate::node_transport::{self, ReplayCache};
use crate::runtime::{self, NativeRuntime};

const DEFAULT_PORT: u16 = 18770;
const DEFAULT_TOKEN_ENV: &str = "LOCAILITY_NODE_TOKEN";
const NODE_ID_ENV: &str = "LOCAILITY_NODE_ID";
const NODE_ID_HEADER: &str = "x-locaility-node-id";
/// Grace period between the node.draining announcement and process exit, so
/// the worker event pusher can forward the draining event to the coordinator.
const DRAIN_FLUSH: Duration = Duration::from_millis(250);

const USAGE: &str = "usage: locaility-node [--host HOST] [--port PORT] [--advertise-host HOST] [--config PATH] [--state-dir DIR] [--token-env VAR] [--node-id ID] [--coordinator-event-url URL] [--allow-insecure-lan]

Options:
  --host HOST            bind host (default 127.0.0.1)
  --port PORT            listen port (default 18770)
  --advertise-host HOST  host/IP returned to coordinator gateway
  --config PATH          config file (default: <state-dir>/config.json)
  --state-dir DIR        state directory (default: $LOCAILITY_STATE or ~/.local/state/locaility)
  --token-env VAR        env var holding bearer token(s); comma-separated for rotation (default LOCAILITY_NODE_TOKEN)
  --node-id ID           stable worker identity echoed to the coordinator (default: $LOCAILITY_NODE_ID)
  --coordinator-event-url URL  push lifecycle events to this coordinator URL (overrides config gateway.coordinator_event_url)
  --allow-insecure-lan   allow non-loopback bind without token
  --require-signed       reject requests without a valid HMAC signature
  --allow-unsigned       accept unsigned requests (conflicts with --require-signed)
  --signing-key-env VAR  env var holding HMAC signing key(s); comma-separated for rotation (default: token-env)
  --max-skew-s N         max clock skew for signatures in seconds (default 300)
  --help                 show this help";

#[derive(Debug)]
pub struct NodeArgs {
    pub host: String,
    pub port: u16,
    pub advertise_host: Option<String>,
    pub config: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub token_env: String,
    pub node_id: Option<String>,
    pub coordinator_event_url: Option<String>,
    pub allow_insecure_lan: bool,
    pub require_signed: bool,
    pub allow_unsigned: bool,
    pub signing_key_env: Option<String>,
    pub max_skew_s: i64,
}

pub fn parse_args(mut it: impl Iterator<Item = String>) -> Result<NodeArgs, String> {
    let mut args = NodeArgs {
        host: "127.0.0.1".to_string(),
        port: DEFAULT_PORT,
        advertise_host: None,
        config: None,
        state_dir: None,
        token_env: DEFAULT_TOKEN_ENV.to_string(),
        node_id: None,
        coordinator_event_url: None,
        allow_insecure_lan: false,
        require_signed: false,
        allow_unsigned: false,
        signing_key_env: None,
        max_skew_s: node_transport::DEFAULT_MAX_SKEW_S,
    };
    while let Some(arg) = it.next() {
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        if key == "--help" || key == "-h" {
            return Err(String::new());
        }
        if key == "--allow-insecure-lan" {
            args.allow_insecure_lan = true;
            continue;
        }
        if key == "--require-signed" {
            args.require_signed = true;
            continue;
        }
        if key == "--allow-unsigned" {
            args.allow_unsigned = true;
            continue;
        }
        let mut value = || {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or_else(|| format!("{key} needs a value"))
        };
        match key.as_str() {
            "--host" => args.host = value()?,
            "--port" => {
                args.port = value()?
                    .parse()
                    .map_err(|_| "--port must be a number".to_string())?;
            }
            "--advertise-host" => args.advertise_host = Some(value()?),
            "--config" => args.config = Some(PathBuf::from(value()?)),
            "--state-dir" => args.state_dir = Some(PathBuf::from(value()?)),
            "--token-env" => args.token_env = value()?,
            "--node-id" => args.node_id = Some(value()?),
            "--coordinator-event-url" => args.coordinator_event_url = Some(value()?),
            "--signing-key-env" => args.signing_key_env = Some(value()?),
            "--max-skew-s" => {
                args.max_skew_s = value()?
                    .parse()
                    .map_err(|_| "--max-skew-s must be a number".to_string())?;
                if args.max_skew_s < 0 {
                    return Err("--max-skew-s must not be negative".to_string());
                }
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if args.require_signed && args.allow_unsigned {
        return Err("--require-signed and --allow-unsigned cannot be combined".to_string());
    }
    if args.node_id.as_ref().is_none_or(|s| s.is_empty()) {
        args.node_id = std::env::var(NODE_ID_ENV).ok().filter(|s| !s.is_empty());
    }
    Ok(args)
}

pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim().trim_matches(|c| c == '[' || c == ']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

pub fn validate_auth_config(
    host: &str,
    token: Option<&str>,
    allow_insecure_lan: bool,
) -> Result<(), String> {
    if is_loopback_host(host) {
        return Ok(());
    }
    if token.is_some_and(|t| !t.is_empty()) || allow_insecure_lan {
        return Ok(());
    }
    Err(format!(
        "refusing to bind locaility-node to non-loopback '{host}' without a bearer token ({DEFAULT_TOKEN_ENV}) or --allow-insecure-lan"
    ))
}

/// Rewrite a loopback node URL to the advertised host so the coordinator can
/// reach the worker's backend after load.
pub fn rewrite_advertise_url(url: &str, advertise_host: Option<&str>) -> String {
    let Some(adv) = advertise_host.filter(|h| !is_loopback_host(h)) else {
        return url.to_string();
    };
    let Ok(uri) = url.parse::<axum::http::Uri>() else {
        return url.to_string();
    };
    let Some(host) = uri.host() else {
        return url.to_string();
    };
    if !is_loopback_host(host) {
        return url.to_string();
    }
    let scheme = uri.scheme_str().unwrap_or("http");
    let formatted_adv = if adv.contains(':') && !adv.starts_with('[') {
        format!("[{adv}]")
    } else {
        adv.to_string()
    };
    let authority = match uri.port_u16() {
        Some(p) => format!("{formatted_adv}:{p}"),
        None => formatted_adv,
    };
    let path_q = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("");
    let path_part = if path_q == "/" { "" } else { path_q };
    format!("{scheme}://{authority}{path_part}")
}

#[derive(Clone)]
pub(crate) struct NodeState {
    rt: Arc<Mutex<NativeRuntime>>,
    expected_token: Option<String>,
    advertise_host: Option<String>,
    node_id: Option<String>,
    /// Reject requests that carry no signature headers at all.
    require_signed: bool,
    /// Raw comma-separated signing keys (rotation: any key may have signed).
    signing_key: String,
    max_skew_s: i64,
    replay: Arc<Mutex<ReplayCache>>,
    /// Local event bus (issue #34): node lifecycle events, the worker-mode
    /// event surface (/events, /events/ws, /events/wait), and the optional
    /// push to the coordinator.
    pub(crate) events: Arc<EventBus>,
}

/// Build a NodeState for tests: a default runtime, the given event bus, and
/// optional bearer/signing keys. Tests that need a different config mutate
/// `rt` through the state they hold.
#[cfg(test)]
pub(crate) fn test_state(
    events: Arc<EventBus>,
    token: Option<&str>,
    node_id: Option<&str>,
) -> NodeState {
    let token = token.filter(|t| !t.is_empty()).map(str::to_string);
    NodeState {
        rt: Arc::new(Mutex::new(NativeRuntime::new(
            Config::default(),
            std::env::temp_dir(),
        ))),
        expected_token: token.clone(),
        advertise_host: None,
        node_id: node_id.filter(|s| !s.is_empty()).map(str::to_string),
        require_signed: false,
        signing_key: token.unwrap_or_default(),
        max_skew_s: node_transport::DEFAULT_MAX_SKEW_S,
        replay: Arc::new(Mutex::new(ReplayCache::new())),
        events,
    }
}

fn json_reply(status: StatusCode, body: Value) -> Response {
    (
        status,
        [("content-type", "application/json")],
        serde_json::to_string(&body).unwrap_or_else(|_| "{}".to_string()),
    )
        .into_response()
}

/// Insert "node_id" into a JSON object body when the node has an identity.
fn with_node_id(state: &NodeState, mut body: Value) -> Value {
    if let (Some(id), Some(obj)) = (
        state.node_id.as_deref().filter(|s| !s.is_empty()),
        body.as_object_mut(),
    ) {
        obj.insert("node_id".to_string(), json!(id));
    }
    body
}

/// Standard JSON reply that also carries the worker identity: "node_id" in the
/// body and an "X-Locaility-Node-Id" response header when set.
fn reply(state: &NodeState, status: StatusCode, body: Value) -> Response {
    let mut resp = json_reply(status, with_node_id(state, body));
    if let Some(id) = state.node_id.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(val) = HeaderValue::from_str(id) {
            resp.headers_mut().insert(NODE_ID_HEADER, val);
        }
    }
    resp
}

pub(crate) fn unauthorized(state: &NodeState, headers: &HeaderMap, path: &str) -> Option<Response> {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    match check_bearer_reason(auth, state.expected_token.as_deref()) {
        Ok(()) => None,
        Err(reason) => {
            // Log the rejection reason and path only; never the token value.
            eprintln!("locaility-node: auth rejected on {path}: {reason}");
            Some(json_reply(
                StatusCode::UNAUTHORIZED,
                json!({"error": {"message": reason, "code": "unauthorized"}}),
            ))
        }
    }
}

/// Maximum accepted request body size (matches the previous Bytes extractor
/// default limit).
const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;

/// Verify the HMAC signature on a coordinator request (issue #5). Returns
/// Some(response) when the request must be rejected, None when it may proceed.
/// `body` is the exact request bytes (empty for bodyless endpoints). Logs the
/// endpoint path and reason only; never keys, nonces, or signature values.
pub(crate) async fn signature_guard(
    state: &NodeState,
    method: &str,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    body: &[u8],
    path: &str,
) -> Option<Response> {
    if !node_transport::has_any_signature_header(headers) {
        if state.require_signed {
            eprintln!("locaility-node: signature rejected on {path}: missing signature headers");
            return Some(json_reply(
                StatusCode::UNAUTHORIZED,
                json!({"error": {"message": "signed request required", "code": "unauthorized"}}),
            ));
        }
        return None;
    }
    let path_and_query = match uri.path_and_query() {
        Some(pq) => pq.as_str().to_string(),
        None => "/".to_string(),
    };
    let now = node_transport::now_unix_s();
    let mut cache = state.replay.lock().await;
    let result = node_transport::verify_request_signature(
        method,
        &path_and_query,
        body,
        headers,
        &parse_tokens(&state.signing_key),
        state.max_skew_s,
        now,
        &mut cache,
    );
    drop(cache);
    match result {
        Ok(()) => None,
        Err(reason) => {
            eprintln!("locaility-node: signature rejected on {path}: {reason}");
            Some(json_reply(
                StatusCode::UNAUTHORIZED,
                json!({"error": {"message": reason, "code": "unauthorized"}}),
            ))
        }
    }
}

async fn health(State(state): State<NodeState>) -> Response {
    let guard = state.rt.lock().await;
    let slots = runtime::slots_or_default(&guard.cfg);
    reply(
        &state,
        StatusCode::OK,
        json!({"status": "ok", "runtime": guard.cfg.runtime, "slots": slots.len()}),
    )
}

async fn hardware_info(State(state): State<NodeState>, req: Request<axum::body::Body>) -> Response {
    let headers = req.headers();
    if let Some(resp) = unauthorized(&state, headers, "/hardware") {
        return resp;
    }
    if let Some(resp) = signature_guard(
        &state,
        req.method().as_str(),
        req.uri(),
        headers,
        &[],
        "/hardware",
    )
    .await
    {
        return resp;
    }
    let gpus = crate::hardware::detect_gpus_json();
    let gpu_count = gpus.len();
    reply(
        &state,
        StatusCode::OK,
        json!({
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "cpu_count": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            "gpus": gpus,
            "gpu_count": gpu_count,
        }),
    )
}

async fn slots_info(State(state): State<NodeState>, req: Request<axum::body::Body>) -> Response {
    let headers = req.headers();
    if let Some(resp) = unauthorized(&state, headers, "/slots") {
        return resp;
    }
    if let Some(resp) = signature_guard(
        &state,
        req.method().as_str(),
        req.uri(),
        headers,
        &[],
        "/slots",
    )
    .await
    {
        return resp;
    }
    let guard = state.rt.lock().await;
    let assignments = guard.assignments().await;
    let slots: Vec<Value> = runtime::slots_or_default(&guard.cfg)
        .into_iter()
        .map(
            |s| json!({"name": s.name, "role": s.role, "memory_gib": s.memory_gib, "gpus": s.gpus}),
        )
        .collect();
    reply(
        &state,
        StatusCode::OK,
        json!({"slots": slots, "assignments": assignments}),
    )
}

async fn load_slot(State(state): State<NodeState>, req: Request<axum::body::Body>) -> Response {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    if let Some(resp) = unauthorized(&state, headers, "/load") {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
            );
        }
    };
    if let Some(resp) = signature_guard(
        &state,
        parts.method.as_str(),
        &parts.uri,
        headers,
        &body_bytes,
        "/load",
    )
    .await
    {
        return resp;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body_bytes) else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "invalid JSON", "code": "invalid_request"}}),
        );
    };
    let Some(model) = payload
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "load requires 'model' and 'slot'", "code": "invalid_request"}}),
        );
    };
    let Some(slot) = payload
        .get("slot")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return json_reply(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "load requires 'model' and 'slot'", "code": "invalid_request"}}),
        );
    };
    let mut guard = state.rt.lock().await;
    if let Some(slot_val) = payload.get("slot_spec").filter(|v| v.is_object()) {
        if !guard.cfg.slots.iter().any(|s| s.name == slot) {
            if let Ok(mut spec) = serde_json::from_value::<SlotConfig>(slot_val.clone()) {
                spec.name = slot.to_string();
                guard.cfg.slots.push(spec);
            }
        }
    }
    if let Some(model_val) = payload.get("model_spec").filter(|v| v.is_object()) {
        if !guard.cfg.models.contains_key(model) {
            if let Ok(mut spec) = serde_json::from_value::<ModelSpec>(model_val.clone()) {
                spec.raw = model_val.clone();
                guard.cfg.models.insert(model.to_string(), spec);
            }
        }
    }
    match guard.load_slot(model, slot, false).await {
        Ok(target) => {
            let url = rewrite_advertise_url(&target.url, state.advertise_host.as_deref());
            let api_model = target.api_model.unwrap_or_else(|| model.to_string());
            reply(
                &state,
                StatusCode::OK,
                json!({"url": url, "api_model": api_model, "model": model, "slot": slot}),
            )
        }
        Err(e) => json_reply(
            StatusCode::BAD_GATEWAY,
            json!({"error": {"message": e, "code": "backend_error"}}),
        ),
    }
}

async fn unload_slot(State(state): State<NodeState>, req: Request<axum::body::Body>) -> Response {
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    if let Some(resp) = unauthorized(&state, headers, "/unload") {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
            );
        }
    };
    if let Some(resp) = signature_guard(
        &state,
        parts.method.as_str(),
        &parts.uri,
        headers,
        &body_bytes,
        "/unload",
    )
    .await
    {
        return resp;
    }
    let payload: Value = serde_json::from_slice(&body_bytes).unwrap_or_else(|_| json!({}));
    let model = payload.get("model").and_then(Value::as_str);
    let slot = payload
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or("slot1");
    let guard = state.rt.lock().await;
    match guard.unload_slot(model, slot).await {
        Ok(()) => reply(&state, StatusCode::OK, json!({"ok": true})),
        Err(e) => json_reply(
            StatusCode::BAD_GATEWAY,
            json!({"error": {"message": e, "code": "backend_error"}}),
        ),
    }
}

async fn down_all(State(state): State<NodeState>, req: Request<axum::body::Body>) -> Response {
    // Verify against the ACTUAL body bytes (may be empty or "{}"): the Python
    // coordinator sends "{}" here, so parity requires hashing what arrived.
    let (parts, body) = req.into_parts();
    let headers = &parts.headers;
    if let Some(resp) = unauthorized(&state, headers, "/down") {
        return resp;
    }
    let body_bytes = match axum::body::to_bytes(body, MAX_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return json_reply(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": {"message": "request body too large", "code": "invalid_request"}}),
            );
        }
    };
    if let Some(resp) = signature_guard(
        &state,
        parts.method.as_str(),
        &parts.uri,
        headers,
        &body_bytes,
        "/down",
    )
    .await
    {
        return resp;
    }
    let guard = state.rt.lock().await;
    guard.down();
    reply(&state, StatusCode::OK, json!({"ok": true}))
}

pub async fn run(argv: Vec<String>, default_state_dir: PathBuf) -> i32 {
    let args = match parse_args(argv.into_iter()) {
        Ok(a) => a,
        Err(msg) if msg.is_empty() => {
            println!("{USAGE}");
            return 0;
        }
        Err(msg) => {
            eprintln!("locaility-node: {msg}\n{USAGE}");
            return 2;
        }
    };
    let expected_token = std::env::var(&args.token_env)
        .ok()
        .filter(|s| !s.is_empty());
    if let Err(e) = validate_auth_config(
        &args.host,
        expected_token.as_deref(),
        args.allow_insecure_lan,
    ) {
        eprintln!("locaility-node: {e}");
        return 2;
    }
    // Signing keys (issue #5): --signing-key-env when set and non-empty, else
    // the bearer token env. Comma-separated values support zero-downtime
    // rotation; any key may have signed a given request.
    let signing_key = match args
        .signing_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => std::env::var(name).unwrap_or_default(),
        None => expected_token.clone().unwrap_or_default(),
    };
    let has_keys = !signing_key.trim().is_empty();
    if args.require_signed && !has_keys {
        eprintln!(
            "locaility-node: --require-signed needs signing keys; set {} or --signing-key-env",
            args.token_env
        );
        return 2;
    }
    let require_signed = args.require_signed
        || node_transport::default_require_signed(
            &args.host,
            args.allow_insecure_lan,
            args.allow_unsigned,
            has_keys,
        );
    let state_dir = args.state_dir.unwrap_or(default_state_dir);
    let config_path = args.config.unwrap_or_else(|| state_dir.join("config.json"));
    let cfg = if config_path.is_file() {
        match Config::load(&config_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("locaility-node: {e}");
                return 2;
            }
        }
    } else {
        Config {
            runtime: "vllm".to_string(),
            ..Default::default()
        }
    };
    let advertise_host = args
        .advertise_host
        .or_else(|| (!is_loopback_host(&args.host)).then(|| args.host.clone()));
    // Event bus (issue #34): the worker-mode event surface plus the optional
    // signed push of lifecycle events to the coordinator.
    let events = Arc::new(EventBus::new());
    let coordinator_url = args
        .coordinator_event_url
        .or_else(|| cfg.gateway.coordinator_event_url.clone());
    if let Some(url) = coordinator_url.as_deref() {
        if let Err(e) = node_transport::validate_node_transport_url(url, args.allow_insecure_lan) {
            eprintln!("locaility-node: {e}");
            return 2;
        }
    }
    let node_id = args.node_id.filter(|s| !s.is_empty());
    let state = NodeState {
        rt: Arc::new(Mutex::new(NativeRuntime::new(cfg, state_dir))),
        expected_token,
        advertise_host,
        node_id: node_id.clone(),
        require_signed,
        signing_key,
        max_skew_s: args.max_skew_s,
        replay: Arc::new(Mutex::new(ReplayCache::new())),
        events: Arc::clone(&events),
    };
    // Worker-mode event pusher (issue #34): forward matching bus events to
    // the coordinator, signed with the first configured signing key.
    if let Some(url) = coordinator_url {
        let push_key = parse_tokens(state.signing_key.as_str())
            .into_iter()
            .next()
            .filter(|k| !k.is_empty());
        crate::events_io::spawn_worker_event_pusher(Arc::clone(&events), url, push_key);
    }
    let app = Router::new()
        .route("/health", get(health))
        .route("/hardware", get(hardware_info))
        .route("/slots", get(slots_info))
        .route("/load", post(load_slot))
        .route("/unload", post(unload_slot))
        .route("/down", post(down_all))
        .route("/events", get(crate::events_node::node_events_sse))
        .route("/events/ws", get(crate::events_node::node_events_ws))
        .route("/events/wait", get(crate::events_node::node_events_wait))
        .with_state(state);

    let listener = match tokio::net::TcpListener::bind((args.host.as_str(), args.port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "locaility-node: cannot bind {}:{}: {e}",
                args.host, args.port
            );
            return 1;
        }
    };
    eprintln!(
        "locaility-node listening on http://{}:{}",
        args.host, args.port
    );
    // Announce readiness on the bus (issue #34); the pusher forwards it when
    // a coordinator URL is configured.
    events.emit_fields(
        NODE_READY,
        EventFields::new().node(node_id),
        json!({"host": args.host, "port": args.port}),
    );
    // Graceful shutdown (issue #34): announce draining, give the event pusher
    // a short flush window, then let the server drain open connections.
    let shutdown_events = Arc::clone(&events);
    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            crate::shutdown_signal().await;
            shutdown_events.emit(NODE_DRAINING, json!({}));
            tokio::time::sleep(DRAIN_FLUSH).await;
        })
        .await
    {
        eprintln!("locaility-node: server error: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;
