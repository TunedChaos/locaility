// crates/locaility-domain/src/hooks/install.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install, check, and remove native `locaility hook` wiring across supported
//! hook-capable agent platforms (Claude Code, Antigravity, Cursor, Gemini CLI,
//! and generic JSON adapter; issue #63).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::clock;
use crate::kit;
use crate::runtime;

pub use super::install_specs::{apply_hooks_json, remove_hooks_json};

pub const AGY_HOOK_GROUP: &str = "locaility-enforce";
pub const AGY_PRE_TOOL_MATCHER: &str =
    "run_command|write_file|edit_file|read_file|call_mcp_tool|mcp_.*|locaility_.*|invoke_subagent|define_subagent|run_workflow|swarm";
pub const AGY_POST_TOOL_MATCHER: &str =
    "run_command|write_file|edit_file|call_mcp_tool|mcp_.*|locaility_.*|invoke_subagent|define_subagent|run_workflow|swarm";

pub(super) const HOOKS_USAGE: &str = "usage: locaility hooks <install|check|remove> [--platform claude|antigravity|cursor|gemini|opencode|generic|git] [--project DIR] [--all] [--out PATH] [--dry-run] [--json]

Actions:
  install   wire native 'locaility hook <event>' entries and local subagent profiles (backs up existing files)
  check     verify hook wiring and local subagent profiles without writing files
  remove    remove only LocAIlity-managed hook entries and subagent profiles, preserving user customizations";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPlatform {
    Claude,
    Antigravity,
    Cursor,
    Gemini,
    Generic,
}

impl HookPlatform {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Some(Self::Claude),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "cursor" => Some(Self::Cursor),
            "gemini" | "gemini-cli" => Some(Self::Gemini),
            "generic" => Some(Self::Generic),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
            Self::Gemini => "gemini",
            Self::Generic => "generic",
        }
    }

    pub fn target_for(self, project: Option<&Path>) -> PathBuf {
        if let Some(p) = project {
            return match self {
                Self::Claude => p.join(".claude").join("settings.json"),
                Self::Antigravity => p.join(".agents").join("hooks.json"),
                Self::Cursor => p.join(".cursor").join("hooks.json"),
                Self::Gemini => p.join(".gemini").join("settings.json"),
                Self::Generic => p.join("hooks.json"),
            };
        }
        match self {
            Self::Claude => runtime::expand_home("~/.claude/settings.json"),
            Self::Antigravity => {
                let global = runtime::expand_home("~/.gemini/config/hooks.json");
                let plugin = runtime::expand_home("~/.gemini/config/plugins/locaility/hooks.json");
                if !global.is_file() && plugin.is_file() {
                    plugin
                } else {
                    global
                }
            }
            Self::Cursor => runtime::expand_home("~/.cursor/hooks.json"),
            Self::Gemini => runtime::expand_home("~/.gemini/settings.json"),
            Self::Generic => runtime::expand_home("~/.config/locaility/hooks.json"),
        }
    }

    pub fn default_target(self) -> PathBuf {
        self.target_for(None)
    }

    pub fn is_detected(self) -> bool {
        match self {
            Self::Claude => runtime::expand_home("~/.claude").exists(),
            Self::Antigravity => {
                runtime::expand_home("~/.gemini/config").exists()
                    || runtime::expand_home("~/.gemini/antigravity").exists()
            }
            Self::Cursor => runtime::expand_home("~/.cursor").exists(),
            Self::Gemini => runtime::expand_home("~/.gemini").exists(),
            Self::Generic => true,
        }
    }

    pub fn all() -> &'static [Self] {
        &[
            Self::Claude,
            Self::Antigravity,
            Self::Cursor,
            Self::Gemini,
            Self::Generic,
        ]
    }
}

pub fn is_locaility_hook_entry(val: &Value) -> bool {
    if val.get("managedBy").and_then(Value::as_str) == Some("locaility") {
        return true;
    }
    if val
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains("locaility hook "))
    {
        return true;
    }
    if let Some(arr) = val.get("hooks").and_then(Value::as_array) {
        if arr.iter().any(is_locaility_hook_entry) {
            return true;
        }
    }
    false
}

fn read_json_file(path: &Path) -> Result<Option<Value>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str::<Value>(&text)
        .map(Some)
        .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))
}

pub fn run_platform_action(
    platform: HookPlatform,
    target: &Path,
    action: &str,
    dry_run: bool,
) -> Result<Value, String> {
    let existing = read_json_file(target)?;
    match action {
        "check" => {
            let desired = apply_hooks_json(existing.as_ref(), platform);
            let status = if existing.as_ref() == Some(&desired) {
                "ok"
            } else if existing.is_none() {
                "missing"
            } else {
                "stale"
            };
            Ok(json!({
                "platform": platform.id(),
                "path": target.display().to_string(),
                "status": status,
            }))
        }
        "install" => {
            let desired = apply_hooks_json(existing.as_ref(), platform);
            if existing.as_ref() == Some(&desired) {
                return Ok(json!({
                    "platform": platform.id(),
                    "path": target.display().to_string(),
                    "action": "unchanged",
                }));
            }
            let act = if existing.is_some() {
                "update"
            } else {
                "create"
            };
            if dry_run {
                return Ok(json!({
                    "platform": platform.id(),
                    "path": target.display().to_string(),
                    "action": act,
                    "dry_run": true,
                }));
            }
            let mut backup = Value::Null;
            if existing.is_some() {
                let bak = kit::backup_file(target, None, &clock::utc_compact_stamp())?;
                backup = json!(bak.display().to_string());
            }
            let rendered = format!(
                "{}\n",
                serde_json::to_string_pretty(&desired).unwrap_or_default()
            );
            kit::atomic_write(
                target,
                rendered.as_bytes(),
                existing.as_ref().map(|_| target),
            )?;
            Ok(json!({
                "platform": platform.id(),
                "path": target.display().to_string(),
                "action": act,
                "backup": backup,
            }))
        }
        "remove" => {
            let Some(cur) = existing else {
                return Ok(json!({
                    "platform": platform.id(),
                    "path": target.display().to_string(),
                    "action": "unchanged",
                }));
            };
            let next = remove_hooks_json(&cur, platform);
            if next == cur {
                return Ok(json!({
                    "platform": platform.id(),
                    "path": target.display().to_string(),
                    "action": "unchanged",
                }));
            }
            if dry_run {
                return Ok(json!({
                    "platform": platform.id(),
                    "path": target.display().to_string(),
                    "action": "remove",
                    "dry_run": true,
                }));
            }
            let bak = kit::backup_file(target, None, &clock::utc_compact_stamp())?;
            let only_empty_or_version = next
                .as_object()
                .is_some_and(|o| o.is_empty() || (o.len() == 1 && o.contains_key("version")));
            if only_empty_or_version {
                let _ = fs::remove_file(target);
            } else {
                let rendered = format!(
                    "{}\n",
                    serde_json::to_string_pretty(&next).unwrap_or_default()
                );
                kit::atomic_write(target, rendered.as_bytes(), Some(target))?;
            }
            Ok(json!({
                "platform": platform.id(),
                "path": target.display().to_string(),
                "action": "remove",
                "backup": bak.display().to_string(),
            }))
        }
        other => Err(format!("unknown action '{other}'")),
    }
}

#[path = "install_cli.rs"]
mod install_cli;
pub use install_cli::cmd_hooks;
