// crates/locaility-cli/src/mcp/tools_ops.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unload, in-flight abort, and sliced error-log helpers for `crate::mcp::tools`.

use std::path::Path;

use serde_json::{json, Value};

use super::{tool_err, tool_ok};
use crate::cli_run::default_log_path;
use crate::cli_use::{admin_headers, gateway_is_up, gateway_url};
use crate::config::Config;
use crate::error_slice;
use crate::http_client;
use crate::runtime::{self, NativeRuntime};

/// Largest tail of a log file that `locaility_log_errors` reads (2 MiB).
const LOG_ERRORS_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Tail lines included when the log holds no error lines.
const LOG_ERRORS_TAIL_LINES: usize = 20;

pub(super) async fn call_unload(args: &Value, state_dir: &Path) -> Value {
    let cfg = match Config::load(&state_dir.join("config.json")) {
        Ok(c) => c,
        Err(e) => return tool_err(e),
    };
    let rt = NativeRuntime::new(cfg.clone(), state_dir.to_path_buf());
    let model = args.get("model").and_then(Value::as_str);
    let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
    let stop_backends = args.get("down").and_then(Value::as_bool).unwrap_or(false);
    let abort_target = args
        .get("abort")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let gw = gateway_is_up(&cfg).await;
    if let Some(target) = abort_target {
        if !gw {
            return tool_err("gateway is not running; nothing in flight to abort".to_string());
        }
        let reason = args
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("mcp_abort");
        let aborted =
            match crate::inflight_cancel::abort_live_target_http(&cfg, target, reason).await {
                Ok(res) => res,
                Err(e) => return tool_err(e),
            };
        if !all && !stop_backends && model.is_none() {
            return tool_ok(aborted.to_string());
        }
    }
    if gw {
        let body = if stop_backends || model.is_none() {
            json!({"all": true})
        } else {
            json!({"model": model})
        };
        let _ = http_client::post_json(
            &format!("{}/admin/unload", gateway_url(&cfg)),
            &admin_headers(&cfg),
            &body,
            1800.0,
        )
        .await;
    } else {
        for (s, m) in rt.assignments().await {
            if stop_backends || model.is_none() || model == Some(m.as_str()) {
                let _ = rt.unload_slot(Some(&m), &s).await;
            }
        }
    }
    if stop_backends {
        rt.down();
    }
    tool_ok(
        json!({"unloaded": model.unwrap_or("all"), "backends_stopped": stop_backends}).to_string(),
    )
}

/// Read at most the last `cap` bytes of a file, dropping a possibly truncated
/// first line so the slicer never starts mid-line.
fn read_log_tail(path: &Path, cap: u64) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.seek(SeekFrom::End(0))?;
    let start = len.saturating_sub(cap);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    if start > 0 {
        if let Some(nl) = buf.iter().position(|b| *b == b'\n') {
            buf.drain(..=nl);
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// `locaility_log_errors`: the error slice of a saved run log (default the log
/// written by `llm-use run`) instead of the raw log.
pub(super) fn call_log_errors(args: &Value, state_dir: &Path) -> Value {
    let path = match args.get("path").and_then(Value::as_str) {
        Some(p) => runtime::expand_home(p),
        None => default_log_path(state_dir),
    };
    let text = match read_log_tail(&path, LOG_ERRORS_MAX_BYTES) {
        Ok(t) => t,
        Err(e) => return tool_err(format!("cannot read log {}: {e}", path.display())),
    };
    let path_str = path.display().to_string();
    let errors = error_slice::extract_errors(&text);
    if errors.is_empty() {
        let lines: Vec<&str> = text.lines().collect();
        let from = lines.len().saturating_sub(LOG_ERRORS_TAIL_LINES);
        let tail: Vec<&str> = lines[from..].to_vec();
        return tool_ok(
            json!({"path": path_str, "error_lines": 0, "note": "no error lines found", "tail": tail})
                .to_string(),
        );
    }
    tool_ok(
        json!({"path": path_str, "error_lines": errors.len(), "errors": errors.join("\n")})
            .to_string(),
    )
}
