// crates/locaility-domain/src/service/update_restart.rs
//! Post-update restart logic: after `locaility update`, restart a running local
//! gateway and node worker agent only when they are idle, so in-flight work is
//! never interrupted. Also classifies the restart decision for unit testing.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::render::{
    launchd_label, service_file_path_for, unit_file_name, Scope, Target, DEFAULT_NODE_PORT,
};
use super::{run_cmd, user_uid};

#[derive(Debug, PartialEq, Eq)]
pub enum RestartDecision {
    UpToDate,
    DryRun,
    BusyDeferred { running: u64, queued: u64 },
    Idle,
}

/// Node restart decision: the node `/health` surface reports busy slots rather
/// than gateway running/queued counters.
#[derive(Debug, PartialEq, Eq)]
pub enum NodeRestartDecision {
    UpToDate,
    DryRun,
    BusyDeferred { busy: u64 },
    Idle,
}

pub fn health_version(health: &Value) -> Option<&str> {
    health.get("version").and_then(Value::as_str)
}

pub fn classify_restart(
    health: &Value,
    target_version: &str,
    dry_run: bool,
) -> RestartDecision {
    if health_version(health) == Some(target_version) {
        return RestartDecision::UpToDate;
    }
    if dry_run {
        return RestartDecision::DryRun;
    }
    let running = health.get("running").and_then(Value::as_u64).unwrap_or(0);
    let queued = health.get("queued").and_then(Value::as_u64).unwrap_or(0);
    if running > 0 || queued > 0 {
        return RestartDecision::BusyDeferred { running, queued };
    }
    RestartDecision::Idle
}

/// Pure: classify the node restart decision from the node `/health` JSON. The
/// node defers a restart only when it reports busy slots.
pub fn classify_node_restart(
    health: &Value,
    target_version: &str,
    dry_run: bool,
) -> NodeRestartDecision {
    if health_version(health) == Some(target_version) {
        return NodeRestartDecision::UpToDate;
    }
    if dry_run {
        return NodeRestartDecision::DryRun;
    }
    let busy = health
        .get("busy_slots")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if busy > 0 {
        return NodeRestartDecision::BusyDeferred { busy };
    }
    NodeRestartDecision::Idle
}

/// Pure: read the node listen port from a rendered unit file's ExecStart line,
/// defaulting to 18770 when absent or unparseable.
pub fn node_unit_port(unit_text: &str) -> u16 {
    for line in unit_text.lines() {
        let Some(rest) = line.strip_prefix("ExecStart=") else {
            continue;
        };
        let mut it = rest.split_whitespace();
        while let Some(tok) = it.next() {
            if tok == "--port" {
                if let Some(v) = it.next() {
                    if let Ok(p) = v.parse::<u16>() {
                        return p;
                    }
                }
            } else if let Some(v) = tok.strip_prefix("--port=") {
                if let Ok(p) = v.parse::<u16>() {
                    return p;
                }
            }
        }
    }
    DEFAULT_NODE_PORT
}

fn probe_health(cfg: &crate::config::Config) -> Option<Value> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return None;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let url = format!(
        "{}/health",
        locaility_core::cli_primitives::gateway_url(cfg)
    );
    match rt.block_on(crate::http_client::get_json(&url, &[], 2.0)) {
        Ok((200..=299, v)) if v.get("status").and_then(Value::as_str) == Some("ok") => Some(v),
        _ => None,
    }
}

fn wait_health_version(cfg: &crate::config::Config, timeout_secs: u64) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while Instant::now() < deadline {
        if let Some(v) = probe_health(cfg) {
            if let Some(ver) = health_version(&v) {
                return Some(ver.to_string());
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    None
}

fn probe_node_health(port: u16) -> Option<Value> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return None;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let url = format!("http://127.0.0.1:{port}/health");
    match rt.block_on(crate::http_client::get_json(&url, &[], 2.0)) {
        Ok((200..=299, v)) if v.get("status").and_then(Value::as_str) == Some("ok") => Some(v),
        _ => None,
    }
}

fn wait_node_health_version(port: u16, timeout_secs: u64) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while Instant::now() < deadline {
        if let Some(v) = probe_node_health(port) {
            if let Some(ver) = health_version(&v) {
                return Some(ver.to_string());
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    None
}

/// Is the given target's service unit currently active?
pub fn unit_active(os: &str, target: Target, scope: Scope) -> bool {
    match os {
        "linux" => {
            let Some(unit) = unit_file_name(target) else {
                return false;
            };
            let mut args: Vec<&str> = Vec::new();
            if scope == Scope::User {
                args.push("--user");
            }
            args.extend(["is-active", "--quiet", unit]);
            run_cmd("systemctl", &args).0 == 0
        }
        "macos" => {
            let Some(label) = launchd_label(target) else {
                return false;
            };
            user_uid().is_some_and(|uid| {
                run_cmd("launchctl", &["print", &format!("gui/{uid}/{label}")]).0 == 0
            })
        }
        _ => false,
    }
}

/// Restart the given target's service unit. Returns true on success.
pub fn restart_unit(os: &str, target: Target, scope: Scope) -> bool {
    match os {
        "linux" => {
            let Some(unit) = unit_file_name(target) else {
                return false;
            };
            let mut args: Vec<&str> = Vec::new();
            if scope == Scope::User {
                args.push("--user");
            }
            args.extend(["restart", unit]);
            run_cmd("systemctl", &args).0 == 0
        }
        "macos" => {
            let Some(label) = launchd_label(target) else {
                return false;
            };
            user_uid().is_some_and(|uid| {
                run_cmd(
                    "launchctl",
                    &["kickstart", "-k", &format!("gui/{uid}/{label}")],
                )
                .0 == 0
            })
        }
        _ => false,
    }
}

/// Locate the installed node unit (user scope first, then system) and report
/// its path, scope, and active state. None when no node unit is installed.
fn node_unit_state() -> Option<(PathBuf, Scope, bool)> {
    let os = std::env::consts::OS;
    for scope in [Scope::User, Scope::System] {
        if let Some(path) = service_file_path_for(os, Target::Node, scope) {
            if path.is_file() {
                let active = unit_active(os, Target::Node, scope);
                return Some((path, scope, active));
            }
        }
    }
    None
}

type PidDaemonReloaderFn = fn(&crate::config::Config, &Path, &Path) -> Result<String, String>;

static PID_DAEMON_RELOADER: std::sync::OnceLock<PidDaemonReloaderFn> = std::sync::OnceLock::new();

/// Register the PID-managed background gateway reloader invoked when no user
/// systemd/launchd service unit is active.
pub fn register_pid_daemon_reloader(reloader: PidDaemonReloaderFn) {
    let _ = PID_DAEMON_RELOADER.set(reloader);
}

/// Restart a running local gateway after `locaility update` when the gateway is
/// running an older version and has zero active or queued requests.
fn restart_gateway_after_update(state_dir: &Path, target_version: &str, dry_run: bool) {
    let cfg_path = state_dir.join("config.json");
    let cfg = if cfg_path.is_file() {
        let Ok(c) = crate::config::Config::load(&cfg_path) else {
            return;
        };
        c
    } else {
        crate::config::Config::default()
    };
    let Some(health) = probe_health(&cfg) else {
        return;
    };
    let old = health_version(&health).unwrap_or("unknown").to_string();
    match classify_restart(&health, target_version, dry_run) {
        RestartDecision::UpToDate => {
            println!("== Gateway: running v{target_version} (up to date)");
        }
        RestartDecision::DryRun => {
            println!(
                "== Gateway: running v{old}; dry run (would restart when idle to activate v{target_version})"
            );
        }
        RestartDecision::BusyDeferred { running, queued } => {
            println!(
                "== Gateway: running v{old} ({running} active, {queued} queued); deferred restart so in-flight work finishes (run 'locaility service restart' when idle)"
            );
        }
        RestartDecision::Idle => {
            let os = std::env::consts::OS;
            if let Some(path) = service_file_path_for(os, Target::Gateway, Scope::User) {
                if path.is_file()
                    && unit_active(os, Target::Gateway, Scope::User)
                    && restart_unit(os, Target::Gateway, Scope::User)
                {
                    let new_ver =
                        wait_health_version(&cfg, 10).unwrap_or_else(|| target_version.to_string());
                    println!("== Gateway: restarted service (v{old} -> v{new_ver})");
                    return;
                }
            }
            if state_dir.join("gateway.json").is_file() {
                if let Some(reloader) = PID_DAEMON_RELOADER.get() {
                    match reloader(&cfg, &cfg_path, state_dir) {
                        Ok(_) => {
                            let new_ver = wait_health_version(&cfg, 10)
                                .unwrap_or_else(|| target_version.to_string());
                            println!("== Gateway: restarted daemon (v{old} -> v{new_ver})");
                        }
                        Err(e) => eprintln!("locaility service: gateway restart failed: {e}"),
                    }
                    return;
                }
            }
            println!(
                "== Gateway: running v{old} externally; restart process to activate v{target_version}"
            );
        }
    }
}

/// Restart a running local node worker agent after `locaility update` when it is
/// running an older version and reports zero busy slots.
fn restart_node_after_update(target_version: &str, dry_run: bool) {
    let Some((unit_path, scope, active)) = node_unit_state() else {
        return;
    };
    if !active {
        return;
    }
    let Ok(unit_text) = fs::read_to_string(&unit_path) else {
        return;
    };
    let port = node_unit_port(&unit_text);
    let Some(health) = probe_node_health(port) else {
        return;
    };
    let old = health_version(&health).unwrap_or("unknown").to_string();
    match classify_node_restart(&health, target_version, dry_run) {
        NodeRestartDecision::UpToDate => {
            println!("== Node: running v{target_version} (up to date)");
        }
        NodeRestartDecision::DryRun => {
            println!(
                "== Node: running v{old}; dry run (would restart when idle to activate v{target_version})"
            );
        }
        NodeRestartDecision::BusyDeferred { busy } => {
            println!(
                "== Node: running v{old} ({busy} busy slot(s)); deferred restart so in-flight work finishes (run 'locaility service restart --node' when idle)"
            );
        }
        NodeRestartDecision::Idle => {
            let os = std::env::consts::OS;
            if restart_unit(os, Target::Node, scope) {
                let new_ver = wait_node_health_version(port, 10)
                    .unwrap_or_else(|| target_version.to_string());
                println!("== Node: restarted service (v{old} -> v{new_ver})");
            } else {
                println!(
                    "== Node: running v{old} externally; restart process to activate v{target_version}"
                );
            }
        }
    }
}

/// Restart a running local gateway and node worker agent after `locaility
/// update`, each only when idle, so in-flight work is never interrupted.
pub fn restart_after_update_if_idle(state_dir: &Path, target_version: &str, dry_run: bool) {
    restart_gateway_after_update(state_dir, target_version, dry_run);
    restart_node_after_update(target_version, dry_run);
}
