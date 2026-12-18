// gateway/src/service.rs
//! `locaility service install|remove|status`: run the gateway as a background
//! service (systemd user units on Linux, launchd agents on macOS). User-scoped:
//! no sudo, no system paths.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::kit;

const UNIT_NAME: &str = "locaility-gateway.service";
const LAUNCHD_LABEL: &str = "com.locaility.gateway";

const USAGE: &str = "usage: locaility service install [--dry-run] [--bin PATH]
       | remove [--dry-run] | status
install enables and starts the user unit; remove reverses it.";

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
}
