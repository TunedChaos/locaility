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
