// gateway/src/gateway_boot.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI flag parsing, default state directory resolution, and Unix/non-Unix
//! signal handlers for `locaility-gateway`.

use std::path::PathBuf;

use crate::state;
#[cfg(unix)]
use crate::{admin, events};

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
