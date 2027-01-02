// gateway/src/gateway_boot.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI flag parsing, default state directory resolution, and Unix/non-Unix
//! signal handlers for `locaility-gateway`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::cli_entry::default_state_dir;
use crate::{
    admin, config, controller, events, hardware, hardware_caps, history, lb, node_auth,
    node_discovery, node_health, queue_store, reaper, router, scheduler, setup, state, task_holds,
    usage,
};

pub(crate) const USAGE: &str = "usage: locaility-gateway [--config PATH] [--state-dir DIR] [--host HOST] [--port PORT] [--allow-insecure-lan]

Options:
  --config PATH         config file, JSON or TOML (default: <state-dir>/config.json)
  --state-dir DIR       state directory for locaility.db (default: $LOCAILITY_STATE or ~/.local/state/locaility)
  --host HOST           override gateway.host
  --port PORT           override gateway.port
  --allow-insecure-lan  allow non-loopback bind without an admin token (not recommended)
  --help                show this help";

pub(crate) struct Args {
    pub(crate) config: Option<PathBuf>,
    pub(crate) state_dir: Option<PathBuf>,
    pub(crate) host: Option<String>,
    pub(crate) port: Option<u16>,
    pub(crate) allow_insecure_lan: bool,
}

pub(crate) fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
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

pub(crate) async fn shutdown_signal() {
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
pub(crate) fn spawn_sighup_reload(state: state::AppState) -> tokio::task::JoinHandle<()> {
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
pub(crate) fn spawn_sighup_reload(_state: state::AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(std::future::pending::<()>())
}

pub(crate) fn spawn_event_fanout(
    app_state: &state::AppState,
    state_dir: &std::path::Path,
) -> (
    tokio::task::JoinHandle<()>,
    Option<PathBuf>,
    Option<tokio::task::JoinHandle<()>>,
) {
    let webhook_dispatcher = crate::events_io::spawn_webhook_dispatcher(
        app_state.events.clone(),
        app_state.webhooks.clone(),
    );
    let event_socket = app_state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .gateway
        .event_socket
        .clone();
    let event_socket_path: Option<PathBuf> = match event_socket.as_deref() {
        Some("") | Some("none") => None,
        Some(p) => Some(PathBuf::from(p)),
        None => Some(state_dir.join("events.sock")),
    };
    let event_socket_task = event_socket_path
        .as_deref()
        .and_then(|p| crate::events_io::spawn_unix_socket(app_state.events.clone(), p));
    let (coordinator_url, coordinator_key_env) = {
        let cfg = app_state.config.read().unwrap_or_else(|e| e.into_inner());
        (
            cfg.gateway.coordinator_event_url.clone(),
            cfg.gateway.coordinator_signing_key_env.clone(),
        )
    };
    if let Some(url) = coordinator_url {
        let signing_key = coordinator_key_env
            .as_deref()
            .and_then(|env| std::env::var(env).ok())
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty());
        crate::events_io::spawn_worker_event_pusher(app_state.events.clone(), url, signing_key);
    }
    (webhook_dispatcher, event_socket_path, event_socket_task)
}

pub(crate) async fn run_gateway(args_vec: Vec<String>) {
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
    scheduler.attach_events(app_state.events.clone());
    lb::seed_from_usage_db(&app_state);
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
    let node_health_task = node_health::spawn_with_usage(
        cfg.clone(),
        scheduler.clone(),
        app_state.node_health.clone(),
        Some(app_state.usage.clone()),
    );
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
    history::spawn_sampler(app_state.clone());
    crate::admin_monitor::spawn_sampler(app_state.clone());
    crate::admin_energy::spawn_sampler(app_state.clone());
    spawn_db_maintenance_loop(app_state.clone());
    let control_worker = app_state.control.spawn_idle_worker(app_state.clone());
    let (webhook_dispatcher, event_socket_path, event_socket_task) =
        spawn_event_fanout(&app_state, &state_dir);
    app_state
        .lan_runtime
        .reconcile(&app_state, &state_dir)
        .await;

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
    let sighup_task = spawn_sighup_reload(app_state.clone());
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
    app_state.lan_runtime.shutdown().await;
    app_state
        .events
        .emit(events::GATEWAY_STOPPING, serde_json::json!({}));
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    reaper.abort();
    control_worker.abort();
    node_health_task.abort();
    discovery_refresh.inspect(|h| h.abort());
    webhook_dispatcher.abort();
    event_socket_task.inspect(|h| h.abort());
    event_socket_path.inspect(|p| {
        let _ = std::fs::remove_file(p);
    });
    sighup_task.abort();
}

fn spawn_db_maintenance_loop(state: state::AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        loop {
            let storage_cfg = state
                .config
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .storage
                .clone();
            let usage = state.usage.clone();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let _ = tokio::task::spawn_blocking(move || {
                let handle = usage.conn_handle();
                let conn = handle.lock().unwrap_or_else(|e| e.into_inner());
                let _ = crate::db_maint::run_maintenance_pass(&conn, &storage_cfg, now, false);
            })
            .await;
            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
        }
    });
}
