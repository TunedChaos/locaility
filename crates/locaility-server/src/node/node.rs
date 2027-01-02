// crates/locaility-server/src/node/node.rs
//! Native Rust worker node agent (locaility-node) for Mode A multi-machine pooling.
//! Request signing and replay protection live in crate::node_transport (issue #5).

#[path = "node_cli/mod.rs"]
pub mod cli;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use axum::http::header::HeaderValue;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Value};
use tokio::sync::Mutex;

#[cfg(test)]
use crate::config::Config;
use crate::events::EventBus;
use crate::node_auth::{check_bearer_reason, parse_tokens};
use crate::node_handlers::{down_all, hardware_info, health, load_slot, slots_info, unload_slot};
use crate::node_transport::{self, ReplayCache};
use crate::runtime::NativeRuntime;

const DEFAULT_PORT: u16 = 18770;
const DEFAULT_TOKEN_ENV: &str = "LOCAILITY_NODE_TOKEN";
const NODE_ID_ENV: &str = "LOCAILITY_NODE_ID";
const NODE_ID_HEADER: &str = "x-locaility-node-id";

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
    /// Opt in to coordinator-triggered model downloads on this worker (issue #59).
    pub allow_downloads: bool,
    /// Opt in to remote `/control/*` mutations of host binary/arg paths.
    pub allow_remote_host_priv: bool,
    pub allow_insecure_lan: bool,
    /// Allow plaintext http for the coordinator event URL on non-loopback
    /// hosts. Request auth stays governed by `allow_insecure_lan` alone.
    pub allow_plaintext: bool,
    pub require_signed: bool,
    pub allow_unsigned: bool,
    pub signing_key_env: Option<String>,
    pub max_skew_s: i64,
    pub allowed_coordinators: Vec<String>,
    pub allow_experimental_distributed: bool,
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
        allow_downloads: false,
        allow_remote_host_priv: false,
        allow_insecure_lan: false,
        allow_plaintext: false,
        require_signed: false,
        allow_unsigned: false,
        signing_key_env: None,
        max_skew_s: node_transport::DEFAULT_MAX_SKEW_S,
        allowed_coordinators: Vec::new(),
        allow_experimental_distributed: false,
    };
    while let Some(arg) = it.next() {
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        if key == "--help" || key == "-h" {
            return Err(String::new());
        }
        if key == "--allow-downloads" {
            args.allow_downloads = true;
            continue;
        }
        if key == "--allow-experimental-distributed" {
            args.allow_experimental_distributed = true;
            continue;
        }
        if key == "--allow-remote-host-priv" {
            args.allow_remote_host_priv = true;
            continue;
        }
        if key == "--allow-insecure-lan" {
            args.allow_insecure_lan = true;
            continue;
        }
        if key == "--allow-plaintext" {
            args.allow_plaintext = true;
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
            "--allow-coordinator" => {
                for entry in value()?.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    args.allowed_coordinators.push(entry.to_string());
                }
            }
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
pub struct NodeState {
    pub rt: Arc<Mutex<NativeRuntime>>,
    pub state_dir: PathBuf,
    pub config_path: PathBuf,
    expected_token: Option<String>,
    pub advertise_host: Option<String>,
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
    pub events: Arc<EventBus>,
    /// Opt-in gate for coordinator-triggered remote downloads (issue #59).
    pub allow_downloads: bool,
    /// Opt-in gate for remote `/control/*` edits to host binary/arg paths.
    pub allow_remote_host_priv: bool,
    /// True once a `RestartRequired` config mutation has been saved on this worker.
    pub restart_required: Arc<AtomicBool>,
    /// True once paired credentials on this worker have been revoked (`POST /pair/revoke`).
    pub revoked: Arc<AtomicBool>,
    /// Worker-wide single-download lock so only one download runs at a time (issue #59).
    pub download_gate: Arc<Mutex<()>>,
    /// Per-slot async locks so distinct slots (`worker-gpu` + `worker-cpu`) can
    /// load and unload concurrently without holding `rt` across multi-second I/O.
    pub slot_locks: Arc<std::sync::Mutex<std::collections::HashMap<String, Arc<Mutex<()>>>>>,
    /// Worker-local energy sensors and UPS battery state machine.
    pub energy: Arc<crate::node_energy::NodeEnergyState>,
    /// Mode B loopback `rpc-server` session manager and AEAD tunnel registry.
    pub rpc: Arc<crate::node_rpc::RpcShardManager>,
    /// Milestone 5 experimental `vLLM` + Ray and `SGLang` multi-node worker manager.
    pub(crate) distributed: Arc<crate::node_distributed::DistributedWorkerManager>,
}

impl NodeState {
    pub fn node_id_opt(&self) -> Option<String> {
        self.node_id.clone()
    }

    pub fn signing_keys(&self) -> Vec<String> {
        parse_tokens(&self.signing_key)
    }

    pub fn slot_lock(&self, slot: &str) -> Arc<Mutex<()>> {
        let mut map = self.slot_locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(slot.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub fn lock_key_for_slot(cfg: &crate::config::Config, slot: &str) -> String {
        let is_isolated = crate::runtime::slots_or_default(cfg)
            .iter()
            .find(|s| s.name == slot)
            .is_some_and(crate::device::isolated_slot);
        if is_isolated {
            format!("slot:{slot}")
        } else {
            "__shared_gpu_router__".to_string()
        }
    }

    pub fn all_slot_locks_sorted(&self) -> Vec<Arc<Mutex<()>>> {
        let mut map = self.slot_locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry("__shared_gpu_router__".to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())));
        let mut entries: Vec<(String, Arc<Mutex<()>>)> =
            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries.into_iter().map(|(_, v)| v).collect()
    }
}

/// Build a NodeState for tests: a default runtime, the given event bus, and
/// optional bearer/signing keys. Tests that need a different config mutate
/// `rt` through the state they hold.
#[cfg(test)]
pub fn test_state(events: Arc<EventBus>, token: Option<&str>, node_id: Option<&str>) -> NodeState {
    test_state_with_options(events, token, node_id, std::env::temp_dir(), false, false)
}

#[cfg(test)]
pub fn test_state_with_options(
    events: Arc<EventBus>,
    token: Option<&str>,
    node_id: Option<&str>,
    state_dir: PathBuf,
    allow_downloads: bool,
    require_signed: bool,
) -> NodeState {
    test_state_with_control_opts(
        events,
        token,
        node_id,
        state_dir,
        allow_downloads,
        false,
        require_signed,
    )
}

#[cfg(test)]
pub fn test_state_with_control_opts(
    events: Arc<EventBus>,
    token: Option<&str>,
    node_id: Option<&str>,
    state_dir: PathBuf,
    allow_downloads: bool,
    allow_remote_host_priv: bool,
    require_signed: bool,
) -> NodeState {
    let token = token.filter(|t| !t.is_empty()).map(str::to_string);
    let config_path = state_dir.join("config.json");
    let cfg = if config_path.is_file() {
        Config::load(&config_path).unwrap_or_default()
    } else {
        Config::default()
    };
    NodeState {
        rt: Arc::new(Mutex::new(NativeRuntime::new(cfg, state_dir.clone()))),
        config_path,
        state_dir,
        expected_token: token.clone(),
        advertise_host: None,
        node_id: node_id.filter(|s| !s.is_empty()).map(str::to_string),
        require_signed,
        signing_key: token.unwrap_or_default(),
        max_skew_s: node_transport::DEFAULT_MAX_SKEW_S,
        replay: Arc::new(Mutex::new(ReplayCache::new())),
        events,
        allow_downloads,
        allow_remote_host_priv,
        restart_required: Arc::new(AtomicBool::new(false)),
        revoked: Arc::new(AtomicBool::new(false)),
        download_gate: Arc::new(Mutex::new(())),
        slot_locks: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        energy: Arc::new(crate::node_energy::NodeEnergyState::default()),
        rpc: Arc::new(crate::node_rpc::RpcShardManager::new(Vec::new())),
        distributed: Arc::new(crate::node_distributed::DistributedWorkerManager::new(
            false,
        )),
    }
}

/// Apply `0600` `<state_dir>/pairing/worker_credentials.json` onto `NodeState` when present.
pub fn apply_paired_credentials_from_store(state: &mut NodeState) {
    let Some(creds) = crate::lan::pairing::store::load_worker_credentials(&state.state_dir) else {
        return;
    };
    state
        .revoked
        .store(false, std::sync::atomic::Ordering::SeqCst);
    if state
        .expected_token
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
        && !creds.bearer_token.trim().is_empty()
    {
        state.expected_token = Some(creds.bearer_token);
    }
    if state.signing_key.trim().is_empty() && !creds.signing_key.trim().is_empty() {
        state.signing_key = creds.signing_key;
    }
    if creds.require_signed {
        state.require_signed = true;
    }
    if state.node_id.as_deref().is_none_or(|s| s.trim().is_empty())
        && !creds.node_id.trim().is_empty()
    {
        state.node_id = Some(creds.node_id);
    }
    if let Some(ref ev_url) = creds.coordinator_event_url {
        if !creds.coordinator_fingerprint.trim().is_empty() {
            crate::http_client::register_lan_endpoint_fingerprint(
                ev_url,
                &creds.coordinator_fingerprint,
            );
        }
    }
}

/// Build the full axum router for `locaility-node` (shared by `run()` and tests).
pub fn node_router(state: NodeState, bind_host: String) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/hardware", get(hardware_info))
        .route("/energy", get(crate::node_energy::energy_info))
        .route("/slots", get(slots_info))
        .route("/models", get(crate::node_models::models_info))
        .route("/models/plan", post(crate::node_models::plan_model))
        .route("/models/download", post(crate::node_models::download_model))
        .route(
            "/models/export/{name}",
            get(crate::node_staging::export_model),
        )
        .route("/models/stage", post(crate::node_staging::stage_model))
        .route("/control/state", get(crate::node_control::control_state))
        .route(
            "/control/config",
            post(crate::node_control::control_update_config),
        )
        .route(
            "/control/backups/restore",
            post(crate::node_control::control_restore_backup),
        )
        .route(
            "/control/models",
            get(crate::node_control_ops::control_get_models)
                .post(crate::node_control_ops::control_post_models),
        )
        .route(
            "/control/system",
            get(crate::node_control_ops::control_get_system),
        )
        .route(
            "/control/db",
            get(crate::node_control_ops::control_get_db)
                .post(crate::node_control_ops::control_post_db),
        )
        .route("/load", post(load_slot))
        .route("/unload", post(unload_slot))
        .route("/down", post(down_all))
        .merge(crate::node_rpc::rpc_routes())
        .merge(crate::node_distributed::distributed_routes())
        .merge(crate::node_group::node_lan::worker_lan_routes())
        .route("/events", get(crate::events_node::node_events_sse))
        .route("/events/ws", get(crate::events_node::node_events_ws))
        .route("/events/wait", get(crate::events_node::node_events_wait))
        // Issue #53: Host allowlist + CSRF checks for the node agent.
        .layer(axum::middleware::from_fn_with_state(
            bind_host,
            crate::http_security::node_guard,
        ))
        .with_state(state)
}

/// Build the inner axum router for `locaility-node` (dispatched by `/lan/connect`).
pub(crate) fn node_router_without_lan(state: NodeState, bind_host: String) -> Router {
    node_router(state, bind_host)
}

pub fn json_reply(status: StatusCode, body: Value) -> Response {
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
pub fn reply(state: &NodeState, status: StatusCode, body: Value) -> Response {
    let mut resp = json_reply(status, with_node_id(state, body));
    if let Some(id) = state.node_id.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(val) = HeaderValue::from_str(id) {
            resp.headers_mut().insert(NODE_ID_HEADER, val);
        }
    }
    resp
}

pub fn unauthorized(state: &NodeState, headers: &HeaderMap, path: &str) -> Option<Response> {
    if state.revoked.load(std::sync::atomic::Ordering::SeqCst) {
        eprintln!("locaility-node: auth rejected on {path}: worker credentials revoked");
        return Some(json_reply(
            StatusCode::UNAUTHORIZED,
            json!({"error": {"message": "worker credentials revoked", "code": "unauthorized"}}),
        ));
    }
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
pub const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;

/// Verify the HMAC signature on a coordinator request using a precomputed body
/// SHA-256 hex digest (used by streaming binary endpoints like `/models/stage`).
pub async fn signature_guard_with_hash(
    state: &NodeState,
    method: &str,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    body_sha256_hex: &str,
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
    let result = node_transport::verify_request_signature_with_hash(
        method,
        &path_and_query,
        body_sha256_hex,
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

/// Verify the HMAC signature on a coordinator request (issue #5). Returns
/// Some(response) when the request must be rejected, None when it may proceed.
/// `body` is the exact request bytes (empty for bodyless endpoints). Logs the
/// endpoint path and reason only; never keys, nonces, or signature values.
pub async fn signature_guard(
    state: &NodeState,
    method: &str,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    body: &[u8],
    path: &str,
) -> Option<Response> {
    signature_guard_with_hash(
        state,
        method,
        uri,
        headers,
        &node_transport::sha256_hex(body),
        path,
    )
    .await
}

#[path = "node_boot.rs"]
mod boot;
pub use boot::run;

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;
