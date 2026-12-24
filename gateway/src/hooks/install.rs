// gateway/src/hooks/install.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install, check, and remove native `locaility hook` wiring across supported
//! hook-capable agent platforms (Claude Code, Antigravity, Cursor, and generic
//! JSON adapter; issue #63).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::cli_kit::take_opt_val;
use crate::clock;
use crate::kit;
use crate::runtime;

const HOOKS_USAGE: &str = "usage: locaility hooks <install|check|remove> [--platform claude|antigravity|cursor|generic] [--all] [--out PATH] [--dry-run] [--json]

Actions:
  install   wire native 'locaility hook <event>' entries (backs up existing files)
  check     verify hook wiring without writing files
  remove    remove only LocAIlity-managed hook entries, preserving user hooks";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPlatform {
    Claude,
    Antigravity,
    Cursor,
    Generic,
}

impl HookPlatform {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Some(Self::Claude),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "cursor" => Some(Self::Cursor),
            "generic" => Some(Self::Generic),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
            Self::Generic => "generic",
        }
    }

    pub fn default_target(self) -> PathBuf {
        match self {
            Self::Claude => runtime::expand_home("~/.claude/settings.json"),
            Self::Antigravity => runtime::expand_home("~/.gemini/antigravity/locaility-hooks.json"),
            Self::Cursor => runtime::expand_home("~/.cursor/hooks.json"),
            Self::Generic => runtime::expand_home("~/.config/locaility/hooks.json"),
        }
    }

    pub fn is_detected(self) -> bool {
        match self {
            Self::Claude => runtime::expand_home("~/.claude").exists(),
            Self::Antigravity => runtime::expand_home("~/.gemini").exists(),
            Self::Cursor => runtime::expand_home("~/.cursor").exists(),
            Self::Generic => true,
        }
    }

    pub fn all() -> &'static [Self] {
        &[Self::Claude, Self::Antigravity, Self::Cursor, Self::Generic]
    }
}

fn is_locaility_hook_entry(val: &Value) -> bool {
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

fn desired_events(platform: HookPlatform) -> &'static [(&'static str, &'static str)] {
    match platform {
        HookPlatform::Claude => &[
            ("SessionStart", "locaility hook session-start"),
            ("UserPromptSubmit", "locaility hook pre-invocation"),
            ("PreToolUse", "locaility hook pre-tool-use"),
            ("PostToolUse", "locaility hook post-tool-use"),
            ("Stop", "locaility hook stop"),
        ],
        HookPlatform::Antigravity => &[
            ("SessionStart", "locaility hook session-start"),
            ("PreInvocation", "locaility hook pre-invocation"),
            ("PreToolUse", "locaility hook pre-tool-use"),
            ("PostToolUse", "locaility hook post-tool-use"),
            ("Stop", "locaility hook stop"),
        ],
        HookPlatform::Cursor => &[
            ("sessionStart", "locaility hook session-start"),
            ("beforeSubmitPrompt", "locaility hook pre-invocation"),
            ("preToolUse", "locaility hook pre-tool-use"),
            ("postToolUse", "locaility hook post-tool-use"),
            ("stop", "locaility hook stop"),
        ],
        HookPlatform::Generic => &[
            ("session-start", "locaility hook session-start"),
            ("pre-invocation", "locaility hook pre-invocation"),
            ("pre-tool-use", "locaility hook pre-tool-use"),
            ("post-tool-use", "locaility hook post-tool-use"),
            ("stop", "locaility hook stop"),
        ],
    }
}

fn make_entry(platform: HookPlatform, cmd: &str) -> Value {
    match platform {
        HookPlatform::Claude => json!({
            "managedBy": "locaility",
            "hooks": [{"type": "command", "command": cmd}]
        }),
        HookPlatform::Antigravity | HookPlatform::Cursor | HookPlatform::Generic => json!({
            "managedBy": "locaility",
            "type": "command",
            "command": cmd
        }),
    }
}

/// Apply LocAIlity hook entries to a JSON object without disturbing user hooks.
pub fn apply_hooks_json(existing: Option<&Value>, platform: HookPlatform) -> Value {
    let mut root = existing
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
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
    let hooks_map = hooks_val.as_object_mut().unwrap();
    for (ev, cmd) in desired_events(platform) {
        let entry = make_entry(platform, cmd);
        let list = hooks_map
            .entry((*ev).to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if !list.is_array() {
            *list = Value::Array(Vec::new());
        }
        let arr = list.as_array_mut().unwrap();
        arr.retain(|item| !is_locaility_hook_entry(item));
        arr.push(entry);
    }
    Value::Object(root)
}

/// Remove only LocAIlity-managed hook entries from a JSON object.
pub fn remove_hooks_json(existing: &Value, platform: HookPlatform) -> Value {
    let Some(mut root) = existing.as_object().cloned() else {
        return existing.clone();
    };
    if let Some(hooks_map) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        for (ev, _) in desired_events(platform) {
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
            if only_empty_or_version && platform != HookPlatform::Claude {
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

pub fn cmd_hooks(argv: &[String], _state_dir: &Path) -> i32 {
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
    let mut all = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut out_path: Option<PathBuf> = None;

    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match HookPlatform::parse(&v) {
                    Some(p) => plats.push(p),
                    None => {
                        eprintln!(
                            "locaility hooks: unknown platform '{v}' (expected claude|antigravity|cursor|generic)"
                        );
                        return 2;
                    }
                },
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

    if out_path.is_some() && plats.is_empty() {
        plats.push(HookPlatform::Generic);
    }
    let selected: Vec<HookPlatform> = if !plats.is_empty() {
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
    for p in selected {
        let target = if let Some(ref o) = out_path {
            o.clone()
        } else {
            p.default_target()
        };
        match run_platform_action(p, &target, action, dry_run) {
            Ok(res) => {
                if action == "check" && res["status"].as_str() != Some("ok") {
                    all_ok = false;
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

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": all_ok,
                "action": action,
                "dry_run": dry_run,
                "results": results,
            }))
            .unwrap_or_default()
        );
    } else if dry_run && action != "check" {
        println!("(dry run: nothing was written)");
    }

    if action == "check" && !all_ok {
        1
    } else {
        0
    }
}
