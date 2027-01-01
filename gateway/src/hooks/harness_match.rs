// gateway/src/hooks/harness_match.rs
//! Dynamic shell-command matcher recognizing `locaility harness run` and all 44
//! catalog + custom drop-in harnesses during `PostToolUse`, plus `SessionStart`
//! weekly intelligence radar and dynamic `harness_cmd_hint` builders.

use std::path::Path;

use crate::cli_kit::load_config_json;
use crate::harness::auto_select::resolve_auto_harness_pool;
use crate::harness::intel_sync::{
    load_verified_harness_intel, maybe_trigger_weekly_intel_background,
};
use crate::harness::{
    detect_all, is_valid_auto_selector, load_harness_config_block, load_harnesses,
};
use crate::profiles::model_intel::load_verified_model_intel;

const NON_EXEC_SUBCOMMANDS: &[&str] = &[
    "mcp",
    "login",
    "logout",
    "auth",
    "models",
    "config",
    "configure",
    "list",
    "update",
    "upgrade",
    "doctor",
    "install",
    "uninstall",
    "help",
    "version",
    "init",
    "skills",
    "completions",
];

fn strip_env_and_wrappers<'a>(mut tokens: &'a [&'a str]) -> &'a [&'a str] {
    while let Some(&first) = tokens.first() {
        if first.contains('=') && !first.starts_with('-') {
            tokens = &tokens[1..];
            continue;
        }
        if matches!(first, "env" | "nice" | "time" | "command") {
            tokens = &tokens[1..];
            continue;
        }
        break;
    }
    tokens
}

/// Returns `Some(harness_id)` when `cmd` executes a real local prompt pass via
/// `locaility harness run` / `test-drive` or any of the 44 catalog + custom
/// drop-in harness binaries, while ignoring `--help`, `--version`, `--dry-run`,
/// and management subcommands (`mcp`, `login`, `models`, `config`, etc.).
pub fn match_harness_pass_cmd(cmd: &str, state_dir: &Path) -> Option<String> {
    let entries = load_harnesses(state_dir).unwrap_or_default();
    for seg in cmd.split(&[';', '\n', '|', '&'][..]) {
        let raw_tokens: Vec<&str> = seg.split_whitespace().collect();
        let tokens = strip_env_and_wrappers(&raw_tokens);
        let Some(&first) = tokens.first() else {
            continue;
        };
        if tokens.iter().any(|t| {
            matches!(
                t.to_ascii_lowercase().as_str(),
                "--help" | "-h" | "--version" | "-v" | "--dry-run"
            )
        }) {
            continue;
        }
        let bin = first.rsplit('/').next().unwrap_or(first);
        let bin_low = bin.trim_end_matches(".exe").to_ascii_lowercase();

        if bin_low == "locaility" {
            let sub1 = tokens.get(1).copied().unwrap_or("");
            let sub2 = tokens.get(2).copied().unwrap_or("");
            if sub1.eq_ignore_ascii_case("harness")
                && matches!(sub2.to_ascii_lowercase().as_str(), "run" | "test-drive")
                && tokens.len() >= 4
            {
                return Some("harness-run".to_string());
            }
            continue;
        }

        if tokens.len() < 2 {
            continue;
        }
        let sub1_low = tokens[1].to_ascii_lowercase();
        if NON_EXEC_SUBCOMMANDS.contains(&sub1_low.as_str()) {
            continue;
        }

        for entry in &entries {
            if entry
                .binaries
                .iter()
                .any(|b| b.trim_end_matches(".exe").eq_ignore_ascii_case(&bin_low))
            {
                // Subcommand-gated CLIs require their execution verb when not passing -p/--prompt.
                if matches!(entry.id.as_str(), "opencode" | "goose" | "crush")
                    && !matches!(sub1_low.as_str(), "run" | "exec" | "-p" | "--prompt")
                {
                    continue;
                }
                if entry.id == "codex"
                    && !matches!(sub1_low.as_str(), "exec" | "run" | "-p" | "--prompt" | "-q")
                {
                    continue;
                }
                return Some(entry.id.clone());
            }
        }
    }
    None
}

/// Non-blocking `SessionStart` radar check: spawns background weekly refresh if
/// the 7-day TTL elapsed, and summarizes any cached graveyard sidelining or
/// opt-in top harness/model upgrade notices without blocking on network I/O.
pub fn build_session_start_radar_notice(state_dir: &Path) -> Option<String> {
    maybe_trigger_weekly_intel_background(state_dir);
    let raw_cfg = load_config_json(state_dir);
    let h_block = load_harness_config_block(&raw_cfg);
    let detected = detect_all(state_dir);
    let mut parts: Vec<String> = Vec::new();
    if let Some(hi) = load_verified_harness_intel(state_dir) {
        if !hi.newly_graveyard_installed.is_empty() {
            parts.push(format!(
                "Graveyard alert: installed harness(es) [{}] were flagged in weekly intel and sidelined from auto routing.",
                hi.newly_graveyard_installed.join(", ")
            ));
        }
        if let Some(up) = hi.top_uninstalled_upgrade.filter(|u| {
            !h_block
                .dismissed_recommendations
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&u.id))
                && !detected.iter().any(|d| d.id == u.id && d.installed)
        }) {
            parts.push(format!(
                "Harness radar: '{}' ({}, score {:.1}) is top-rated for your hardware; preview with `{}` (ask user before installing).",
                up.id, up.name, up.score, up.preview_cmd
            ));
        }
    }
    if let Some(mi) = load_verified_model_intel(state_dir) {
        if let Some(ch) = mi.top_model_challenger {
            parts.push(format!(
                "Model challenger radar: '{}' ({} score {:.1} vs {:.1}, ~{:.1} GiB) fits local/fleet memory; preview with `{}` (ask user before downloading).",
                ch.candidate_id, ch.role, ch.candidate_score, ch.incumbent_score, ch.est_memory_gib, ch.dry_run_cmd
            ));
        }
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

pub fn session_harness_cmd_hint(state_dir: &Path) -> String {
    let raw_cfg = load_config_json(state_dir);
    let hid = raw_cfg
        .pointer("/harness/id")
        .and_then(|v| v.as_str())
        .unwrap_or("auto");
    if is_valid_auto_selector(hid) {
        let pool = resolve_auto_harness_pool(state_dir, &raw_cfg);
        if pool.eligible.is_empty() {
            "locaility harness run \"<prompt>\"".to_string()
        } else {
            let ids: Vec<&str> = pool.eligible.iter().map(|e| e.id.as_str()).collect();
            format!(
                "locaility harness run \"<prompt>\" (auto pool: {})",
                ids.join(", ")
            )
        }
    } else {
        format!("locaility harness run --harness {hid} \"<prompt>\"")
    }
}

/// Returns `Some(reason)` when an MCP tool call or shell command attempts to
/// start a third-party harness or prerequisite installation without explicit user approval.
pub fn harness_install_approval_needed(
    tool: &str,
    input: &serde_json::Value,
    payload: &serde_json::Value,
) -> Option<String> {
    if std::env::var("LOCAILITY_HARNESS_INSTALL_APPROVED").as_deref() == Ok("1") {
        return None;
    }
    if tool == "locaility_harness" {
        let act = input
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if act == "install_start" {
            let hid = input
                .get("harness")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            return Some(format!(
                "LocAIlity rule: locaility_harness install_start for '{hid}' requires explicit user approval before running third-party installer commands."
            ));
        }
        if matches!(act, "bridge_wire" | "bridge_install" | "bridge_remove")
            && !crate::control::resolve_dry_run(input)
        {
            let bid = input
                .get("bridge")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            return Some(format!(
                "LocAIlity rule: locaility_harness {act} for '{bid}' modifies host MCP configuration or installs third-party bridge packages and requires explicit user approval."
            ));
        }
    }
    if let Some(cmd) = super::guards::extract_shell_command_any(tool, input, payload) {
        let lower = cmd.to_ascii_lowercase();
        for seg in lower.split(&[';', '\n', '|', '&'][..]) {
            let raw_tokens: Vec<&str> = seg.split_whitespace().collect();
            let tokens = strip_env_and_wrappers(&raw_tokens);
            let Some(&first) = tokens.first() else {
                continue;
            };
            let bin = first.rsplit('/').next().unwrap_or(first);
            if bin == "locaility" && tokens.get(1) == Some(&"harness") {
                let has_dry = tokens.contains(&"--dry-run") || tokens.contains(&"--help");
                let installs = tokens
                    .iter()
                    .any(|t| matches!(*t, "--install" | "--install-harness" | "--install-prereqs"))
                    || (tokens.get(2) == Some(&"skills") && tokens.get(3) == Some(&"install"))
                    || (tokens.get(2) == Some(&"bridge")
                        && matches!(
                            tokens.get(3).copied(),
                            Some("install" | "wire" | "remove")
                        ));
                if installs && !has_dry {
                    return Some(
                        "LocAIlity rule: installing or wiring a third-party coding harness, companion MCP bridge, prerequisite runtime, or external skill requires explicit user approval first."
                            .to_string(),
                    );
                }
            }
        }
    }
    None
}
