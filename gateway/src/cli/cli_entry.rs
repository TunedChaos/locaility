// gateway/src/cli/cli_entry.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-call executable basename (`argv[0]`) and subcommand routing for the
//! unified `locaility-gateway` binary (`locaility`, `locaility-node`,
//! `llm-use`, `llm-ask`, `llm-find`, `locaility-mcp`).

use std::path::{Path, PathBuf};

/// Multi-call dispatch by executable basename (`argv[0]`) or explicit
/// subcommand (`locaility`/`kit`, `node`, `use`, `ask`, `find`, `mcp`, `gateway`).
/// Returns `(mode, skip_first_arg)`.
pub(crate) fn dispatch_mode(argv0: &str, first_arg: Option<&str>) -> (&'static str, bool) {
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

pub(crate) fn gateway_worker_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).clamp(2, 4))
        .unwrap_or(2)
}

pub(crate) fn default_state_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("LOCAILITY_STATE").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("locaility");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_default();
    PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("locaility")
}
