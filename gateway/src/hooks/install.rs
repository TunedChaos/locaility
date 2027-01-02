// gateway/src/hooks/install.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install, check, and remove native `locaility hook` wiring across supported
//! hook-capable agent platforms (Claude Code, Antigravity, Cursor, Gemini CLI,
//! and generic JSON adapter; issue #63).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::cli_kit::take_opt_val;
use crate::clock;
use crate::kit;
use crate::runtime;

pub use super::install_specs::{apply_hooks_json, remove_hooks_json};
use super::subagent_profiles::{run_subagent_profiles_action, SubagentProfilePlatform};

pub const AGY_HOOK_GROUP: &str = "locaility-enforce";
pub const AGY_PRE_TOOL_MATCHER: &str =
    "run_command|write_file|edit_file|read_file|call_mcp_tool|mcp_.*|locaility_.*|invoke_subagent|define_subagent|run_workflow|swarm";
pub const AGY_POST_TOOL_MATCHER: &str =
    "run_command|write_file|edit_file|call_mcp_tool|mcp_.*|locaility_.*|invoke_subagent|define_subagent|run_workflow|swarm";

const HOOKS_USAGE: &str = "usage: locaility hooks <install|check|remove> [--platform claude|antigravity|cursor|gemini|opencode|generic|git] [--project DIR] [--all] [--out PATH] [--dry-run] [--json]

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
    let mut profile_plats: Vec<SubagentProfilePlatform> = Vec::new();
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
                Ok(v) if v.trim().eq_ignore_ascii_case("opencode") => {
                    profile_plats.push(SubagentProfilePlatform::Opencode);
                }
                Ok(v) => match HookPlatform::parse(&v) {
                    Some(p) => {
                        plats.push(p);
                        if let Some(sp) = SubagentProfilePlatform::parse(&v) {
                            profile_plats.push(sp);
                        }
                    }
                    None => {
                        eprintln!(
                            "locaility hooks: unknown platform '{v}' (expected claude|antigravity|cursor|gemini|opencode|generic|git)"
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

    if out_path.is_some() && plats.is_empty() && profile_plats.is_empty() && !want_git {
        plats.push(HookPlatform::Generic);
    }
    let explicit_filter = !plats.is_empty() || !profile_plats.is_empty() || want_git;
    let selected: Vec<HookPlatform> = if explicit_filter {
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
    let selected_profiles: Vec<SubagentProfilePlatform> = if out_path.is_some() {
        Vec::new()
    } else if explicit_filter {
        profile_plats
    } else if all {
        SubagentProfilePlatform::all().to_vec()
    } else {
        SubagentProfilePlatform::all()
            .iter()
            .copied()
            .filter(|p| p.is_detected(None))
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

    for sp in selected_profiles {
        let agents_dir = sp.agents_dir(project.as_deref(), None);
        match run_subagent_profiles_action(sp, &agents_dir, action, dry_run) {
            Ok(items) => {
                for item in items {
                    if action == "check"
                        && !matches!(item["status"].as_str(), Some("ok" | "preserved_user_file"))
                    {
                        all_ok = false;
                    }
                    if matches!(
                        item["action"].as_str(),
                        Some("create" | "update" | "remove")
                    ) && !dry_run
                    {
                        any_changed = true;
                    }
                    if !as_json {
                        let verb = item
                            .get("status")
                            .or_else(|| item.get("action"))
                            .and_then(Value::as_str)
                            .unwrap_or("ok");
                        let prefix = if dry_run
                            && !matches!(verb, "unchanged" | "preserved_user_file")
                            && action != "check"
                        {
                            format!("would {verb}")
                        } else {
                            verb.to_string()
                        };
                        let shown = item.get("path").and_then(Value::as_str).unwrap_or("");
                        println!("  {prefix:<12} {:<12} {shown}", sp.id());
                    }
                    results.push(item);
                }
            }
            Err(e) => {
                all_ok = false;
                if !as_json {
                    eprintln!(
                        "  ERROR        {:<12} {}: {e}",
                        sp.id(),
                        agents_dir.display()
                    );
                }
                results.push(json!({
                    "kind": "subagent_profile",
                    "platform": sp.id(),
                    "path": agents_dir.display().to_string(),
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
