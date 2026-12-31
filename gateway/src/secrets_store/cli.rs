// gateway/src/secrets_store/cli.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI entry point for `locaility secret <list|set|delete|backends>`.
//! Write-only by design: never prints stored secret values, lengths, or
//! prefixes, and refuses `--value` argv flags so secrets never leak via `ps`.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;

use serde_json::json;

use super::{delete_secret, detect_backends, list_secret_names, set_secret, validate_secret_name};

const SECRET_USAGE: &str = "usage: locaility secret <list|set|delete|backends> [options]

Write-only OS-keyring-first blind secrets store (OS Keyring first, 0600 local vault fallback).
Stored values are never written to config.json and never exposed to AI agents or list outputs.
OS sudo/root passwords are never persisted (one-time human input only).

Commands:
  locaility secret list [--json]            list stored secret names and backends (never values)
  locaility secret set <NAME> [--stdin]     prompt silently (!ECHO) or read one line from stdin
  locaility secret delete <NAME> [--json]   delete a stored secret from keyring and local vault
  locaility secret backends [--json]        show detected OS keyring availability and vault path";

#[cfg(unix)]
struct NoEchoGuard {
    fd: i32,
    orig: libc::termios,
    active: bool,
}

#[cfg(unix)]
impl NoEchoGuard {
    fn disable_stdin_echo() -> Self {
        let fd = libc::STDIN_FILENO;
        // SAFETY: zeroed termios initialized by tcgetattr on STDIN_FILENO when valid TTY.
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: tcgetattr reads terminal attributes for fd into orig.
        if unsafe { libc::tcgetattr(fd, &mut orig) } != 0 {
            return Self {
                fd,
                orig,
                active: false,
            };
        }
        let mut next = orig;
        next.c_lflag &= !libc::ECHO;
        // SAFETY: tcsetattr applies modified termios with ECHO cleared.
        let ok = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &next) } == 0;
        Self {
            fd,
            orig,
            active: ok,
        }
    }
}

#[cfg(unix)]
impl Drop for NoEchoGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: restores original termios saved by tcgetattr.
            unsafe {
                let _ = libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
            }
        }
    }
}

fn read_secret_interactive_or_stdin(name: &str, from_stdin: bool) -> Result<String, String> {
    if from_stdin {
        let mut line = String::new();
        io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| format!("failed reading stdin: {e}"))?;
        return Ok(line.trim_end_matches(&['\r', '\n'][..]).to_string());
    }
    if !io::stdin().is_terminal() {
        return Err(
            "stdin is not a terminal; pass --stdin to pipe a secret value safely".to_string(),
        );
    }
    eprint!("Enter secret value for {name} (input hidden): ");
    let _ = io::stderr().flush();
    #[cfg(unix)]
    let _guard = NoEchoGuard::disable_stdin_echo();
    let mut line = String::new();
    let res = io::stdin().lock().read_line(&mut line);
    eprintln!();
    res.map_err(|e| format!("failed reading secret input: {e}"))?;
    Ok(line.trim_end_matches(&['\r', '\n'][..]).to_string())
}

pub fn cmd_secret(argv: &[String], state_dir: &Path) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{SECRET_USAGE}");
        return 0;
    }
    let as_json = argv.iter().any(|a| a == "--json");
    match argv[0].as_str() {
        "list" => {
            let items = list_secret_names(state_dir);
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"secrets": items})).unwrap_or_default()
                );
            } else if items.is_empty() {
                println!("(no secrets stored; set one with: locaility secret set <NAME>)");
            } else {
                println!("{:<32} {:<18} UPDATED_EPOCH", "NAME", "BACKEND");
                for m in items {
                    println!(
                        "{:<32} {:<18} {}",
                        m.name,
                        m.backend.as_str(),
                        m.updated_at_epoch
                    );
                }
            }
            0
        }
        "backends" => {
            let info = detect_backends(state_dir);
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&info).unwrap_or_default()
                );
            } else {
                println!(
                    "preferred: {}\nos_keyring_available: {} ({})\nlocal_vault_path: {}",
                    info.preferred.as_str(),
                    info.os_keyring_available,
                    info.os_keyring_tool.as_deref().unwrap_or("none"),
                    info.local_vault_path
                );
            }
            0
        }
        "set" => {
            let mut target_name: Option<&str> = None;
            let mut from_stdin = false;
            for arg in &argv[1..] {
                if arg == "--json" {
                    continue;
                }
                if arg == "--stdin" {
                    from_stdin = true;
                    continue;
                }
                if arg == "--value"
                    || arg == "-v"
                    || arg.starts_with("--value=")
                    || arg.contains('=')
                {
                    eprintln!(
                        "locaility secret set: inline --value / KEY=VAL flags are rejected to prevent process-table (ps) leakage; omit --value for hidden TTY prompt or pass --stdin"
                    );
                    return 2;
                }
                if arg.starts_with('-') {
                    eprintln!("locaility secret set: unknown flag '{arg}'");
                    return 2;
                }
                if target_name.is_some() {
                    eprintln!(
                        "locaility secret set: unexpected extra positional argument (never pass secret values on the command line)"
                    );
                    return 2;
                }
                target_name = Some(arg.as_str());
            }
            let Some(raw_name) = target_name else {
                eprintln!("locaility secret set: missing <NAME>\n{SECRET_USAGE}");
                return 2;
            };
            let clean_name = match validate_secret_name(raw_name) {
                Ok(n) => n,
                Err(e) => {
                    eprintln!("locaility secret set: {e}");
                    return 2;
                }
            };
            let secret_val = match read_secret_interactive_or_stdin(&clean_name, from_stdin) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("locaility secret set: {e}");
                    return 2;
                }
            };
            match set_secret(state_dir, &clean_name, &secret_val) {
                Ok(meta) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"ok": true, "secret": meta}))
                                .unwrap_or_default()
                        );
                    } else {
                        println!(
                            "stored secret '{}' in {}",
                            meta.name,
                            meta.backend.as_str()
                        );
                    }
                    0
                }
                Err(e) => {
                    eprintln!("locaility secret set: {e}");
                    1
                }
            }
        }
        "delete" | "rm" | "remove" => {
            let target_name = argv[1..]
                .iter()
                .find(|a| !a.starts_with('-'))
                .map(String::as_str);
            let Some(raw_name) = target_name else {
                eprintln!("locaility secret delete: missing <NAME>");
                return 2;
            };
            match delete_secret(state_dir, raw_name) {
                Ok(removed) => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(
                                &json!({"ok": true, "name": raw_name.trim(), "deleted": removed})
                            )
                            .unwrap_or_default()
                        );
                    } else if removed {
                        println!("deleted secret '{}'", raw_name.trim());
                    } else {
                        println!("secret '{}' was not stored", raw_name.trim());
                    }
                    0
                }
                Err(e) => {
                    eprintln!("locaility secret delete: {e}");
                    2
                }
            }
        }
        other => {
            eprintln!("locaility secret: unknown subcommand '{other}'\n{SECRET_USAGE}");
            2
        }
    }
}
