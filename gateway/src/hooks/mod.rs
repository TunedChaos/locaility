// gateway/src/hooks/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Rust agent lifecycle hook subcommands (`locaility hook <event>`) and
//! hook adapter installer (`locaility hooks install|check|remove`, issue #63).

pub mod antigravity;
pub mod eval;
pub(crate) mod fleet;
pub mod guards;
pub mod install;
mod probe;

use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::cli_kit::take_opt_val;
use eval::{evaluate_hook, HookEvent, HookOpts};

const HOOK_USAGE: &str = "usage: locaility hook [<event>] [--state-dir DIR] [--max-direct-lines N] [--format default|antigravity]

Events:
  session-start   daily update check (at most once per day, never auto-updates)
  pre-invocation  deterministic task tier classification and local model pick hint
  pre-tool-use    enforce guardrails (direct server launch, CI polling, downloads, large direct edits)
  post-tool-use   track per-session local-pass usage and active model state
  stop            remind to run llm-use down when idle local models remain loaded

Formats:
  default         structured JSON with event/decision/continue fields
  antigravity     strict Antigravity protojson (injectSteps/decision/terminationBehavior);
                  auto-selected when --format antigravity is passed or the stdin payload
                  carries hookEventName alongside conversationId, artifactDirectoryPath, or toolCall

The event may also be omitted when the stdin payload identifies it (Antigravity).
Reads JSON payload from stdin (optional) and emits structured JSON on stdout.
Always fails open when the gateway is stopped.";

pub fn cmd_hook(argv: &[String], default_state_dir: &Path) -> i32 {
    if (argv.is_empty() && io::stdin().is_terminal())
        || argv
            .first()
            .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{HOOK_USAGE}");
        return 0;
    }
    let mut state_dir = default_state_dir.to_path_buf();
    let mut opts = HookOpts::default();
    let mut format: Option<String> = None;
    let mut event_arg: Option<String> = None;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "-h" | "--help" => {
                println!("{HOOK_USAGE}");
                return 0;
            }
            "--state-dir" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => state_dir = PathBuf::from(v),
                Err(e) => {
                    eprintln!("locaility hook: {e}");
                    return 2;
                }
            },
            "--max-direct-lines" => match take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                v.parse::<usize>()
                    .map_err(|_| "bad --max-direct-lines".into())
            }) {
                Ok(n) => opts.max_direct_edit_lines = Some(n),
                Err(e) => {
                    eprintln!("locaility hook: {e}");
                    return 2;
                }
            },
            "--format" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => {
                    if !v.eq_ignore_ascii_case("default") && !v.eq_ignore_ascii_case("antigravity")
                    {
                        eprintln!("locaility hook: --format must be default|antigravity");
                        return 2;
                    }
                    format = Some(v);
                }
                Err(e) => {
                    eprintln!("locaility hook: {e}");
                    return 2;
                }
            },
            other => {
                if event_arg.is_none() && !other.starts_with('-') {
                    event_arg = Some(other.to_string());
                } else {
                    eprintln!("locaility hook: unknown option {other}");
                    return 2;
                }
            }
        }
        i += 1;
    }

    let payload = read_stdin_json();
    let out = if resolve_use_antigravity(format.as_deref(), &payload) {
        let event = event_arg.as_deref().and_then(HookEvent::parse);
        antigravity::evaluate_antigravity(event, &payload, &state_dir, &opts)
    } else {
        let Some(event_name) = event_arg.as_deref() else {
            eprintln!(
                "locaility hook: missing event (expected session-start|pre-invocation|pre-tool-use|post-tool-use|stop)"
            );
            return 2;
        };
        let Some(event) = HookEvent::parse(event_name) else {
            eprintln!(
                "locaility hook: unknown event '{event_name}' (expected session-start|pre-invocation|pre-tool-use|post-tool-use|stop)"
            );
            return 2;
        };
        evaluate_hook(event, &payload, &state_dir, &opts)
    };
    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string())
    );
    0
}

/// Pick the Antigravity evaluator when `--format antigravity` is explicit, or
/// when the stdin payload looks like an Antigravity hook event.
fn resolve_use_antigravity(format: Option<&str>, payload: &Value) -> bool {
    if let Some(f) = format {
        return f.eq_ignore_ascii_case("antigravity");
    }
    let has_event_name = payload
        .get("hookEventName")
        .and_then(Value::as_str)
        .is_some();
    has_event_name
        && (payload.get("conversationId").is_some()
            || payload.get("artifactDirectoryPath").is_some()
            || payload.get("toolCall").is_some())
}

pub fn cmd_hooks(argv: &[String], state_dir: &Path) -> i32 {
    install::cmd_hooks(argv, state_dir)
}

fn read_stdin_json() -> Value {
    if io::stdin().is_terminal() {
        return Value::Object(serde_json::Map::new());
    }
    let mut raw = String::new();
    let _ = io::stdin().take(1024 * 1024).read_to_string(&mut raw);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Value::Object(serde_json::Map::new());
    }
    serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| Value::Object(serde_json::Map::new()))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
