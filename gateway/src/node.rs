// gateway/src/node.rs
//! Native Rust worker node agent (locaility-node) for Mode A multi-machine pooling.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::http::header::HeaderValue;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use bytes::Bytes;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::config::{Config, ModelSpec, SlotConfig};
use crate::runtime::{self, NativeRuntime};

const DEFAULT_PORT: u16 = 18770;
const DEFAULT_TOKEN_ENV: &str = "LOCAILITY_NODE_TOKEN";
const NODE_ID_ENV: &str = "LOCAILITY_NODE_ID";
const NODE_ID_HEADER: &str = "x-locaility-node-id";

const USAGE: &str = "usage: locaility-node [--host HOST] [--port PORT] [--advertise-host HOST] [--config PATH] [--state-dir DIR] [--token-env VAR] [--node-id ID] [--allow-insecure-lan]

Options:
  --host HOST            bind host (default 127.0.0.1)
  --port PORT            listen port (default 18770)
  --advertise-host HOST  host/IP returned to coordinator gateway
  --config PATH          config file (default: <state-dir>/config.json)
  --state-dir DIR        state directory (default: $LOCAILITY_STATE or ~/.local/state/locaility)
  --token-env VAR        env var holding bearer token(s); comma-separated for rotation (default LOCAILITY_NODE_TOKEN)
  --node-id ID           stable worker identity echoed to the coordinator (default: $LOCAILITY_NODE_ID)
  --allow-insecure-lan   allow non-loopback bind without token
  --help                 show this help";

pub struct NodeArgs {
    pub host: String,
    pub port: u16,
    pub advertise_host: Option<String>,
    pub config: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub token_env: String,
    pub node_id: Option<String>,
    pub allow_insecure_lan: bool,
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
        allow_insecure_lan: false,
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
            other => return Err(format!("unknown argument: {other}")),
        }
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

/// Split a comma-separated token string into non-empty trimmed tokens.
/// Supports zero-downtime key rotation: a worker may hold "old,new" while
/// both coordinators switch over, then drop "old".
pub fn parse_tokens(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Constant-time byte comparison. Length is checked first (a length leak is
/// unavoidable for variable-length secrets); content comparison never
/// short-circuits on a differing byte.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Constant-time bearer token check against ALL comma-separated tokens in
/// `expected` (rotation support). Never short-circuits on a mismatch, so the
/// comparison pattern does not reveal which token position matched. When
/// `expected` is empty or None the node is open (loopback-only setups).
pub fn check_bearer(auth_header: Option<&str>, expected: Option<&str>) -> bool {
    let tokens = match expected {
        Some(raw) => parse_tokens(raw),
        None => Vec::new(),
    };
    if tokens.is_empty() {
        return true;
    }
    let Some(hdr) = auth_header else {
        return false;
    };
    let Some((scheme, tok)) = hdr.trim().split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    let got = tok.trim().as_bytes();
    let mut ok = false;
    for want in &tokens {
        ok |= constant_time_eq(got, want.as_bytes());
    }
    ok
}

/// Bearer check that reports WHY it failed, for 401 messages and stderr logs.
/// Reasons never contain token values.
pub fn check_bearer_reason(
    auth_header: Option<&str>,
    expected: Option<&str>,
) -> Result<(), &'static str> {
    let tokens = match expected {
        Some(raw) => parse_tokens(raw),
        None => Vec::new(),
    };
    if tokens.is_empty() {
        return Ok(());
    }
    let Some(hdr) = auth_header else {
        return Err("missing authorization header");
    };
    let Some((scheme, tok)) = hdr.trim().split_once(' ') else {
        return Err("invalid authorization scheme");
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err("invalid authorization scheme");
    }
    let got = tok.trim().as_bytes();
    let mut ok = false;
    for want in &tokens {
        ok |= constant_time_eq(got, want.as_bytes());
    }
    if ok {
        Ok(())
    } else {
        Err("invalid bearer token")
    }
}

/// Verify a worker's identity against the configured `node_id` for that node.
/// The worker sends its identity in the "X-Locaility-Node-Id" response header
/// or the "node_id" response body field. When `expected` is None or empty the
/// check is skipped (identity is optional). Comparison is constant time.
/// Returns Ok(()) when the identity matches or no identity is configured;
/// otherwise an Err describing the mismatch for logging.
pub fn verify_worker_identity(
    expected: Option<&str>,
    header_id: Option<&str>,
    body_id: Option<&str>,
    node_name: &str,
) -> Result<(), String> {
    let Some(exp) = expected.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let got = header_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| body_id.map(str::trim).filter(|s| !s.is_empty()));
    match got {
        Some(actual) if constant_time_eq(actual.as_bytes(), exp.as_bytes()) => Ok(()),
        _ => Err(format!(
            "node '{node_name}' identity mismatch: expected '{exp}', got '{}'",
            got.unwrap_or("")
        )),
    }
}

/// Warn if a config file embeds literal `token` values in its `nodes` section
/// instead of referencing environment variables via `token_env`. Never logs
/// the token value itself. Returns one warning string listing the offending
/// node names, or None when every node entry is clean.
pub fn check_nodes_for_plaintext_tokens(config_path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(config_path).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    let nodes = parsed.get("nodes").and_then(Value::as_object)?;
    let mut offenders: Vec<&str> = Vec::new();
    for (name, entry) in nodes {
        if entry.get("token").and_then(Value::as_str).is_some() {
            offenders.push(name.as_str());
        }
    }
    if offenders.is_empty() {
        return None;
    }
    Some(format!(
        "warning: config {} embeds plaintext node token(s) for: {}. Use token_env to reference environment variables instead.",
        config_path.display(),
        offenders.join(", ")
    ))
}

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
struct NodeState {
    rt: Arc<Mutex<NativeRuntime>>,
    expected_token: Option<String>,
    advertise_host: Option<String>,
    node_id: Option<String>,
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

fn unauthorized(state: &NodeState, headers: &HeaderMap, path: &str) -> Option<Response> {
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

async fn health(State(state): State<NodeState>) -> Response {
    let guard = state.rt.lock().await;
    let slots = runtime::slots_or_default(&guard.cfg);
    reply(
        &state,
        StatusCode::OK,
        json!({"status": "ok", "runtime": guard.cfg.runtime, "slots": slots.len()}),
    )
}

async fn hardware_info(State(state): State<NodeState>, headers: HeaderMap) -> Response {
    if let Some(resp) = unauthorized(&state, &headers, "/hardware") {
        return resp;
    }
    let gpus = detect_gpus_json();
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

fn detect_gpus_json() -> Vec<Value> {
    if let Ok(out) = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,memory.total,memory.free",
            "--format=csv,noheader,nounits",
        ])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut gpus = Vec::new();
            for line in text.lines() {
                let parts: Vec<&str> = line.split(',').map(str::trim).collect();
                if parts.len() >= 4 {
                    if let (Ok(idx), Ok(tot), Ok(free)) = (
                        parts[0].parse::<i64>(),
                        parts[parts.len() - 2].parse::<i64>(),
                        parts[parts.len() - 1].parse::<i64>(),
                    ) {
                        gpus.push(json!({
                            "vendor": "nvidia",
                            "index": idx,
                            "name": parts[1..parts.len()-2].join(","),
                            "vram_total_mib": tot,
                            "vram_free_mib": free,
                        }));
                    }
                }
            }
            return gpus;
        }
    }
    Vec::new()
}

async fn slots_info(State(state): State<NodeState>, headers: HeaderMap) -> Response {
    if let Some(resp) = unauthorized(&state, &headers, "/slots") {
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

async fn load_slot(State(state): State<NodeState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(resp) = unauthorized(&state, &headers, "/load") {
        return resp;
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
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

async fn unload_slot(State(state): State<NodeState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(resp) = unauthorized(&state, &headers, "/unload") {
        return resp;
    }
    let payload: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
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

async fn down_all(State(state): State<NodeState>, headers: HeaderMap) -> Response {
    if let Some(resp) = unauthorized(&state, &headers, "/down") {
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
    let state = NodeState {
        rt: Arc::new(Mutex::new(NativeRuntime::new(cfg, state_dir))),
        expected_token,
        advertise_host,
        node_id: args.node_id.filter(|s| !s.is_empty()),
    };
    let app = Router::new()
        .route("/health", get(health))
        .route("/hardware", get(hardware_info))
        .route("/slots", get(slots_info))
        .route("/load", post(load_slot))
        .route("/unload", post(unload_slot))
        .route("/down", post(down_all))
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
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("locaility-node: server error: {e}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_guards_non_loopback_and_checks_bearer() {
        assert!(validate_auth_config("127.0.0.1", None, false).is_ok());
        assert!(validate_auth_config("0.0.0.0", None, false).is_err());
        assert!(validate_auth_config("0.0.0.0", Some("sec"), false).is_ok());
        assert!(validate_auth_config("0.0.0.0", None, true).is_ok());
        assert!(check_bearer(Some("Bearer sec"), Some("sec")));
        assert!(!check_bearer(Some("Bearer wrong"), Some("sec")));
        assert!(!check_bearer(None, Some("sec")));
    }

    #[test]
    fn parse_tokens_splits_and_trims() {
        assert_eq!(parse_tokens("a,b"), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(
            parse_tokens(" a , , b "),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(parse_tokens("").is_empty());
        assert!(parse_tokens(" , ,").is_empty());
        assert_eq!(parse_tokens("solo"), vec!["solo".to_string()]);
    }

    #[test]
    fn multi_token_rotation_and_revocation() {
        // Rotation: worker holds "old,new"; both tokens are accepted.
        assert!(check_bearer(Some("Bearer old"), Some("old,new")));
        assert!(check_bearer(Some("Bearer new"), Some("old,new")));
        assert!(!check_bearer(Some("Bearer revoked"), Some("old,new")));
        // Revocation complete: only "new" remains, "old" is rejected.
        assert!(check_bearer(Some("Bearer new"), Some("new")));
        assert!(!check_bearer(Some("Bearer old"), Some("new")));
        // No token configured: open (loopback-only setups).
        assert!(check_bearer(None, None));
        assert!(check_bearer(None, Some("")));
        assert!(check_bearer(Some("Bearer anything"), Some("")));
    }

    #[test]
    fn check_bearer_reason_reports_why() {
        assert_eq!(
            check_bearer_reason(None, Some("sec")),
            Err("missing authorization header")
        );
        assert_eq!(
            check_bearer_reason(Some("Basic dXNlcjpwYXNz"), Some("sec")),
            Err("invalid authorization scheme")
        );
        assert_eq!(
            check_bearer_reason(Some("Bearer wrong"), Some("sec")),
            Err("invalid bearer token")
        );
        assert_eq!(check_bearer_reason(Some("Bearer sec"), Some("sec")), Ok(()));
        assert_eq!(
            check_bearer_reason(Some("Bearer new"), Some("old,new")),
            Ok(())
        );
        // No expected token: open.
        assert_eq!(check_bearer_reason(None, None), Ok(()));
    }

    #[test]
    fn verify_worker_identity_match_and_mismatch() {
        // No expected id: skip.
        assert!(verify_worker_identity(None, None, None, "gpu1").is_ok());
        assert!(verify_worker_identity(Some(""), None, None, "gpu1").is_ok());
        // Header id matches.
        assert!(verify_worker_identity(Some("gpu1"), Some("gpu1"), None, "gpu1").is_ok());
        // Body id matches when header is missing.
        assert!(verify_worker_identity(Some("gpu1"), None, Some("gpu1"), "gpu1").is_ok());
        // Header wins over body.
        assert!(verify_worker_identity(Some("gpu1"), Some("gpu1"), Some("gpu2"), "gpu1").is_ok());
        // Mismatch errors with both ids named.
        let err = verify_worker_identity(Some("gpu1"), Some("gpu2"), None, "gpu1").unwrap_err();
        assert!(err.contains("identity mismatch"));
        assert!(err.contains("gpu1"));
        assert!(err.contains("gpu2"));
        // Missing id when one is expected.
        let err = verify_worker_identity(Some("gpu1"), None, None, "gpu1").unwrap_err();
        assert!(err.contains("identity mismatch"));
        assert!(err.contains("got ''"));
    }

    #[test]
    fn warns_on_plaintext_node_tokens() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-node-cfg");
        let p = dir.join("config.json");
        std::fs::write(
            &p,
            r#"{"nodes": {"gpu1": {"url": "http://h:1", "token": "secret"}, "gpu2": {"url": "http://h:2", "token_env": "T2"}}}"#,
        )
        .unwrap();
        let warn = check_nodes_for_plaintext_tokens(&p).unwrap();
        assert!(warn.contains("gpu1"));
        assert!(!warn.contains("gpu2"));
        assert!(
            !warn.contains("secret"),
            "warning must not leak the token value"
        );
        std::fs::write(
            &p,
            r#"{"nodes": {"gpu1": {"url": "http://h:1", "token_env": "T1"}}}"#,
        )
        .unwrap();
        assert!(check_nodes_for_plaintext_tokens(&p).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_node_id_flag_and_env_default() {
        let _lock = crate::kit::test_env::lock_env();
        {
            let _none = crate::kit::test_env::EnvGuard::remove("LOCAILITY_NODE_ID");
            let a = parse_args(["--node-id", "gpu7"].into_iter().map(str::to_string)).unwrap();
            assert_eq!(a.node_id.as_deref(), Some("gpu7"));
            let b = parse_args(std::iter::empty::<String>()).unwrap();
            assert_eq!(b.node_id, None);
        }
        {
            let _env = crate::kit::test_env::EnvGuard::set("LOCAILITY_NODE_ID", "gpu-env");
            let b = parse_args(std::iter::empty::<String>()).unwrap();
            assert_eq!(b.node_id.as_deref(), Some("gpu-env"));
            // Explicit flag wins over the env var.
            let c = parse_args(["--node-id=gpu-flag"].into_iter().map(str::to_string)).unwrap();
            assert_eq!(c.node_id.as_deref(), Some("gpu-flag"));
        }
    }

    #[test]
    fn rewrites_loopback_advertise_url() {
        assert_eq!(
            rewrite_advertise_url("http://127.0.0.1:18766", Some("198.51.100.20")),
            "http://198.51.100.20:18766"
        );
        assert_eq!(
            rewrite_advertise_url("http://198.51.100.99:18766", Some("198.51.100.20")),
            "http://198.51.100.99:18766"
        );
    }

    #[test]
    fn parses_node_flags() {
        let a = parse_args(
            [
                "--host",
                "0.0.0.0",
                "--port",
                "18771",
                "--allow-insecure-lan",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap();
        assert_eq!(a.host, "0.0.0.0");
        assert_eq!(a.port, 18771);
        assert!(a.allow_insecure_lan);
    }
}
