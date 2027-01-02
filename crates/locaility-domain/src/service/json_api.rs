// crates/locaility-domain/src/service/json_api.rs
//! Structured, stdout-free service inspection and lifecycle execution for MCP
//! (`locaility_service`), so stdio JSON-RPC streams are never polluted.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::kit;

use super::{
    check_linger, default_service_user, enable_linger, enable_start, is_root, launchd_label,
    render_target_unit, resolve_bin, resolve_node_bin, run_cmd, service_file_path_for, target_name,
    unit_file_name, update_restart, user_uid, LingerState, NodeOpts, Scope, Target,
    DEFAULT_NODE_PORT,
};

pub struct ServiceJsonReq<'a> {
    pub action: &'a str,
    pub target: &'a str,
    pub scope: &'a str,
    pub port: Option<u16>,
    pub advertise_host: Option<&'a str>,
    pub allow_downloads: bool,
    pub enable_linger: bool,
    pub dry_run: bool,
}

fn linger_label() -> &'static str {
    match check_linger(None) {
        LingerState::Enabled => "enabled",
        LingerState::Disabled => "disabled",
        LingerState::Unavailable(_) => "unavailable",
    }
}

pub fn execute_service_json(req: &ServiceJsonReq<'_>, state_dir: &Path) -> Result<Value, String> {
    let os = std::env::consts::OS;
    if req.action == "linger" {
        if !req.dry_run && req.enable_linger && os == "linux" {
            let (c, o) = enable_linger(None);
            if c != 0 {
                return Err(format!("loginctl enable-linger failed: {o}"));
            }
        }
        return Ok(json!({
            "action": "linger",
            "os": os,
            "dry_run": req.dry_run,
            "linger": linger_label(),
        }));
    }

    let target = match req.target {
        "gateway" | "" => Target::Gateway,
        "node" => Target::Node,
        "all" => Target::All,
        other => {
            return Err(format!(
                "invalid target '{other}' (use gateway, node, or all)"
            ))
        }
    };
    let scope = match req.scope {
        "user" | "" => Scope::User,
        "system" => Scope::System,
        other => return Err(format!("invalid scope '{other}' (use user or system)")),
    };
    if scope == Scope::System && os != "linux" {
        return Err("system scope is only supported on Linux".to_string());
    }
    if scope == Scope::System && !req.dry_run && !is_root() && req.action != "status" {
        return Err("system scope mutations require root privileges".to_string());
    }

    let targets = match target {
        Target::All => vec![Target::Gateway, Target::Node],
        t => vec![t],
    };
    let node_opts = NodeOpts {
        port: req.port.unwrap_or(DEFAULT_NODE_PORT),
        advertise_host: req.advertise_host.map(str::to_string),
        allow_downloads: req.allow_downloads,
        ..NodeOpts::default()
    };
    let eff_user = (scope == Scope::System)
        .then(default_service_user)
        .flatten();
    let linger_str = linger_label();
    let mut units = Vec::with_capacity(targets.len());

    for t in targets {
        let Some(path) = service_file_path_for(os, t, scope) else {
            return Err(format!("no service manager for OS '{os}'"));
        };
        let t_name = target_name(t);
        match req.action {
            "status" => {
                let installed = path.is_file();
                let active = installed && update_restart::unit_active(os, t, scope);
                units.push(json!({
                    "target": t_name,
                    "path": path,
                    "installed": installed,
                    "active": active,
                }));
            }
            "install" => {
                let bin = match t {
                    Target::Gateway => resolve_bin(None, state_dir),
                    Target::Node => resolve_node_bin(None),
                    Target::All => None,
                }
                .ok_or_else(|| format!("cannot locate {t_name} binary"))?;
                let content = render_target_unit(
                    os,
                    t,
                    &bin.to_string_lossy(),
                    &state_dir.to_string_lossy(),
                    scope,
                    eff_user.as_deref(),
                    &node_opts,
                )?;
                if !req.dry_run {
                    kit::atomic_write(&path, content.as_bytes(), None)?;
                    enable_start(os, t, scope, &path)?;
                    if os == "linux" && scope == Scope::User && req.enable_linger {
                        let _ = enable_linger(None);
                    }
                    crate::setup::mark_saved_status(state_dir, "service", "configured");
                }
                units.push(json!({
                    "target": t_name,
                    "path": path,
                    "dry_run": req.dry_run,
                    "unit_preview": content,
                }));
            }
            "remove" => {
                let existed = path.is_file();
                if !req.dry_run && existed {
                    disable_stop_best_effort(os, t, scope);
                    let _ = fs::remove_file(&path);
                }
                units.push(json!({
                    "target": t_name,
                    "path": path,
                    "dry_run": req.dry_run,
                    "removed": existed,
                }));
            }
            "restart" => {
                if !path.is_file() {
                    return Err(format!(
                        "{t_name} unit is not installed ({})",
                        path.display()
                    ));
                }
                if !req.dry_run && !update_restart::restart_unit(os, t, scope) {
                    return Err(format!("failed to restart {t_name} service"));
                }
                units.push(json!({
                    "target": t_name,
                    "path": path,
                    "dry_run": req.dry_run,
                    "restarted": !req.dry_run,
                }));
            }
            other => return Err(format!("unknown action '{other}'")),
        }
    }

    Ok(json!({
        "action": req.action,
        "scope": if scope == Scope::System { "system" } else { "user" },
        "dry_run": req.dry_run,
        "linger": linger_str,
        "units": units,
    }))
}

fn disable_stop_best_effort(os: &str, t: Target, scope: Scope) {
    if os == "linux" {
        if let Some(u) = unit_file_name(t) {
            let args: Vec<&str> = if scope == Scope::User {
                vec!["--user", "disable", "--now", u]
            } else {
                vec!["disable", "--now", u]
            };
            let _ = run_cmd("systemctl", &args);
        }
        return;
    }
    if os == "macos" {
        if let (Some(l), Some(uid)) = (launchd_label(t), user_uid()) {
            let _ = run_cmd("launchctl", &["bootout", &format!("gui/{uid}/{l}")]);
        }
    }
}
