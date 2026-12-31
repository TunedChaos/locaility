// gateway/src/hooks/install.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install, check, and remove native `locaility hook` wiring across supported
//! hook-capable agent platforms (Claude Code, Antigravity, Cursor, Gemini CLI,
//! and generic JSON adapter; issue #63).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::cli_kit::take_opt_val;
use crate::clock;
use crate::kit;
use crate::runtime;

pub const AGY_HOOK_GROUP: &str = "locaility-enforce";
pub const AGY_PRE_TOOL_MATCHER: &str =
    "run_command|write_file|edit_file|read_file|call_mcp_tool|mcp_.*|locaility_.*";
pub const AGY_POST_TOOL_MATCHER: &str =
    "run_command|write_file|edit_file|call_mcp_tool|mcp_.*|locaility_.*";

const HOOKS_USAGE: &str = "usage: locaility hooks <install|check|remove> [--platform claude|antigravity|cursor|gemini|generic|git] [--project DIR] [--all] [--out PATH] [--dry-run] [--json]

Actions:
  install   wire native 'locaility hook <event>' entries (backs up existing files)
  check     verify hook wiring without writing files
  remove    remove only LocAIlity-managed hook entries, preserving user hooks";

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

pub(crate) fn is_locaility_hook_entry(val: &Value) -> bool {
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

fn desired_antigravity_group() -> Value {
    json!({
        "SessionStart": [
            {
                "type": "command",
                "command": "locaility hook session-start --format antigravity",
                "timeout": 10
            }
        ],
        "PreToolUse": [
            {
                "matcher": AGY_PRE_TOOL_MATCHER,
                "hooks": [
                    {
                        "type": "command",
                        "command": "locaility hook pre-tool-use --format antigravity",
                        "timeout": 5
                    }
                ]
            }
        ],
        "PostToolUse": [
            {
                "matcher": AGY_POST_TOOL_MATCHER,
                "hooks": [
                    {
                        "type": "command",
                        "command": "locaility hook post-tool-use --format antigravity",
                        "timeout": 5
                    }
                ]
            }
        ],
        "Stop": [
            {
                "type": "command",
                "command": "locaility hook stop --format antigravity",
                "timeout": 5
            }
        ]
    })
}

fn platform_event_entries(platform: HookPlatform) -> Vec<(&'static str, Value)> {
    match platform {
        HookPlatform::Claude => vec![
            (
                "SessionStart",
                json!({"hooks": [{"type": "command", "command": "locaility hook session-start --format claude"}]}),
            ),
            (
                "PreToolUse",
                json!({
                    "matcher": "Bash|Write|Edit|MultiEdit|mcp__.*",
                    "hooks": [{"type": "command", "command": "locaility hook pre-tool-use --format claude"}]
                }),
            ),
            (
                "PostToolUse",
                json!({
                    "matcher": "Bash|Write|Edit|MultiEdit|mcp__.*",
                    "hooks": [{"type": "command", "command": "locaility hook post-tool-use --format claude"}]
                }),
            ),
            (
                "Stop",
                json!({"hooks": [{"type": "command", "command": "locaility hook stop --format claude"}]}),
            ),
        ],
        HookPlatform::Cursor => vec![
            (
                "sessionStart",
                json!({"command": "locaility hook session-start --format cursor", "timeout": 10}),
            ),
            (
                "beforeShellExecution",
                json!({"command": "locaility hook pre-tool-use --format cursor", "timeout": 5}),
            ),
            (
                "beforeMCPExecution",
                json!({"command": "locaility hook pre-tool-use --format cursor", "timeout": 5}),
            ),
            (
                "preToolUse",
                json!({"command": "locaility hook pre-tool-use --format cursor", "timeout": 5}),
            ),
            (
                "postToolUse",
                json!({"command": "locaility hook post-tool-use --format cursor", "timeout": 5}),
            ),
            (
                "stop",
                json!({"command": "locaility hook stop --format cursor", "timeout": 5}),
            ),
        ],
        HookPlatform::Gemini => vec![
            (
                "SessionStart",
                json!({
                    "hooks": [{
                        "name": "locaility-session-start",
                        "type": "command",
                        "command": "locaility hook session-start --format gemini",
                        "timeout": 10000
                    }]
                }),
            ),
            (
                "BeforeTool",
                json!({
                    "matcher": "write_file|replace|run_shell_command|mcp_.*|locaility_.*",
                    "hooks": [{
                        "name": "locaility-before-tool",
                        "type": "command",
                        "command": "locaility hook pre-tool-use --format gemini",
                        "timeout": 5000
                    }]
                }),
            ),
            (
                "AfterTool",
                json!({
                    "matcher": "write_file|replace|run_shell_command|mcp_.*|locaility_.*",
                    "hooks": [{
                        "name": "locaility-after-tool",
                        "type": "command",
                        "command": "locaility hook post-tool-use --format gemini",
                        "timeout": 5000
                    }]
                }),
            ),
        ],
        HookPlatform::Generic => vec![
            (
                "session-start",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook session-start"}),
            ),
            (
                "pre-invocation",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook pre-invocation"}),
            ),
            (
                "pre-tool-use",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook pre-tool-use"}),
            ),
            (
                "post-tool-use",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook post-tool-use"}),
            ),
            (
                "stop",
                json!({"managedBy": "locaility", "type": "command", "command": "locaility hook stop"}),
            ),
        ],
        HookPlatform::Antigravity => Vec::new(),
    }
}

fn known_events_for_removal(platform: HookPlatform) -> &'static [&'static str] {
    match platform {
        HookPlatform::Claude => &[
            "SessionStart",
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "Stop",
        ],
        HookPlatform::Cursor => &[
            "sessionStart",
            "beforeSubmitPrompt",
            "beforeShellExecution",
            "beforeMCPExecution",
            "preToolUse",
            "postToolUse",
            "afterFileEdit",
            "stop",
        ],
        HookPlatform::Gemini => &["SessionStart", "BeforeTool", "AfterTool"],
        HookPlatform::Generic => &[
            "session-start",
            "pre-invocation",
            "pre-tool-use",
            "post-tool-use",
            "stop",
        ],
        HookPlatform::Antigravity => &[
            "SessionStart",
            "PreInvocation",
            "PreToolUse",
            "PostToolUse",
            "Stop",
        ],
    }
}

fn strip_locaility_from_hooks_map(hooks_map: &mut Map<String, Value>, events: &[&str]) {
    for ev in events {
        if let Some(arr) = hooks_map.get_mut(*ev).and_then(Value::as_array_mut) {
            arr.retain(|item| !is_locaility_hook_entry(item));
        }
        if hooks_map
            .get(*ev)
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
        {
            hooks_map.remove(*ev);
        }
    }
}

/// Apply LocAIlity hook entries to a JSON object without disturbing user hooks.
pub fn apply_hooks_json(existing: Option<&Value>, platform: HookPlatform) -> Value {
    let mut root = existing
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if platform == HookPlatform::Antigravity {
        // Clean up any legacy erroneous top-level "hooks" block written by older builds.
        if let Some(hooks_map) = root.get_mut("hooks").and_then(Value::as_object_mut) {
            strip_locaility_from_hooks_map(hooks_map, known_events_for_removal(platform));
            if hooks_map.is_empty() {
                root.remove("hooks");
            }
        }
        root.insert(AGY_HOOK_GROUP.to_string(), desired_antigravity_group());
        return Value::Object(root);
    }

    if platform == HookPlatform::Cursor || platform == HookPlatform::Generic {
        root.entry("version".to_string())
            .or_insert_with(|| json!(1));
    }
    let hooks_val = root
        .entry("hooks".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !hooks_val.is_object() {
        *hooks_val = Value::Object(Map::new());
    }
    if let Some(hooks_map) = hooks_val.as_object_mut() {
        strip_locaility_from_hooks_map(hooks_map, known_events_for_removal(platform));
        for (ev, entry) in platform_event_entries(platform) {
            let list = hooks_map
                .entry(ev.to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if !list.is_array() {
                *list = Value::Array(Vec::new());
            }
            if let Some(arr) = list.as_array_mut() {
                arr.push(entry);
            }
        }
    }
    Value::Object(root)
}

/// Remove only LocAIlity-managed hook entries from a JSON object.
pub fn remove_hooks_json(existing: &Value, platform: HookPlatform) -> Value {
    let Some(mut root) = existing.as_object().cloned() else {
        return existing.clone();
    };
    if platform == HookPlatform::Antigravity {
        root.remove(AGY_HOOK_GROUP);
    }
    if let Some(hooks_map) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        strip_locaility_from_hooks_map(hooks_map, known_events_for_removal(platform));
        if hooks_map.is_empty() {
            root.remove("hooks");
        }
    }
    Value::Object(root)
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

pub fn cmd_hooks(argv: &[String], state_dir: &Path) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{HOOKS_USAGE}");
        return 0;
    }
    let action = argv[0].as_str();
    if !matches!(action, "install" | "check" | "remove") {
        eprintln!("locaility hooks: expected install | check | remove (got '{action}')");
        return 2;
    }
    let mut plats: Vec<HookPlatform> = Vec::new();
    let mut want_git = false;
    let mut all = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut out_path: Option<PathBuf> = None;
    let mut project: Option<PathBuf> = None;

    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) if v.trim().eq_ignore_ascii_case("git") => want_git = true,
                Ok(v) => match HookPlatform::parse(&v) {
                    Some(p) => plats.push(p),
                    None => {
                        eprintln!(
                            "locaility hooks: unknown platform '{v}' (expected claude|antigravity|cursor|gemini|generic|git)"
                        );
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility hooks: {e}");
                    return 2;
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility hooks: {e}");
                    return 2;
                }
            },
            "--out" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => out_path = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility hooks: {e}");
                    return 2;
                }
            },
            "--all" => all = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            other => {
                eprintln!("locaility hooks: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    if out_path.is_some() && plats.is_empty() && !want_git {
        plats.push(HookPlatform::Generic);
    }
    let selected: Vec<HookPlatform> = if !plats.is_empty() || want_git {
        plats
    } else if all {
        HookPlatform::all().to_vec()
    } else {
        HookPlatform::all()
            .iter()
            .copied()
            .filter(|p| p.is_detected())
            .collect()
    };

    let mut results = Vec::new();
    let mut all_ok = true;
    let mut any_changed = false;
    if want_git
        && !super::git_hook::append_git_cli_result(
            project.as_deref(),
            out_path.as_deref(),
            state_dir,
            action,
            dry_run,
            as_json,
            &mut results,
        )
    {
        all_ok = false;
    }
    for p in selected.iter().copied() {
        let target = if let Some(ref o) = out_path {
            o.clone()
        } else {
            p.target_for(project.as_deref())
        };
        match run_platform_action(p, &target, action, dry_run) {
            Ok(res) => {
                if action == "check" && res["status"].as_str() != Some("ok") {
                    all_ok = false;
                }
                if matches!(res["action"].as_str(), Some("create" | "update" | "remove"))
                    && !dry_run
                {
                    any_changed = true;
                }
                if !as_json {
                    let verb = res
                        .get("status")
                        .or_else(|| res.get("action"))
                        .and_then(Value::as_str)
                        .unwrap_or("ok");
                    let prefix = if dry_run && verb != "unchanged" && action != "check" {
                        format!("would {verb}")
                    } else {
                        verb.to_string()
                    };
                    println!("  {prefix:<12} {:<12} {}", p.id(), target.display());
                }
                results.push(res);
            }
            Err(e) => {
                all_ok = false;
                if !as_json {
                    eprintln!("  ERROR        {:<12} {}: {e}", p.id(), target.display());
                }
                results.push(json!({
                    "platform": p.id(),
                    "path": target.display().to_string(),
                    "status": "error",
                    "error": e,
                }));
            }
        }
    }

    let audit_rep = if action == "check" && out_path.is_none() && !(want_git && selected.is_empty())
    {
        let home = runtime::expand_home("~");
        let cur_cli =
            runtime::which("cursor-agent").is_some() || runtime::which("cursor").is_some();
        let rep = super::audit::audit_hooks_and_mcp(&home, project.as_deref(), cur_cli);
        if !rep.ok {
            all_ok = false;
            if !as_json {
                for f in &rep.findings {
                    println!(
                        "  warn         {:<12} [{}] {}",
                        f.platform, f.code, f.message
                    );
                }
            }
        }
        Some(rep)
    } else {
        None
    };

    if as_json {
        let mut body = json!({
            "ok": all_ok,
            "action": action,
            "dry_run": dry_run,
            "results": results,
            "reload_reminder": super::audit::RELOAD_TRUST_REMINDER,
        });
        if let Some(rep) = audit_rep {
            body["findings"] = serde_json::to_value(rep.findings).unwrap_or_else(|_| json!([]));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&body).unwrap_or_default()
        );
    } else if dry_run && action != "check" {
        println!("(dry run: nothing was written)");
    } else if any_changed || (action == "check" && !all_ok) {
        println!("note: {}", super::audit::RELOAD_TRUST_REMINDER);
    }

    if action == "check" && !all_ok {
        1
    } else {
        0
    }
}
