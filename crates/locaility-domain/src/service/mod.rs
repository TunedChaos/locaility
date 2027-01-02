// crates/locaility-domain/src/service/mod.rs
//! `locaility service install|remove|restart|status`: run the gateway and/or the
//! node worker agent as a background service (systemd units on Linux, launchd
//! agents on macOS). Supports `--gateway`/`--node`/`--all` targets and
//! `--user`/`--system` scopes. Rendering lives in `render`, linger probing in
//! `linger`, and post-update restart logic in `update_restart`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::kit;

mod json_api;
mod linger;
mod render;
#[cfg(test)]
mod tests;
mod update_restart;

pub use json_api::{execute_service_json, ServiceJsonReq};
pub use linger::{check_linger, enable_linger, LingerState};
pub use render::{
    launchd_label, render_launchd_plist, render_node_launchd_plist, render_node_systemd_unit,
    render_systemd_unit, service_file_path, service_file_path_for, unit_file_name, NodeOpts, Scope,
    Target, DEFAULT_NODE_PORT,
};
pub use update_restart::{register_pid_daemon_reloader, restart_after_update_if_idle};

const USAGE: &str =
    "usage: locaility service install [--dry-run] [--bin PATH] [--gateway|--node|--all]
       [--user|--system] [--service-user USER] [--enable-linger]
       [--port N] [--advertise-host HOST] [--token-env VAR] [--allow-downloads]
       | remove [--dry-run] [--gateway|--node|--all] [--user|--system]
       | restart [--gateway|--node|--all] [--user|--system]
       | status [--gateway|--node|--all] [--user|--system]
install enables and starts the unit; remove reverses it; restart restarts it;
status reports it. Targets default to --gateway, scope to --user.";

/// Parsed `locaility service` options shared by install/remove/restart/status.
struct ServiceOpts {
    target: Target,
    scope: Scope,
    service_user: Option<String>,
    enable_linger: bool,
    dry_run: bool,
    node: NodeOpts,
    bin: Option<String>,
}

fn target_name(target: Target) -> &'static str {
    match target {
        Target::Gateway => "gateway",
        Target::Node => "node",
        Target::All => "all",
    }
}

fn parse_service_opts(argv: &[String]) -> Result<ServiceOpts, String> {
    let mut opts = ServiceOpts {
        target: Target::Gateway,
        scope: Scope::User,
        service_user: None,
        enable_linger: false,
        dry_run: false,
        node: NodeOpts::default(),
        bin: None,
    };
    let mut i = 1;
    while i < argv.len() {
        let arg = &argv[i];
        let (key, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(a, b)| (a, Some(b)));
        match key {
            "--gateway" => opts.target = Target::Gateway,
            "--node" => opts.target = Target::Node,
            "--all" => opts.target = Target::All,
            "--user" => opts.scope = Scope::User,
            "--system" => opts.scope = Scope::System,
            "--enable-linger" => opts.enable_linger = true,
            "--allow-downloads" => opts.node.allow_downloads = true,
            "--dry-run" => opts.dry_run = true,
            "--service-user" => {
                opts.service_user = Some(crate::cli_kit::take_opt_val(argv, &mut i, inline, key)?)
            }
            "--port" => {
                let v = crate::cli_kit::take_opt_val(argv, &mut i, inline, key)?;
                opts.node.port = v
                    .parse::<u16>()
                    .map_err(|_| format!("--port must be a number, got '{v}'"))?;
            }
            "--advertise-host" => {
                opts.node.advertise_host =
                    Some(crate::cli_kit::take_opt_val(argv, &mut i, inline, key)?)
            }
            "--token-env" => {
                opts.node.token_env = crate::cli_kit::take_opt_val(argv, &mut i, inline, key)?
            }
            "--bin" => opts.bin = Some(crate::cli_kit::take_opt_val(argv, &mut i, inline, key)?),
            "gateway" => opts.target = Target::Gateway,
            "node" => opts.target = Target::Node,
            "all" => opts.target = Target::All,
            other => return Err(format!("unknown option {other}")),
        }
        i += 1;
    }
    Ok(opts)
}

/// Run a command and capture combined output. Returns (exit code, output).
pub fn run_cmd(program: &str, args: &[&str]) -> (i32, String) {
    match Command::new(program).args(args).output() {
        Ok(out) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            (out.status.code().unwrap_or(-1), text.trim_end().to_string())
        }
        Err(e) => (-1, format!("cannot run {program}: {e}")),
    }
}

/// The current user id as a string, for launchd domain targets.
pub fn user_uid() -> Option<String> {
    let (code, out) = run_cmd("id", &["-u"]);
    (code == 0 && !out.is_empty()).then_some(out)
}

/// True when the process is running as root (uid 0).
fn is_root() -> bool {
    user_uid().as_deref() == Some("0")
}

fn node_bin_name() -> &'static str {
    if cfg!(windows) {
        "locaility-node.exe"
    } else {
        "locaility-node"
    }
}

/// Resolve the gateway binary: --bin, then gateway.binary in the config,
/// then ~/.local/bin/locaility-gateway, then the running executable.
fn resolve_bin(bin_arg: Option<&str>, state_dir: &Path) -> Option<PathBuf> {
    if let Some(p) = bin_arg.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let cfg_bin = crate::cli_kit::load_config_json(state_dir)
        .get("gateway")
        .and_then(|g| g.get("binary"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(p) = cfg_bin {
        return Some(p);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(home).join(".local/bin/locaility-gateway");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    std::env::current_exe().ok()
}

/// Resolve the node binary: --bin, then a sibling `locaility-node` next to the
/// running executable, then ~/.local/bin/locaility-node, then the current exe.
fn resolve_node_bin(bin_arg: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = bin_arg.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let name = node_bin_name();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(home).join(".local/bin").join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    std::env::current_exe().ok()
}

pub fn cmd_service(argv: &[String], state_dir: &Path) -> i32 {
    let os = std::env::consts::OS;
    match argv.first().map(String::as_str).unwrap_or("status") {
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            0
        }
        "install" => cmd_install(argv, state_dir, os),
        "remove" => cmd_remove(argv, os),
        "restart" => cmd_restart(argv, os),
        "status" => cmd_status(argv, os),
        other => {
            eprintln!("locaility service: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}

/// Reject `--system` on unsupported OS or without root (unless dry-run).
fn check_scope(os: &str, opts: &ServiceOpts) -> Result<(), i32> {
    if opts.scope != Scope::System {
        return Ok(());
    }
    if os != "linux" {
        eprintln!("locaility service: --system is only supported on Linux");
        return Err(1);
    }
    if !opts.dry_run && !is_root() {
        eprintln!(
            "locaility service: --system requires root; run with sudo or preview with --dry-run"
        );
        return Err(1);
    }
    Ok(())
}

fn cmd_install(argv: &[String], state_dir: &Path, os: &str) -> i32 {
    let opts = match parse_service_opts(argv) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility service: {e}");
            return 2;
        }
    };
    if let Err(code) = check_scope(os, &opts) {
        return code;
    }
    let targets: Vec<Target> = match opts.target {
        Target::All => vec![Target::Gateway, Target::Node],
        t => vec![t],
    };
    let mut code = 0;
    for &target in &targets {
        let c = install_one(state_dir, os, &opts, target);
        if c != 0 && code == 0 {
            code = c;
        }
    }
    code
}

fn default_service_user() -> Option<String> {
    for var in ["SUDO_USER", "USER"] {
        if let Ok(u) = std::env::var(var) {
            let trimmed = u.trim();
            if !trimmed.is_empty() && trimmed != "root" {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub(super) fn render_target_unit(
    os: &str,
    target: Target,
    bin: &str,
    state_dir: &str,
    scope: Scope,
    effective_user: Option<&str>,
    node: &NodeOpts,
) -> Result<String, String> {
    match (os, target) {
        ("linux", Target::Gateway) => {
            Ok(render_systemd_unit(bin, state_dir, scope, effective_user))
        }
        ("linux", Target::Node) => Ok(render_node_systemd_unit(
            bin,
            state_dir,
            scope,
            effective_user,
            node,
        )),
        ("macos", Target::Gateway) => Ok(render_launchd_plist(bin, state_dir)),
        ("macos", Target::Node) => Ok(render_node_launchd_plist(bin, state_dir, node)),
        _ => Err(format!("unsupported OS '{os}'")),
    }
}

fn install_one(state_dir: &Path, os: &str, opts: &ServiceOpts, target: Target) -> i32 {
    let bin = match target {
        Target::Gateway => resolve_bin(opts.bin.as_deref(), state_dir),
        Target::Node => resolve_node_bin(opts.bin.as_deref()),
        Target::All => return 2,
    };
    let Some(bin) = bin else {
        eprintln!(
            "locaility service: cannot locate the {} binary; pass --bin PATH",
            target_name(target)
        );
        return 2;
    };
    let Some(path) = service_file_path_for(os, target, opts.scope) else {
        eprintln!("locaility service: no service manager for OS '{os}'");
        return 1;
    };
    let effective_user = opts.service_user.clone().or_else(|| {
        (opts.scope == Scope::System)
            .then(default_service_user)
            .flatten()
    });
    let Ok(content) = render_target_unit(
        os,
        target,
        &bin.to_string_lossy(),
        &state_dir.to_string_lossy(),
        opts.scope,
        effective_user.as_deref(),
        &opts.node,
    ) else {
        unreachable!("service_file_path already rejected '{os}'");
    };
    if opts.dry_run {
        println!("# dry-run: would write {}", path.display());
        print!("{content}");
        return 0;
    }
    if let Err(e) = kit::atomic_write(&path, content.as_bytes(), None) {
        eprintln!("locaility service: {e}");
        return 1;
    }
    println!("wrote {}", path.display());
    if let Err(e) = enable_start(os, target, opts.scope, &path) {
        eprintln!("locaility service: {e}");
        return 1;
    }
    println!(
        "enabled and started {}",
        unit_file_name(target).unwrap_or(target_name(target))
    );
    if os == "linux" && opts.scope == Scope::User {
        handle_linger(opts);
    }
    crate::setup::mark_saved_status(state_dir, "service", "configured");
    0
}

/// Enable linger when requested, then warn if it is still disabled.
fn handle_linger(opts: &ServiceOpts) {
    if opts.enable_linger {
        let (code, out) = enable_linger(None);
        if code != 0 {
            eprintln!("locaility service: loginctl enable-linger failed: {out}");
        }
    }
    match check_linger(None) {
        LingerState::Disabled => eprintln!(
            "locaility service: warning: user linger is disabled; the service will only run while you are logged in. Run: loginctl enable-linger"
        ),
        LingerState::Unavailable(_) => {}
        LingerState::Enabled => {}
    }
}

/// Enable and start the installed unit. Returns Err with a user-facing reason.
fn enable_start(os: &str, target: Target, scope: Scope, path: &Path) -> Result<(), String> {
    match os {
        "linux" => {
            let unit = unit_file_name(target).ok_or_else(|| "no unit name".to_string())?;
            let user = scope == Scope::User;
            let (c, o) = if user {
                run_cmd("systemctl", &["--user", "daemon-reload"])
            } else {
                run_cmd("systemctl", &["daemon-reload"])
            };
            if c != 0 {
                return Err(format!("systemctl daemon-reload failed:\n{o}"));
            }
            let (c, o) = if user {
                run_cmd("systemctl", &["--user", "enable", "--now", unit])
            } else {
                run_cmd("systemctl", &["enable", "--now", unit])
            };
            if c != 0 {
                return Err(format!("systemctl enable --now failed:\n{o}"));
            }
            Ok(())
        }
        "macos" => {
            let label = launchd_label(target).ok_or_else(|| "no launchd label".to_string())?;
            let uid =
                user_uid().ok_or_else(|| "cannot determine uid (id -u failed)".to_string())?;
            let domain = format!("gui/{uid}");
            let boot_target = format!("{domain}/{label}");
            let _ = run_cmd("launchctl", &["bootout", &boot_target]);
            let plist = path.to_string_lossy();
            let (c, o) = run_cmd("launchctl", &["bootstrap", &domain, &plist]);
            if c != 0 {
                return Err(format!("launchctl bootstrap failed:\n{o}"));
            }
            Ok(())
        }
        _ => Err(format!("no service manager for OS '{os}'")),
    }
}

fn cmd_remove(argv: &[String], os: &str) -> i32 {
    let opts = match parse_service_opts(argv) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility service: {e}");
            return 2;
        }
    };
    if let Err(code) = check_scope(os, &opts) {
        return code;
    }
    let targets: Vec<Target> = match opts.target {
        Target::All => vec![Target::Gateway, Target::Node],
        t => vec![t],
    };
    let mut code = 0;
    for &target in &targets {
        let c = remove_one(os, &opts, target);
        if c != 0 && code == 0 {
            code = c;
        }
    }
    code
}

fn remove_one(os: &str, opts: &ServiceOpts, target: Target) -> i32 {
    let Some(path) = service_file_path_for(os, target, opts.scope) else {
        eprintln!("locaility service: no service manager for OS '{os}'");
        return 1;
    };
    if opts.dry_run {
        println!("# dry-run: would remove {}", path.display());
        return 0;
    }
    match os {
        "linux" => {
            let Some(unit) = unit_file_name(target) else {
                return 1;
            };
            let user = opts.scope == Scope::User;
            let (c, o) = if user {
                run_cmd("systemctl", &["--user", "disable", "--now", unit])
            } else {
                run_cmd("systemctl", &["disable", "--now", unit])
            };
            if c != 0 {
                eprintln!("locaility service: systemctl disable failed:\n{o}");
            }
            let _ = if user {
                run_cmd("systemctl", &["--user", "daemon-reload"])
            } else {
                run_cmd("systemctl", &["daemon-reload"])
            };
        }
        "macos" => {
            if let (Some(label), Some(uid)) = (launchd_label(target), user_uid()) {
                let _ = run_cmd("launchctl", &["bootout", &format!("gui/{uid}/{label}")]);
            }
        }
        _ => {}
    }
    match fs::remove_file(&path) {
        Ok(()) => println!("removed {}", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("not installed ({})", path.display());
        }
        Err(e) => {
            eprintln!("locaility service: cannot remove {}: {e}", path.display());
            return 1;
        }
    }
    0
}

fn cmd_restart(argv: &[String], os: &str) -> i32 {
    let opts = match parse_service_opts(argv) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility service: {e}");
            return 2;
        }
    };
    if let Err(code) = check_scope(os, &opts) {
        return code;
    }
    let targets: Vec<Target> = match opts.target {
        Target::All => vec![Target::Gateway, Target::Node],
        t => vec![t],
    };
    let mut code = 0;
    for &target in &targets {
        let c = restart_one(os, &opts, target);
        if c != 0 && code == 0 {
            code = c;
        }
    }
    code
}

fn restart_one(os: &str, opts: &ServiceOpts, target: Target) -> i32 {
    let Some(path) = service_file_path_for(os, target, opts.scope) else {
        eprintln!("locaility service: no service manager for OS '{os}'");
        return 1;
    };
    if !path.is_file() {
        eprintln!("locaility service: not installed ({})", path.display());
        return 3;
    }
    if !update_restart::restart_unit(os, target, opts.scope) {
        eprintln!("locaility service: restart failed");
        return 1;
    }
    println!(
        "restarted {}",
        unit_file_name(target).unwrap_or(target_name(target))
    );
    0
}

fn cmd_status(argv: &[String], os: &str) -> i32 {
    let opts = match parse_service_opts(argv) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("locaility service: {e}");
            return 2;
        }
    };
    let targets: Vec<Target> = match opts.target {
        Target::All => vec![Target::Gateway, Target::Node],
        t => vec![t],
    };
    let mut code = 0;
    for &target in &targets {
        let c = status_one(os, &opts, target);
        if c != 0 && code == 0 {
            code = c;
        }
    }
    if os == "linux" && opts.scope == Scope::User {
        print_linger_status();
    }
    code
}

fn status_one(os: &str, opts: &ServiceOpts, target: Target) -> i32 {
    let Some(path) = service_file_path_for(os, target, opts.scope) else {
        eprintln!("locaility service: no service manager for OS '{os}'");
        return 1;
    };
    let installed = path.is_file();
    let label = if installed {
        "installed"
    } else {
        "not installed"
    };
    let unit = unit_file_name(target).unwrap_or(target_name(target));
    println!("service file: {} ({label})", path.display());
    let (code, out) = match (os, opts.scope) {
        ("linux", Scope::User) => run_cmd(
            "systemctl",
            &["--user", "status", unit, "--no-pager", "--full"],
        ),
        ("linux", Scope::System) => run_cmd("systemctl", &["status", unit, "--no-pager", "--full"]),
        ("macos", Scope::User) => match (launchd_label(target), user_uid()) {
            (Some(l), Some(uid)) => run_cmd("launchctl", &["print", &format!("gui/{uid}/{l}")]),
            _ => (-1, "cannot determine uid (id -u failed)".to_string()),
        },
        _ => return 1,
    };
    if !out.is_empty() {
        println!("{out}");
    }
    if !installed {
        return 3;
    }
    code
}

/// Print the linger state of the current user (Linux user scope only).
fn print_linger_status() {
    match check_linger(None) {
        LingerState::Enabled => println!("linger: enabled"),
        LingerState::Disabled => println!(
            "linger: disabled; run: loginctl enable-linger (so the service runs without a login session)"
        ),
        LingerState::Unavailable(_) => println!("linger: unavailable (loginctl not found)"),
    }
}
