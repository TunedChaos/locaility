// crates/locaility-core/src/cli_primitives.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Leaf CLI option parsing, interactive prompt, raw `config.json` loading,
//! and local gateway HTTP reachability helpers shared across domain and CLI crates.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::config::Config;
use crate::http_client;

/// Extract `--flag VALUE` or `--flag=VALUE` from an argv slice.
pub fn take_opt_val(
    argv: &[String],
    i: &mut usize,
    inline: Option<&str>,
    flag: &str,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    *i += 1;
    argv.get(*i)
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value"))
}

/// Load `<state_dir>/config.json` as a raw JSON object, defaulting to `{}` when
/// absent or malformed.
pub fn load_config_json(state_dir: &Path) -> Value {
    let p = state_dir.join("config.json");
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Value| v.is_object())
        .unwrap_or_else(|| json!({}))
}

/// Prompt interactively on stdin when attached to a terminal; return `default`
/// on non-interactive stdin, EOF, or blank input.
pub fn prompt_line(prompt: &str, default: &str) -> String {
    if !io::stdin().is_terminal() {
        return default.to_string();
    }
    print!("{prompt} [{default}]: ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return default.to_string();
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Resolve the active gateway base URL (`LOCAILITY_GATEWAY_URL` override or
/// `http://<host>:<port>` from `cfg.gateway`).
pub fn gateway_url(cfg: &Config) -> String {
    if let Ok(env) = std::env::var("LOCAILITY_GATEWAY_URL") {
        let trimmed = env.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    format!("http://{}:{}", cfg.gateway.host, cfg.gateway.port)
}

/// Build optional `Authorization: Bearer <token>` headers for `/admin/*` calls.
pub fn admin_headers(cfg: &Config) -> Vec<(&'static str, String)> {
    http_client::bearer_headers(&cfg.gateway.admin_token_env)
}

/// Return true when `GET <gateway_url>/health` responds 2xx with `{"status":"ok"}`.
pub async fn gateway_is_up(cfg: &Config) -> bool {
    let url = format!("{}/health", gateway_url(cfg));
    matches!(
        http_client::get_json(&url, &[], 2.0).await,
        Ok((200..=299, v)) if v.get("status").and_then(Value::as_str) == Some("ok")
    )
}

/// Multi-call dispatch by executable basename (`argv[0]`) or explicit subcommand.
/// Returns `(mode, skip_first_arg)`.
pub fn dispatch_mode(argv0: &str, first_arg: Option<&str>) -> (&'static str, bool) {
    if first_arg == Some("__tts-serve") {
        return ("tts_serve", true);
    }
    if first_arg == Some("__tool-media-serve") {
        return ("tool_media_serve", true);
    }
    let base = Path::new(argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(argv0);
    let base = base.strip_suffix(".exe").unwrap_or(base);
    match base {
        "locaility" => return ("kit", false),
        "locaility-node" => return ("node", false),
        "llm-use" => return ("use", false),
        "llm-ask" => return ("ask", false),
        "llm-find" => return ("find", false),
        "locaility-mcp" => return ("mcp", false),
        "pre-push" => return ("pre_push", false),
        _ => {}
    }
    match first_arg {
        Some("kit" | "locaility") => ("kit", true),
        Some(
            "detect" | "plan" | "rules" | "hook" | "hooks" | "install" | "update" | "version"
            | "--version" | "update-check" | "service" | "harness" | "doctor" | "setup" | "bench"
            | "review-packet" | "monitor" | "energy" | "completions" | "configure" | "credits"
            | "release-notes" | "profile",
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

pub fn gateway_worker_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(2, 4))
        .unwrap_or(2)
}

pub fn default_state_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("LOCAILITY_STATE").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(dir).join("locaility");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_default();
    std::path::PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("locaility")
}
