// gateway/src/main.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! locaility-gateway: one local OpenAI-compatible endpoint that coordinates
//! model slots, per-model queues, swaps, and usage logging.
//! See docs/gateway-spec.md for the normative behavior.

mod admin;
mod admin_bench;
mod admin_node_models;
mod admin_plan;
mod admin_queue;
mod admin_tasks;
mod app_guard;
#[cfg(test)]
mod app_guard_tests;
mod app_identity;
mod bench;
mod cli_ask;
mod cli_completions;
mod cli_install;
pub(crate) mod cli_install_win;
mod cli_kit;
mod cli_pipe;
mod cli_plan;
mod cli_review;
mod cli_rules;
mod cli_run;
mod cli_self_update;
mod cli_top;
mod cli_usage;
mod cli_use;
mod cli_wait;
mod clock;
mod config;
mod config_normalize;
mod contention;
mod controller;
#[cfg(test)]
#[path = "cpu_slot_tests.rs"]
mod cpu_slot_tests;
mod dashboard;
mod dashboard_ws;
mod device;
mod doctor;
mod energy;
mod error;
mod error_slice;
mod events;
mod events_admin;
mod events_http;
mod events_io;
mod events_node;
mod events_sched;
#[cfg(test)]
#[path = "events_tests.rs"]
mod events_tests;
mod finder;
mod hardware;
mod hardware_caps;
mod hardware_caps_fleet;
#[cfg(test)]
#[path = "hardware_caps_sched_tests.rs"]
mod hardware_caps_sched_tests;
#[cfg(test)]
#[path = "hardware_caps_tests.rs"]
mod hardware_caps_tests;
mod hardware_live;
mod harness;
mod history;
mod hooks;
mod http_client;
mod http_security;
mod kit;
mod lb;
mod live;
mod mcp;
mod model_display;
mod monitor;
mod node;
mod node_auth;
mod node_discovery;
mod node_failover;
mod node_handlers;
mod node_health;
mod node_models;
mod node_staging;
mod node_transport;
mod node_view;
mod placement;
mod planner;
mod pools;
mod profiles;
mod protocols;
mod proxy;
mod queue_store;
mod reaper;
mod release_notes;
mod reserve_gate;
mod resources;
mod rules;
mod rules_audit;
mod runtime;
mod sanitize;
mod sched_admin;
mod sched_nodes;
mod scheduler;
mod schema;
mod secrets;
mod selector;
mod service;
mod setup;
mod staging;
mod state;
mod strategy;
mod strategy_history;
mod task_holds;
mod usage;
mod version;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::routing::{get, post};
use axum::Router;

const USAGE: &str = "usage: locaility-gateway [--config PATH] [--state-dir DIR] [--host HOST] [--port PORT] [--allow-insecure-lan]

Options:
  --config PATH         config file, JSON or TOML (default: <state-dir>/config.json)
  --state-dir DIR       state directory for locaility.db (default: $LOCAILITY_STATE or ~/.local/state/locaility)
  --host HOST           override gateway.host
  --port PORT           override gateway.port
  --allow-insecure-lan  allow non-loopback bind without an admin token (not recommended)
  --help                show this help";

struct Args {
    config: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    host: Option<String>,
    port: Option<u16>,
    allow_insecure_lan: bool,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args {
        config: None,
        state_dir: None,
        host: None,
        port: None,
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
            "--config" => args.config = Some(PathBuf::from(value()?)),
            "--state-dir" => args.state_dir = Some(PathBuf::from(value()?)),
            "--host" => args.host = Some(value()?),
            "--port" => {
                args.port = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--port must be a number".to_string())?,
                )
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn default_state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("LOCAILITY_STATE").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("locaility");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_default();
    PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("locaility")
}

pub fn router(state: state::AppState) -> Router {
    Router::new()
        .route("/", get(dashboard::redirect_root))
        .route("/health", get(admin::health))
        .route("/dashboard", get(dashboard::handle))
        .route("/dashboard/ws", get(dashboard_ws::handle))
        // Event bus HTTP surface (issue #34): SSE stream, WebSocket stream,
        // and the blocking wait endpoint.
        .route("/events", get(events_http::events_sse))
        .route("/events/ws", get(events_http::events_ws))
        .route("/events/wait", get(events_http::events_wait))
        .route(
            "/admin/webhooks",
            get(events_admin::webhooks_list).post(events_admin::webhook_add),
        )
        .route(
            "/admin/webhooks/{id}",
            axum::routing::delete(events_admin::webhook_remove),
        )
        .route(
            "/admin/nodes/events",
            post(events_admin::node_events_intake),
        )
        .route("/v1/models", get(admin::models))
        .route("/v1/chat/completions", post(proxy::proxy))
        .route("/v1/completions", post(proxy::proxy))
        .route("/v1/embeddings", post(proxy::proxy))
        .route("/v1/messages", post(protocols::anthropic::handle))
        .route("/v1/responses", post(protocols::responses::handle))
        .route("/admin/version", get(schema::admin_version))
        .route("/admin/slots", get(admin::slots))
        .route("/admin/nodes", get(admin::nodes))
        .route("/admin/nodes/discover", post(admin::nodes_discover))
        .route(
            "/admin/nodes/{name}/models",
            get(admin_node_models::node_models),
        )
        .route(
            "/admin/nodes/{name}/download/plan",
            post(admin_node_models::node_download_plan),
        )
        .route(
            "/admin/nodes/{name}/download",
            post(admin_node_models::node_download),
        )
        .route(
            "/admin/nodes/{name}/stage",
            post(staging::stage_model_to_node),
        )
        .route("/admin/plan", post(admin_plan::admin_plan))
        .route(
            "/admin/profiles",
            get(profiles::admin::list).post(profiles::admin::update),
        )
        .route(
            "/admin/plan/{task_id}/release",
            post(admin_plan::admin_plan_release),
        )
        .route("/admin/resources", get(admin::resources))
        .route("/admin/live", get(admin::live))
        .route("/admin/queue", get(admin::queue))
        .route(
            "/admin/queue/{request_id}/cancel",
            post(admin_queue::queue_cancel),
        )
        .route(
            "/admin/queue/{request_id}/dismiss",
            post(admin_queue::queue_dismiss),
        )
        .route("/admin/bench/speed", get(admin_bench::speed))
        .route("/admin/usage", get(admin::usage))
        .route("/admin/history", get(history::handle))
        .route("/admin/monitor", get(monitor::handle))
        .route("/admin/energy", get(energy::handle))
        .route("/admin/usage/skip", post(admin::usage_skip))
        .route("/admin/usage/cloud", post(admin::usage_cloud))
        .route("/admin/load", post(admin::load))
        .route("/admin/unload", post(admin::unload))
        .route("/admin/reload", post(admin::reload))
        .route("/admin/tasks/release-all", post(admin_tasks::release_all))
        .route("/admin/tasks/{id}/hold", post(admin_tasks::hold))
        .route("/admin/tasks/{id}/release", post(admin_tasks::release))
        .route("/admin/tasks/{id}/heartbeat", post(admin_tasks::heartbeat))
        .fallback(|uri: axum::http::Uri| async move { error::not_found_response(uri.path()) })
        // Issue #53: Host allowlist + CSRF + JSON Content-Type enforcement
        // for every request (mutating methods and WS upgrades get the full
        // gauntlet). State carries the live config so reloads apply.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            http_security::gateway_guard,
        ))
        .with_state(state)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => return std::future::pending().await,
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Spawn the SIGHUP listener: every hangup signal reloads the config from
/// disk through the same code path as POST /admin/reload, then announces the
/// diff on the event bus (issue #34).
#[cfg(unix)]
fn spawn_sighup_reload(state: state::AppState) -> tokio::task::JoinHandle<()> {
    use tokio::signal::unix::{signal, SignalKind};
    tokio::spawn(async move {
        let Ok(mut hup) = signal(SignalKind::hangup()) else {
            return;
        };
        loop {
            if hup.recv().await.is_none() {
                break;
            }
            match admin::reload_from_disk(&state).await {
                Ok(diff) => {
                    eprintln!("locaility-gateway: SIGHUP config reload: {diff}");
                    state.events.emit(events::GATEWAY_RELOADED, diff);
                }
                Err(e) => eprintln!("locaility-gateway: SIGHUP config reload failed: {e}"),
            }
        }
    })
}

#[cfg(not(unix))]
fn spawn_sighup_reload(_state: state::AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(std::future::pending::<()>())
}

/// Multi-call dispatch by executable basename (argv[0]) or explicit
/// subcommand (`locaility`/`kit`, `node`, `use`, `ask`, `find`, `mcp`, `gateway`). Returns `(mode, skip_first_arg)`.
fn dispatch_mode(argv0: &str, first_arg: Option<&str>) -> (&'static str, bool) {
    let base = std::path::Path::new(argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(argv0)
        .strip_suffix(".exe")
        .unwrap_or_else(|| {
            std::path::Path::new(argv0)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(argv0)
        });
    match base {
        "locaility" => return ("kit", false),
        "locaility-node" => return ("node", false),
        "llm-use" => return ("use", false),
        "llm-ask" => return ("ask", false),
        "llm-find" => return ("find", false),
        "locaility-mcp" => return ("mcp", false),
        _ => {}
    }
    match first_arg {
        Some("kit" | "locaility") => ("kit", true),
        Some(
            "detect" | "plan" | "rules" | "hook" | "hooks" | "install" | "update" | "version"
            | "--version" | "update-check" | "service" | "harness" | "doctor" | "setup" | "bench"
            | "review-packet" | "monitor" | "energy" | "completions" | "configure"
            | "release-notes",
        ) => ("kit", false),
        Some("node") => ("node", true),
        Some("find") => ("find", true),
        Some("use") => ("use", true),
        Some("ask") => ("ask", true),
        Some("mcp") => ("mcp", true),
        Some("gateway") => ("gateway", true),
        _ => ("gateway", false),
    }
}

fn gateway_worker_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(2, 4))
        .unwrap_or(2)
}

fn main() {
    cli_pipe::install_broken_pipe_handler();
    let mut raw_args = std::env::args();
    let argv0 = raw_args.next().unwrap_or_default();
    let rest: Vec<String> = raw_args.collect();
    let (mode, drop_first) = dispatch_mode(&argv0, rest.first().map(String::as_str));
    // Every entry point answers --version / -V with the same text.
    if rest.len() == 1 && matches!(rest[0].as_str(), "--version" | "-V") {
        let _ = mode;
        println!("{}", version::version_text(&default_state_dir()));
        return;
    }
    if mode == "mcp" && rest.iter().any(|a| a == "--version" || a == "-V") {
        println!("{}", version::version_text(&default_state_dir()));
        return;
    }
    let args_vec: Vec<String> = if drop_first {
        rest.into_iter().skip(1).collect()
    } else {
        rest
    };
    if args_vec.len() == 1 && matches!(args_vec[0].as_str(), "--version" | "-V") {
        println!("{}", version::version_text(&default_state_dir()));
        return;
    }

    if mode == "kit" {
        std::process::exit(cli_kit::run(args_vec, default_state_dir()));
    }

    let rt = if matches!(mode, "gateway" | "node") {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(gateway_worker_threads())
            .enable_all()
            .build()
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    };
    let rt = match rt {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility-gateway: runtime error: {e}");
            std::process::exit(1);
        }
    };

    match mode {
        "node" => std::process::exit(rt.block_on(node::run(args_vec, default_state_dir()))),
        "find" => std::process::exit(rt.block_on(finder::run(args_vec, default_state_dir()))),
        "use" => std::process::exit(rt.block_on(cli_use::run(args_vec, default_state_dir()))),
        "ask" => std::process::exit(rt.block_on(cli_ask::run(args_vec, default_state_dir()))),
        "mcp" => std::process::exit(rt.block_on(mcp::run(args_vec, default_state_dir()))),
        _ => rt.block_on(run_gateway(args_vec)),
    }
}

async fn run_gateway(args_vec: Vec<String>) {
    let args = match parse_args(args_vec.into_iter()) {
        Ok(a) => a,
        Err(msg) if msg.is_empty() => {
            println!("{USAGE}");
            return;
        }
        Err(msg) => {
            eprintln!("locaility-gateway: {msg}\n{USAGE}");
            std::process::exit(2);
        }
    };
    let state_dir = args.state_dir.unwrap_or_else(default_state_dir);
    let config_path = args.config.unwrap_or_else(|| state_dir.join("config.json"));
    let mut cfg = match config::Config::load(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("locaility-gateway: {e}");
            std::process::exit(2);
        }
    };
    let usage = match usage::UsageDb::new(&state_dir) {
        Ok(u) => Arc::new(u),
        Err(e) => {
            eprintln!("locaility-gateway: {e}");
            std::process::exit(2);
        }
    };
    // Persistent task holds share the usage database (WAL allows the second
    // connection). The DDL is idempotent, so existing databases pick the task
    // tables up without a migration step.
    let task_holds = match task_holds::TaskHolds::new(
        &state_dir.join("locaility.db"),
        cfg.gateway.task_hold_expiry_s,
        cfg.gateway.task_crash_grace_s,
        cfg.gateway.task_heartbeat_expiry_s,
        cfg.gateway.task_queue_grace_s,
        cfg.gateway.task_fix_round_cap,
    ) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("locaility-gateway: {e}");
            std::process::exit(2);
        }
    };
    let host = args.host.unwrap_or_else(|| cfg.gateway.host.clone());
    // The Host allowlist guard reads the bind host from the config, so a
    // --host override must be written back before the state is built.
    cfg.gateway.host = host.clone();
    let port = args.port.unwrap_or(cfg.gateway.port);
    let allow_insecure = args.allow_insecure_lan || cfg.gateway.allow_insecure_lan;
    if let Some(w) = admin::check_config_for_plaintext_token(&config_path) {
        eprintln!("locaility-gateway: {w}");
    }
    if let Some(w) = node_auth::check_nodes_for_plaintext_tokens(&config_path) {
        eprintln!("locaility-gateway: {w}");
    }
    let admin_tok = admin::configured_token(&cfg.gateway.admin_token_env);
    match admin::validate_gateway_auth(
        &host,
        &cfg.gateway.admin_token_env,
        admin_tok.as_deref(),
        allow_insecure,
    ) {
        Ok(Some(w)) => eprintln!("locaility-gateway: {w}"),
        Ok(None) => {}
        Err(e) => {
            eprintln!("locaility-gateway: {e}");
            std::process::exit(2);
        }
    }
    let cfg = Arc::new(RwLock::new(cfg));
    let controller =
        controller::Controller::from_config(cfg.clone(), Some(&config_path), state_dir.clone());
    let scheduler = scheduler::Scheduler::new(cfg.clone(), controller.clone());
    // Re-apply holds that survived the restart. Holds whose owner crashed are
    // kept until the reaper's sweep expires them, so the slot is not handed to
    // another task in the meantime.
    match task_holds.restore_sync() {
        Ok(holds) if !holds.is_empty() => {
            eprintln!(
                "locaility-gateway: restored {} task hold(s) from the previous run",
                holds.len()
            );
            scheduler.restore_holds(&holds);
        }
        Ok(_) => {}
        Err(e) => eprintln!("locaility-gateway: task hold restore failed: {e}"),
    }
    let queue_store_cfg = match queue_store::QueueStoreConfig::from_file(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("locaility-gateway: {e}");
            std::process::exit(2);
        }
    };
    let queue_store = match queue_store::QueueStore::open(&queue_store_cfg, &state_dir) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("locaility-gateway: {e}");
            std::process::exit(2);
        }
    };
    let recovered_interrupted = queue_store.list_interrupted().len();
    if recovered_interrupted > 0 {
        eprintln!(
            "locaility-gateway: recovered {recovered_interrupted} interrupted prompt(s) from {}",
            queue_store.backend_name()
        );
    }
    let app_state = state::AppState::new(
        cfg.clone(),
        scheduler.clone(),
        controller,
        usage,
        task_holds.clone(),
        Some(config_path),
    )
    .with_queue_store(queue_store);
    // Wire the scheduler emission points to the event bus (issue #34). Tests
    // never attach, so unit-test emissions stay no-ops.
    scheduler.attach_events(app_state.events.clone());
    // Seed adaptive load balancer EWMA from SQLite usage history (issue #78).
    lb::seed_from_usage_db(&app_state);
    // Seed live local hardware capabilities at startup for real runtimes
    // (issue #60). Static runtime tests keep configured slot budgets untouched.
    {
        let cfg_snap = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
        if cfg_snap.runtime != "static" {
            match hardware::detect_info() {
                Ok(info) => {
                    let cap = hardware_caps::capability_from_info(info);
                    hardware_caps::log_node_drift(&app_state.node_caps, &cfg_snap, "local", &cap);
                    scheduler.update_node_capability("local", cap);
                }
                Err(e) => {
                    eprintln!("locaility-gateway: warning: startup hardware probe failed: {e}");
                }
            }
        }
    }
    // Node discovery (issue #1): merge nodes from the configured source into
    // the live config before the first request is served. Static mode is a
    // no-op, so single-machine installs are unchanged. Best-effort: a broken
    // source is logged and the static config keeps serving.
    node_discovery::run_startup(&app_state);
    if !cfg.read().unwrap().nodes.is_empty()
        && !setup::enforce::networked_nodes_enabled(&state_dir, true)
    {
        eprintln!(
            "locaility-gateway: preferences.networked_nodes is off; not dispatching to {} configured remote node(s)",
            cfg.read().unwrap().nodes.len()
        );
        cfg.write().unwrap().nodes.clear();
        scheduler.sync_node_meta();
    }
    // Probe the configured seeds once so the first requests see current
    // liveness (issue #1); failures feed the same thresholds as the background
    // health loop below.
    let seed_probes = node_discovery::probe_seeds(&app_state).await;
    if !seed_probes.is_empty() {
        let healthy = seed_probes.iter().filter(|p| p.ok).count();
        eprintln!(
            "locaility-gateway: discovery seeds: {healthy}/{} healthy",
            seed_probes.len()
        );
    }
    let reaper = reaper::spawn_with_leases(
        cfg.clone(),
        scheduler.clone(),
        task_holds,
        app_state.placement_leases.clone(),
    );
    // Node health monitor (issue #2): probes remote nodes and drives the
    // scheduler's down-node failover. Aborted with the reaper on shutdown.
    let node_health_task = node_health::spawn(
        cfg.clone(),
        scheduler.clone(),
        app_state.node_health.clone(),
    );
    // Optional background discovery refresh (issue #1): re-merge the source
    // on an interval when discovery.refresh_s > 0. Aborted on shutdown.
    let discovery_refresh = if app_state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .discovery
        .refresh_s
        > 0.0
    {
        Some(node_discovery::spawn_refresh(app_state.clone()))
    } else {
        None
    };
    // UsageDb::new already applied the additive history migration.
    history::spawn_sampler(app_state.clone());
    monitor::spawn_sampler(app_state.clone());
    energy::spawn_sampler(app_state.clone());
    // Event bus fan-out (issue #34): webhook dispatcher, optional NDJSON unix
    // socket, and the worker-mode pusher when coordinator_event_url is set.
    // Each is best-effort; a failure to start one is logged and the others
    // keep running.
    let webhook_dispatcher =
        events_io::spawn_webhook_dispatcher(app_state.events.clone(), app_state.webhooks.clone());
    let event_socket = app_state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .event_socket
        .clone();
    // None means the default <state-dir>/events.sock; an empty string or
    // "none" disables the socket entirely (issue #34).
    let event_socket_path: Option<PathBuf> = match event_socket.as_deref() {
        Some("") | Some("none") => None,
        Some(p) => Some(PathBuf::from(p)),
        None => Some(state_dir.join("events.sock")),
    };
    let event_socket_task = event_socket_path
        .as_deref()
        .and_then(|p| events_io::spawn_unix_socket(app_state.events.clone(), p));
    let (coordinator_url, coordinator_key_env) = {
        let cfg = app_state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.gateway.coordinator_event_url.clone(),
            cfg.gateway.coordinator_signing_key_env.clone(),
        )
    };
    if let Some(url) = coordinator_url {
        // The signing key lives in an env var, read now and never stored.
        let signing_key = coordinator_key_env
            .as_deref()
            .and_then(|env| std::env::var(env).ok())
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty());
        events_io::spawn_worker_event_pusher(app_state.events.clone(), url, signing_key);
    }

    let listener = match tokio::net::TcpListener::bind((host.as_str(), port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("locaility-gateway: cannot bind {host}:{port}: {e}");
            std::process::exit(1);
        }
    };
    eprintln!("locaility-gateway listening on http://{host}:{port}");
    app_state.events.emit(
        events::GATEWAY_READY,
        serde_json::json!({"host": host, "port": port}),
    );
    // SIGHUP reloads the config from disk (issue #34); ctrl_c and SIGTERM
    // still mean shutdown via shutdown_signal below.
    let sighup_task = spawn_sighup_reload(app_state.clone());
    // ConnectInfo gives handlers the peer address, which the live-content
    // access rules need to tell loopback clients from network ones.
    if let Err(e) = axum::serve(
        listener,
        router(app_state.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    {
        eprintln!("locaility-gateway: server error: {e}");
        std::process::exit(1);
    }
    // Node-mode coordination is winding down: announce draining before the
    // final stopping event so subscribers can tell the two apart (issue #34).
    let has_nodes = !app_state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .nodes
        .is_empty();
    if has_nodes {
        app_state
            .events
            .emit(events::NODE_DRAINING, serde_json::json!({}));
    }
    app_state
        .events
        .emit(events::GATEWAY_STOPPING, serde_json::json!({}));
    // Give the webhook dispatcher a brief window to finish in-flight POSTs
    // before aborting it (issue #34).
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    reaper.abort();
    node_health_task.abort();
    discovery_refresh.inspect(|h| h.abort());
    webhook_dispatcher.abort();
    event_socket_task.inspect(|h| h.abort());
    event_socket_path.inspect(|p| {
        let _ = std::fs::remove_file(p);
    });
    sighup_task.abort();
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
