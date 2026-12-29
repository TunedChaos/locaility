// gateway/src/node_cli/env_file.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Remote worker token env handling for `locaility node` commands.
//! Node names are validated before reaching any env key, and tokens live in a
//! private `0600` file (`~/.config/locaility/remote-node.env`) that is never
//! echoed to stdout, stderr, or MCP JSON payloads.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::cli_install::role::{env_value, generate_hex_token_32b};
use crate::kit::atomic_write_private;

const ENV_SUBDIR: &str = ".config/locaility";
const REMOTE_ENV_FILE: &str = "remote-node.env";
const MAX_NODE_NAME_LEN: usize = 64;
const RESERVED_NODE_NAME: &str = "local";

/// Trim and validate a remote node name: non-empty, not the reserved `local`,
/// at most 64 chars, no leading `-` or `.`, never `..`, and only ASCII
/// alphanumerics plus `.`, `_`, `-`.
pub fn validate_node_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("node name must not be empty".to_string());
    }
    if name.eq_ignore_ascii_case(RESERVED_NODE_NAME) {
        return Err(format!(
            "node name '{name}' is reserved for the local gateway"
        ));
    }
    if name.len() > MAX_NODE_NAME_LEN {
        return Err(format!(
            "node name must be {MAX_NODE_NAME_LEN} characters or fewer, got {}",
            name.len()
        ));
    }
    if name == ".." {
        return Err("node name '..' is not allowed".to_string());
    }
    let first = name.chars().next().unwrap_or('_');
    if first == '-' || first == '.' {
        return Err(format!(
            "node name must not start with '-' or '.', got '{name}'"
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!(
            "node name may only contain ASCII letters, digits, '.', '_' and '-', got '{name}'"
        ));
    }
    Ok(name.to_string())
}

/// Map a node name to its `LOCAILITY_NODE_TOKEN_<SUFFIX>` env key.
pub fn default_token_env_for(node_name: &str) -> String {
    let mut suffix = String::with_capacity(node_name.len());
    for c in node_name.chars() {
        if c.is_ascii_alphanumeric() {
            suffix.push(c.to_ascii_uppercase());
        } else {
            suffix.push('_');
        }
    }
    format!("LOCAILITY_NODE_TOKEN_{suffix}")
}

fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .ok_or_else(|| "cannot determine home directory (HOME is unset)".to_string())
}

/// Path of the coordinator's `~/.config/locaility/remote-node.env` secret file.
pub fn remote_node_env_path() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(ENV_SUBDIR).join(REMOTE_ENV_FILE))
}

fn check_key_value(token_env: &str, token: &str) -> Result<(), String> {
    let key = token_env.trim();
    if key.is_empty() {
        return Err("token env name must not be empty".to_string());
    }
    if key
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '=')
    {
        return Err(
            "token env name must not contain whitespace, '=', or control characters".to_string(),
        );
    }
    if token.is_empty() {
        return Err("token must not be empty".to_string());
    }
    if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("token must not contain whitespace or control characters".to_string());
    }
    Ok(())
}

fn rewrite_private(path: &Path, lines: &[String]) -> Result<(), String> {
    let mut body = lines.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    atomic_write_private(path, body.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Set `TOKEN_ENV=TOKEN` in `remote-node.env`, replacing any prior value for
/// the same key. Writes `0600` unless `dry_run`; the token is never printed.
pub fn upsert_remote_node_token(
    token_env: &str,
    token: &str,
    dry_run: bool,
) -> Result<PathBuf, String> {
    check_key_value(token_env, token)?;
    let path = remote_node_env_path()?;
    let key = token_env.trim();
    let line = format!("{key}={token}");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == line) {
        return Ok(path);
    }
    if dry_run {
        return Ok(path);
    }
    let prefix = format!("{key}=");
    let mut lines: Vec<String> = existing
        .lines()
        .map(str::to_string)
        .filter(|l| !l.trim_start().starts_with(&prefix))
        .collect();
    lines.push(line);
    rewrite_private(&path, &lines)?;
    Ok(path)
}

/// Remove `TOKEN_ENV=...` from `remote-node.env`. Returns whether a line matched.
pub fn remove_remote_node_token(token_env: &str, dry_run: bool) -> Result<bool, String> {
    let key = token_env.trim();
    if key.is_empty() {
        return Err("token env name must not be empty".to_string());
    }
    let path = remote_node_env_path()?;
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let prefix = format!("{key}=");
    let old_lines: Vec<&str> = existing.lines().collect();
    let kept: Vec<String> = old_lines
        .iter()
        .filter(|l| !l.trim_start().starts_with(&prefix))
        .map(|&s| s.to_string())
        .collect();
    if kept.len() == old_lines.len() {
        return Ok(false);
    }
    if dry_run {
        return Ok(true);
    }
    rewrite_private(&path, &kept)?;
    Ok(true)
}

/// Read the stored token for `token_env` from process env or `remote-node.env`.
pub fn read_remote_node_token(token_env: &str) -> Result<Option<String>, String> {
    let key = token_env.trim();
    if key.is_empty() {
        return Err("token env name must not be empty".to_string());
    }
    let val = crate::node_auth::resolve_node_env(key);
    if val.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(val))
}

/// Return existing token for `token_env` or generate a fresh 32-byte hex CSPRNG token.
pub fn get_or_generate_token(token_env: &str) -> Result<String, String> {
    let path = remote_node_env_path()?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if let Some(tok) = env_value(&text, token_env.trim()) {
        return Ok(tok);
    }
    generate_hex_token_32b()
}

fn parse_token_line(raw: &str) -> Result<String, String> {
    let token = raw.trim();
    if token.is_empty() {
        return Err("token must not be empty".to_string());
    }
    if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("token must not contain whitespace or control characters".to_string());
    }
    Ok(token.to_string())
}

struct EchoGuard {
    active: bool,
}

impl EchoGuard {
    #[cfg(unix)]
    fn disable() -> Self {
        let active = std::process::Command::new("stty")
            .args(["-F", "/dev/tty", "-echo"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        Self { active }
    }
    #[cfg(not(unix))]
    fn disable() -> Self {
        Self { active: false }
    }
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let _ = std::process::Command::new("stty")
            .args(["-F", "/dev/tty", "echo"])
            .status();
    }
}

fn read_stdin_token() -> Result<String, String> {
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("cannot read token from stdin: {e}"))?;
    parse_token_line(&line)
}

/// Read one token line (hidden on a Unix TTY, plain stdin otherwise).
pub fn read_token_from_tty_or_stdin() -> Result<String, String> {
    #[cfg(unix)]
    {
        if !std::io::stdin().is_terminal() {
            return read_stdin_token();
        }
        if let Ok(mut tty) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
        {
            let _ = tty.write_all(b"Enter worker bearer token: ");
            let _ = tty.flush();
            let _guard = EchoGuard::disable();
            let mut line = String::new();
            std::io::BufReader::new(&tty)
                .read_line(&mut line)
                .map_err(|e| format!("cannot read token from /dev/tty: {e}"))?;
            let _ = tty.write_all(b"\n");
            return parse_token_line(&line);
        }
        read_stdin_token()
    }
    #[cfg(not(unix))]
    {
        read_stdin_token()
    }
}
