// gateway/src/service.rs
//! `locaility service install|remove|restart|status`: run the gateway as a background
//! service (systemd user units on Linux, launchd agents on macOS). User-scoped:
//! no sudo, no system paths.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::kit;

const UNIT_NAME: &str = "locaility-gateway.service";
const LAUNCHD_LABEL: &str = "com.locaility.gateway";

const USAGE: &str = "usage: locaility service install [--dry-run] [--bin PATH]
       | remove [--dry-run] | restart | status
install enables and starts the user unit; remove reverses it;
restart restarts the installed user unit.";

/// Pure: render the systemd user unit that runs the gateway.
pub(crate) fn render_systemd_unit(bin: &str, state_dir: &str) -> String {
    format!(
        "[Unit]
Description=LocAIlity gateway (local model router)

[Service]
Type=simple
ExecStart={bin} --state-dir {state_dir}
Restart=on-failure
RestartSec=3
Nice=5

[Install]
WantedBy=default.target
"
    )
}

/// Pure: render the launchd user agent plist that runs the gateway.
pub(crate) fn render_launchd_plist(bin: &str, state_dir: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{bin}</string>
		<string>--state-dir</string>
		<string>{state_dir}</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#,
        label = LAUNCHD_LABEL,
        bin = xml_escape(bin),
        state_dir = xml_escape(state_dir),
        log = xml_escape(&format!("{state_dir}/gateway.log")),
    )
}

/// XML text escaping for plist values (& first, then < and >).
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Pure: the service file path for an OS ("linux" or "macos"), None elsewhere.
pub(crate) fn service_file_path(os: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())?;
    let home = PathBuf::from(home);
    match os {
        "linux" => Some(home.join(".config/systemd/user").join(UNIT_NAME)),
        "macos" => Some(
            home.join("Library/LaunchAgents")
                .join(format!("{LAUNCHD_LABEL}.plist")),
        ),
        _ => None,
    }
}

/// Resolve the gateway binary: --bin, then gateway.binary in the config,
/// then ~/.local/bin/locaility-gateway, then the running executable.
fn resolve_bin(argv: &[String], state_dir: &Path) -> Option<PathBuf> {
    if let Some(p) = argv.iter().find_map(|a| a.strip_prefix("--bin=")) {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    if let Some(pos) = argv.iter().position(|a| a == "--bin") {
        if let Some(p) = argv.get(pos + 1).filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(p));
        }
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

/// Run a command and capture combined output. Returns (exit code, output).
fn run_cmd(program: &str, args: &[&str]) -> (i32, String) {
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
fn user_uid() -> Option<String> {
    let (code, out) = run_cmd("id", &["-u"]);
    (code == 0 && !out.is_empty()).then_some(out)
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
        "restart" => cmd_restart(os),
        "status" => cmd_status(os),
        other => {
            eprintln!("locaility service: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}

fn cmd_install(argv: &[String], state_dir: &Path, os: &str) -> i32 {
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let Some(bin) = resolve_bin(argv, state_dir) else {
        eprintln!("locaility service: cannot locate the locaility-gateway binary; pass --bin PATH");
        return 2;
    };
    let Some(path) = service_file_path(os) else {
        eprintln!("locaility service: no service manager for OS '{os}'");
        return 1;
    };
    let content = match os {
        "linux" => render_systemd_unit(&bin.to_string_lossy(), &state_dir.to_string_lossy()),
        "macos" => render_launchd_plist(&bin.to_string_lossy(), &state_dir.to_string_lossy()),
        _ => unreachable!("service_file_path already rejected '{os}'"),
    };
    if dry_run {
        println!("# dry-run: would write {}", path.display());
        print!("{content}");
        return 0;
    }
    if let Err(e) = kit::atomic_write(&path, content.as_bytes(), None) {
        eprintln!("locaility service: {e}");
        return 1;
    }
    println!("wrote {}", path.display());
    match os {
        "linux" => {
            let (code, out) = run_cmd("systemctl", &["--user", "daemon-reload"]);
            if code != 0 {
                eprintln!("locaility service: systemctl daemon-reload failed:\n{out}");
                return 1;
            }
            let (code, out) = run_cmd("systemctl", &["--user", "enable", "--now", UNIT_NAME]);
            if code != 0 {
                eprintln!("locaility service: systemctl enable --now failed:\n{out}");
                return 1;
            }
            println!("enabled and started {UNIT_NAME}");
            crate::setup::mark_saved_status(state_dir, "service", "configured");
            0
        }
        "macos" => {
            let Some(uid) = user_uid() else {
                eprintln!("locaility service: cannot determine uid (id -u failed)");
                return 1;
            };
            let domain = format!("gui/{uid}");
            let target = format!("{domain}/{LAUNCHD_LABEL}");
            let _ = run_cmd("launchctl", &["bootout", &target]);
            let plist = path.to_string_lossy();
            let (code, out) = run_cmd("launchctl", &["bootstrap", &domain, &plist]);
            if code != 0 {
                eprintln!("locaility service: launchctl bootstrap failed:\n{out}");
                return 1;
            }
            println!("bootstrapped {LAUNCHD_LABEL}");
            crate::setup::mark_saved_status(state_dir, "service", "configured");
            0
        }
        _ => unreachable!("service_file_path already rejected '{os}'"),
    }
}

fn cmd_remove(argv: &[String], os: &str) -> i32 {
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let Some(path) = service_file_path(os) else {
        eprintln!("locaility service: no service manager for OS '{os}'");
        return 1;
    };
    if dry_run {
        println!("# dry-run: would remove {}", path.display());
        return 0;
    }
    match os {
        "linux" => {
            let (code, out) = run_cmd("systemctl", &["--user", "disable", "--now", UNIT_NAME]);
            if code != 0 {
                eprintln!("locaility service: systemctl disable failed:\n{out}");
            }
            let _ = run_cmd("systemctl", &["--user", "daemon-reload"]);
        }
        "macos" => {
            if let Some(uid) = user_uid() {
                let target = format!("gui/{uid}/{LAUNCHD_LABEL}");
                let _ = run_cmd("launchctl", &["bootout", &target]);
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

fn cmd_status(os: &str) -> i32 {
    let Some(path) = service_file_path(os) else {
        eprintln!("locaility service: no service manager for OS '{os}'");
        return 1;
    };
    let installed = path.is_file();
    let label = if installed {
        "installed"
    } else {
        "not installed"
    };
    println!("service file: {} ({label})", path.display());
    let (code, out) = match os {
        "linux" => run_cmd(
            "systemctl",
            &["--user", "status", UNIT_NAME, "--no-pager", "--full"],
        ),
        "macos" => match user_uid() {
            Some(uid) => run_cmd(
                "launchctl",
                &["print", &format!("gui/{uid}/{LAUNCHD_LABEL}")],
            ),
            None => (-1, "cannot determine uid (id -u failed)".to_string()),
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

fn cmd_restart(os: &str) -> i32 {
    let Some(path) = service_file_path(os) else {
        eprintln!("locaility service: no service manager for OS '{os}'");
        return 1;
    };
    if !path.is_file() {
        eprintln!("locaility service: not installed ({})", path.display());
        return 3;
    }
    let (code, out, label) = match os {
        "linux" => {
            let (c, o) = run_cmd("systemctl", &["--user", "restart", UNIT_NAME]);
            (c, o, UNIT_NAME)
        }
        "macos" => match user_uid() {
            Some(uid) => {
                let (c, o) = run_cmd(
                    "launchctl",
                    &["kickstart", "-k", &format!("gui/{uid}/{LAUNCHD_LABEL}")],
                );
                (c, o, LAUNCHD_LABEL)
            }
            None => (
                -1,
                "cannot determine uid (id -u failed)".to_string(),
                LAUNCHD_LABEL,
            ),
        },
        _ => return 1,
    };
    if code != 0 {
        eprintln!("locaility service: restart failed:\n{out}");
        return 1;
    }
    println!("restarted {label}");
    0
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestartDecision {
    UpToDate,
    DryRun,
    BusyDeferred { running: u64, queued: u64 },
    Idle,
}

pub(crate) fn health_version(health: &Value) -> Option<&str> {
    health.get("version").and_then(Value::as_str)
}

pub(crate) fn classify_restart(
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

fn probe_health(cfg: &crate::config::Config) -> Option<Value> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return None;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let url = format!("{}/health", crate::cli_use::gateway_url(cfg));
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

fn service_active(os: &str) -> bool {
    match os {
        "linux" => run_cmd("systemctl", &["--user", "is-active", "--quiet", UNIT_NAME]).0 == 0,
        "macos" => user_uid().is_some_and(|uid| {
            run_cmd(
                "launchctl",
                &["print", &format!("gui/{uid}/{LAUNCHD_LABEL}")],
            )
            .0 == 0
        }),
        _ => false,
    }
}

fn restart_service_unit(os: &str) -> bool {
    match os {
        "linux" => run_cmd("systemctl", &["--user", "restart", UNIT_NAME]).0 == 0,
        "macos" => user_uid().is_some_and(|uid| {
            run_cmd(
                "launchctl",
                &["kickstart", "-k", &format!("gui/{uid}/{LAUNCHD_LABEL}")],
            )
            .0 == 0
        }),
        _ => false,
    }
}

/// Restart a running local gateway after `locaility update` when the gateway is
/// running an older version and has zero active or queued requests.
pub fn restart_after_update_if_idle(state_dir: &Path, target_version: &str, dry_run: bool) {
    let cfg_path = state_dir.join("config.json");
    let Ok(cfg) = crate::cli_use::gw::load_view_config(&cfg_path, true) else {
        return;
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
            if let Some(path) = service_file_path(os) {
                if path.is_file() && service_active(os) && restart_service_unit(os) {
                    let new_ver =
                        wait_health_version(&cfg, 10).unwrap_or_else(|| target_version.to_string());
                    println!("== Gateway: restarted service (v{old} -> v{new_ver})");
                    return;
                }
            }
            if state_dir.join("gateway.json").is_file() {
                crate::cli_use::gw::stop_gateway_daemon(state_dir);
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    match rt.block_on(crate::cli_use::start_gateway_daemon(
                        &cfg, &cfg_path, state_dir,
                    )) {
                        Ok(_) => {
                            let new_ver = wait_health_version(&cfg, 10)
                                .unwrap_or_else(|| target_version.to_string());
                            println!("== Gateway: restarted daemon (v{old} -> v{new_ver})");
                        }
                        Err(e) => eprintln!("locaility service: gateway restart failed: {e}"),
                    }
                }
                return;
            }
            println!(
                "== Gateway: running v{old} externally; restart process to activate v{target_version}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_systemd_unit() {
        let unit = render_systemd_unit("/opt/bin/locaility-gateway", "/var/lib/locaility");
        assert!(unit.contains("[Unit]"));
        assert!(
            unit.contains("ExecStart=/opt/bin/locaility-gateway --state-dir /var/lib/locaility")
        );
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn renders_launchd_plist_with_escaping() {
        let plist = render_launchd_plist("/opt/bin/locaility-gateway", "/var/lib/locaility-mac");
        assert!(plist.starts_with("<?xml"));
        assert!(plist.contains(&format!("<string>{LAUNCHD_LABEL}</string>")));
        assert!(plist.contains("<string>--state-dir</string>"));
        assert!(plist.contains("</plist>"));
        let escaped = render_launchd_plist("/a&b/c", "/d<e");
        assert!(escaped.contains("/a&amp;b/c"));
        assert!(escaped.contains("/d&lt;e"));
    }

    #[test]
    fn dry_run_writes_nothing() {
        let _lock = crate::kit::test_env::lock_env();
        // Point HOME and USERPROFILE at a unique scratch dir so the real user
        // unit directory is never touched, then check nothing was written.
        let dir = crate::kit::test_env::unique_temp_dir("locaility-service-dryrun-test");
        {
            let _home = crate::kit::test_env::EnvGuard::set("HOME", &dir);
            let _profile = crate::kit::test_env::EnvGuard::set("USERPROFILE", &dir);
            let state = Path::new("/nonexistent-state");
            let argv = args(&["install", "--dry-run", "--bin", "/nonexistent/bin"]);
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                assert_eq!(cmd_service(&argv, state), 0);
                let argv = args(&["remove", "--dry-run"]);
                assert_eq!(cmd_service(&argv, state), 0);
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                // Windows has no service manager: install and remove must fail
                // with code 1 and still write nothing.
                assert_eq!(cmd_service(&argv, state), 1);
                let argv = args(&["remove", "--dry-run"]);
                assert_eq!(cmd_service(&argv, state), 1);
            }
        }
        let written: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert!(written.is_empty(), "dry-run wrote files: {written:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|&s| s.to_string()).collect()
    }

    #[test]
    fn classify_restart_covers_up_to_date_dry_run_busy_and_idle() {
        use serde_json::json;

        let same = json!({"status": "ok", "version": "0.11.3", "running": 0, "queued": 0});
        assert_eq!(
            classify_restart(&same, "0.11.3", false),
            RestartDecision::UpToDate
        );
        assert_eq!(
            classify_restart(&same, "0.11.3", true),
            RestartDecision::UpToDate
        );

        let old_idle = json!({"status": "ok", "version": "0.10.10", "running": 0, "queued": 0});
        assert_eq!(
            classify_restart(&old_idle, "0.11.3", true),
            RestartDecision::DryRun
        );
        assert_eq!(
            classify_restart(&old_idle, "0.11.3", false),
            RestartDecision::Idle
        );

        let busy_run = json!({"status": "ok", "version": "0.10.10", "running": 1, "queued": 0});
        assert_eq!(
            classify_restart(&busy_run, "0.11.3", false),
            RestartDecision::BusyDeferred {
                running: 1,
                queued: 0
            }
        );

        let busy_q = json!({"status": "ok", "version": "0.10.10", "running": 0, "queued": 2});
        assert_eq!(
            classify_restart(&busy_q, "0.11.3", false),
            RestartDecision::BusyDeferred {
                running: 0,
                queued: 2
            }
        );
    }

    #[test]
    fn restart_subcommand_returns_3_when_unit_not_installed() {
        let _lock = crate::kit::test_env::lock_env();
        let dir = crate::kit::test_env::unique_temp_dir("locaility-service-restart-test");
        {
            let _home = crate::kit::test_env::EnvGuard::set("HOME", &dir);
            let _profile = crate::kit::test_env::EnvGuard::set("USERPROFILE", &dir);
            let state = Path::new("/nonexistent-state");
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            assert_eq!(cmd_service(&args(&["restart"]), state), 3);
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            assert_eq!(cmd_service(&args(&["restart"]), state), 1);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
