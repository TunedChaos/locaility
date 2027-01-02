// crates/locaility-server/src/node/node_boot.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Startup, config/auth validation, event pusher wiring, and graceful shutdown
//! entrypoint (`locaility-node` `run`) for `crate::node`.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::Mutex;

use super::{is_loopback_host, node_router, parse_args, validate_auth_config, NodeState};
use crate::config::Config;
use crate::events::{EventBus, EventFields, NODE_DRAINING, NODE_READY};
use crate::node_auth::parse_tokens;
use crate::node_transport::{self, ReplayCache};
use crate::runtime::NativeRuntime;

/// Grace period between the node.draining announcement and process exit, so
/// the worker event pusher can forward the draining event to the coordinator.
const DRAIN_FLUSH: Duration = Duration::from_millis(250);

const USAGE: &str = "usage: locaility-node [--host HOST] [--port PORT] [--advertise-host HOST] [--config PATH] [--state-dir DIR] [--token-env VAR] [--node-id ID] [--coordinator-event-url URL] [--allow-coordinator ID] [--allow-downloads] [--allow-experimental-distributed] [--allow-remote-host-priv] [--allow-insecure-lan] [--allow-plaintext]

Options:
  --host HOST            bind host (default 127.0.0.1)
  --port PORT            listen port (default 18770)
  --advertise-host HOST  host/IP returned to coordinator gateway
  --config PATH          config file (default: <state-dir>/config.json)
  --state-dir DIR        state directory (default: $LOCAILITY_STATE or ~/.local/state/locaility)
  --token-env VAR        env var holding bearer token(s); comma-separated for rotation (default LOCAILITY_NODE_TOKEN)
  --node-id ID           stable worker identity echoed to the coordinator (default: $LOCAILITY_NODE_ID)
  --coordinator-event-url URL  push lifecycle events to this coordinator URL (overrides config gateway.coordinator_event_url)
  --allow-coordinator ID allowlist coordinator UUID or LAN IP/CIDR for Mode B RPC shards (repeatable or comma-separated)
  --allow-downloads      opt in to coordinator-triggered model downloads on this worker (default disabled)
  --allow-experimental-distributed  opt in to experimental multi-node vLLM+Ray and SGLang worker execution (default disabled)
  --allow-remote-host-priv  opt in to remote /control/config mutations of host binary/arg fields (default disabled)
  --allow-insecure-lan   allow non-loopback bind without token
  --allow-plaintext      allow plaintext http for --coordinator-event-url on non-loopback hosts
  --require-signed       reject requests without a valid HMAC signature
  --allow-unsigned       accept unsigned requests (conflicts with --require-signed)
  --signing-key-env VAR  env var holding HMAC signing key(s); comma-separated for rotation (default: token-env)
  --max-skew-s N         max clock skew for signatures in seconds (default 300)
  --help                 show this help";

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
    let state_dir = args.state_dir.unwrap_or(default_state_dir);
    let paired_creds = crate::lan::pairing::store::load_worker_credentials(&state_dir);
    crate::lan::transport::ensure_lan_http_bridge_registered();

    let expected_token = std::env::var(&args.token_env)
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            paired_creds
                .as_ref()
                .map(|c| c.bearer_token.clone())
                .filter(|s| !s.is_empty())
        });
    if let Err(e) = validate_auth_config(
        &args.host,
        expected_token.as_deref(),
        args.allow_insecure_lan,
    ) {
        eprintln!("locaility-node: {e}");
        return 2;
    }
    let signing_key = match args
        .signing_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => std::env::var(name).unwrap_or_default(),
        None => paired_creds
            .as_ref()
            .map(|c| c.signing_key.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| expected_token.clone())
            .unwrap_or_default(),
    };
    let has_keys = !signing_key.trim().is_empty();
    if args.require_signed && !has_keys {
        eprintln!(
            "locaility-node: --require-signed needs signing keys; set {} or --signing-key-env",
            args.token_env
        );
        return 2;
    }
    let paired_require_signed = paired_creds
        .as_ref()
        .is_some_and(|c| c.require_signed && !args.allow_unsigned);
    let require_signed = args.require_signed
        || paired_require_signed
        || node_transport::default_require_signed(
            &args.host,
            args.allow_insecure_lan,
            args.allow_unsigned,
            has_keys,
        );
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
    let events = Arc::new(EventBus::new());
    let coordinator_url = args
        .coordinator_event_url
        .or_else(|| cfg.gateway.coordinator_event_url.clone())
        .or_else(|| {
            paired_creds
                .as_ref()
                .and_then(|c| c.coordinator_event_url.clone())
        });
    if let (Some(url), Some(pc)) = (coordinator_url.as_deref(), paired_creds.as_ref()) {
        if !pc.coordinator_fingerprint.trim().is_empty() {
            crate::http_client::register_lan_endpoint_fingerprint(url, &pc.coordinator_fingerprint);
        }
    }
    if let Some(url) = coordinator_url.as_deref() {
        if let Err(e) = node_transport::validate_node_transport_url(
            url,
            args.allow_plaintext || args.allow_insecure_lan,
        ) {
            eprintln!("locaility-node: {e}");
            return 2;
        }
    }
    let allow_downloads =
        args.allow_downloads || crate::node_models::config_allow_downloads(&config_path);
    let allow_remote_host_priv = args.allow_remote_host_priv
        || crate::node_control::config_allow_remote_host_priv(&config_path);
    let node_id = args.node_id.filter(|s| !s.is_empty()).or_else(|| {
        paired_creds
            .as_ref()
            .map(|c| c.node_id.clone())
            .filter(|s| !s.is_empty())
    });
    let mut allowed_coordinators = args.allowed_coordinators;
    if let Some(ref pc) = paired_creds {
        for cid in &pc.allowed_coordinators {
            if !cid.trim().is_empty() && !allowed_coordinators.contains(cid) {
                allowed_coordinators.push(cid.clone());
            }
        }
    }
    let state = NodeState {
        rt: Arc::new(Mutex::new(NativeRuntime::new(cfg, state_dir.clone()))),
        state_dir,
        config_path,
        expected_token,
        advertise_host,
        node_id: node_id.clone(),
        require_signed,
        signing_key,
        max_skew_s: args.max_skew_s,
        replay: Arc::new(Mutex::new(ReplayCache::new())),
        events: Arc::clone(&events),
        allow_downloads,
        allow_remote_host_priv,
        restart_required: Arc::new(AtomicBool::new(false)),
        revoked: Arc::new(AtomicBool::new(false)),
        download_gate: Arc::new(Mutex::new(())),
        slot_locks: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        energy: Arc::new(crate::node_energy::NodeEnergyState::default()),
        rpc: Arc::new(crate::node_rpc::RpcShardManager::new(allowed_coordinators)),
        distributed: Arc::new(crate::node_distributed::DistributedWorkerManager::new(
            args.allow_experimental_distributed,
        )),
    };
    let energy_task = crate::node_energy::spawn_worker_energy_loop(state.clone());
    if let Some(url) = coordinator_url {
        let push_key = parse_tokens(state.signing_key.as_str())
            .into_iter()
            .next()
            .filter(|k| !k.is_empty());
        crate::events_io::spawn_worker_event_pusher(Arc::clone(&events), url, push_key);
    }
    let shutdown_events = Arc::clone(&events);
    let shutdown_rpc = Arc::clone(&state.rpc);
    let shutdown_dist = Arc::clone(&state.distributed);
    let app = node_router(state, args.host.clone());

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
    let shutdown_node_id = node_id.clone();
    events.emit_fields(
        NODE_READY,
        EventFields::new().node(node_id),
        json!({"host": args.host, "port": args.port, "version": crate::kit::VERSION}),
    );
    if let Err(e) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        crate::shutdown_signal().await;
        shutdown_rpc.stop_all().await;
        shutdown_dist.stop_all().await;
        shutdown_events.emit_fields(
            NODE_DRAINING,
            EventFields::new().node(shutdown_node_id),
            json!({}),
        );
        tokio::time::sleep(DRAIN_FLUSH).await;
    })
    .await
    {
        energy_task.abort();
        eprintln!("locaility-node: server error: {e}");
        return 1;
    }
    energy_task.abort();
    0
}
