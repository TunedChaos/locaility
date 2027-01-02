// gateway/src/hooks/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native Rust agent lifecycle hook subcommands (`locaility hook <event>`) and
//! hook adapter installer (`locaility hooks install|check|remove`, issue #63).

pub mod adapters;
pub mod antigravity;
pub mod audit;
pub mod eval;
pub(crate) mod fleet;
pub mod git_hook;
pub mod guards;
pub mod harness_match;
pub mod install;
pub mod install_specs;
pub(crate) mod probe;
pub mod shell_split;
pub(crate) mod state;
pub mod subagent;
pub mod subagent_assign;
pub mod subagent_overrides;
pub mod subagent_profiles;
pub mod verify_gate;

use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::cli_kit::take_opt_val;
use adapters::HookFormat;
use eval::{evaluate_hook_formatted, HookEvent, HookOpts};

const HOOK_USAGE: &str = "usage: locaility hook [<event>] [--state-dir DIR] [--max-direct-lines N] [--format default|antigravity|claude|cursor|gemini]

Events:
  session-start   daily update check (at most once per day, never auto-updates)
  subagent-start  inject LocAIlity local-first mandate into spawned subagent session
  pre-invocation  deterministic task tier classification and local model pick hint
  pre-tool-use    enforce guardrails, subagent policy, and local-first delegation
  post-tool-use   track per-session routing consultation, local-pass usage, and model state
  subagent-stop   ensure spawned subagent ran LocAIlity or logged a valid skip before finishing
  stop            remind to run llm-use down when idle local models remain loaded

Formats:
  default         structured JSON with event/decision/continue fields
  antigravity     strict Antigravity protojson (injectSteps/decision/terminationBehavior)
  claude          Claude Code hookSpecificOutput (permissionDecision/permissionDecisionReason)
  cursor          Cursor permission JSON (permission/user_message/agent_message)
  gemini          Gemini CLI strict JSON-only stdout (decision/reason/systemMessage)

Reads JSON payload from stdin (optional) and emits strictly one JSON object on stdout
(all diagnostics go to stderr). Always fails open when the gateway is stopped.";

pub fn cmd_hook(argv: &[String], default_state_dir: &Path) -> i32 {
    if (argv.is_empty() && io::stdin().is_terminal())
        || argv
            .first()
            .is_some_and(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{HOOK_USAGE}");
        return 0;
    }
    if let Some(code) = git_hook::try_run_hook_helper(argv, default_state_dir) {
        return code;
    }
    let mut state_dir = default_state_dir.to_path_buf();
    let mut opts = HookOpts::default();
    let mut format: Option<HookFormat> = None;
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
                Ok(v) => match HookFormat::parse(&v) {
                    Some(fmt) => format = Some(fmt),
                    None => {
                        eprintln!(
                            "locaility hook: --format must be default|antigravity|claude|cursor|gemini"
                        );
                        return 2;
                    }
                },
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
    let resolved_fmt = resolve_hook_format(format, &payload);
    let out = if resolved_fmt == HookFormat::Antigravity {
        let event = event_arg.as_deref().and_then(HookEvent::parse);
        antigravity::evaluate_antigravity(event, &payload, &state_dir, &opts)
    } else {
        let event = event_arg.as_deref().and_then(HookEvent::parse).or_else(|| {
            payload
                .get("hook_event_name")
                .or_else(|| payload.get("hookEventName"))
                .and_then(Value::as_str)
                .and_then(HookEvent::parse)
        });
        let Some(event) = event else {
            if let Some(raw) = event_arg.as_deref() {
                eprintln!(
                    "locaility hook: unknown event '{raw}' (expected session-start|subagent-start|pre-invocation|pre-tool-use|post-tool-use|subagent-stop|stop)"
                );
            } else {
                eprintln!(
                    "locaility hook: missing event (expected session-start|subagent-start|pre-invocation|pre-tool-use|post-tool-use|subagent-stop|stop)"
                );
            }
            return 2;
        };
        evaluate_hook_formatted(resolved_fmt, event, &payload, &state_dir, &opts)
    };
    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string())
    );
    0
}

fn resolve_hook_format(explicit: Option<HookFormat>, payload: &Value) -> HookFormat {
    if let Some(fmt) = explicit {
        return fmt;
    }
    let has_ag_event = payload
        .get("hookEventName")
        .and_then(Value::as_str)
        .is_some();
    if has_ag_event
        && (payload.get("conversationId").is_some()
            || payload.get("artifactDirectoryPath").is_some()
            || payload.get("toolCall").is_some())
    {
        return HookFormat::Antigravity;
    }
    HookFormat::Default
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
#[path = "subagent_tests.rs"]
mod subagent_tests;
#[cfg(test)]
#[path = "subagent_upgrades_tests.rs"]
mod subagent_upgrades_tests;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
#[path = "tests_enforcement.rs"]
mod tests_enforcement;
