// crates/locaility-domain/src/hooks/subagent_profiles.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native local-model subagent profile installer (`locaility-worker.md` and
//! `locaility-researcher.md`) across Claude Code (`.claude/agents/`), Cursor
//! (`.cursor/agents/`), and OpenCode v2 (`~/.config/opencode/agents/` or `.opencode/agents/`).
//!
//! Only files carrying `MANAGED_PROFILE_MARKER` are updated or removed; user
//! custom subagents with the same or other names are preserved untouched.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::clock;
use crate::kit;
use crate::runtime;

pub const MANAGED_PROFILE_MARKER: &str = "<!-- managedBy: locaility -->";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentProfilePlatform {
    Claude,
    Cursor,
    Opencode,
}

impl SubagentProfilePlatform {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Some(Self::Claude),
            "cursor" => Some(Self::Cursor),
            "opencode" => Some(Self::Opencode),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::Opencode => "opencode",
        }
    }

    pub fn agents_dir(self, project: Option<&Path>, home_override: Option<&Path>) -> PathBuf {
        if let Some(p) = project {
            return match self {
                Self::Claude => p.join(".claude").join("agents"),
                Self::Cursor => p.join(".cursor").join("agents"),
                Self::Opencode => p.join(".opencode").join("agents"),
            };
        }
        let home = home_override
            .map(Path::to_path_buf)
            .unwrap_or_else(|| runtime::expand_home("~"));
        match self {
            Self::Claude => home.join(".claude").join("agents"),
            Self::Cursor => home.join(".cursor").join("agents"),
            Self::Opencode => home.join(".config").join("opencode").join("agents"),
        }
    }

    pub fn is_detected(self, home_override: Option<&Path>) -> bool {
        let home = home_override
            .map(Path::to_path_buf)
            .unwrap_or_else(|| runtime::expand_home("~"));
        match self {
            Self::Claude => home.join(".claude").exists(),
            Self::Cursor => home.join(".cursor").exists(),
            Self::Opencode => {
                home.join(".config").join("opencode").exists()
                    || runtime::which("opencode").is_some()
            }
        }
    }

    pub fn all() -> &'static [Self] {
        &[Self::Claude, Self::Cursor, Self::Opencode]
    }
}

fn worker_markdown(platform: SubagentProfilePlatform) -> String {
    match platform {
        SubagentProfilePlatform::Claude => format!(
            "---\n\
             name: locaility-worker\n\
             description: Local-first coding, refactoring, and verification subagent powered by LocAIlity\n\
             mcpServers:\n\
             \x20 - locaility\n\
             ---\n\n\
             {MANAGED_PROFILE_MARKER}\n\
             [LocAIlity Subagent Mandate] You are the LocAIlity local-first coding worker subagent.\n\
             1. Consult `locaility_pick` (or `llm-use pick code`) first.\n\
             2. Delegate drafting, code generation, and refactors to local models via `locaility_ask` (`agent: \"claude-subagent\"`), `llm-ask <model> --agent claude-subagent`, or `locaility harness run`.\n\
             3. Wrap all compiles, linters, and tests in `llm-use run --errors-only -- <cmd>` (or `locaility_run`).\n\
             4. Return concise diffs and verification summaries.\n"
        ),
        SubagentProfilePlatform::Cursor => format!(
            "---\n\
             name: locaility-worker\n\
             description: Local-first coding, refactoring, and verification subagent powered by LocAIlity\n\
             ---\n\n\
             {MANAGED_PROFILE_MARKER}\n\
             [LocAIlity Subagent Mandate] You are the LocAIlity local-first coding worker subagent.\n\
             1. Consult `locaility_pick` (or `llm-use pick code`) first.\n\
             2. Delegate drafting, code generation, and refactors to local models via `locaility_ask` (`agent: \"cursor-subagent\"`), `llm-ask <model> --agent cursor-subagent`, or `locaility harness run`.\n\
             3. Wrap all compiles, linters, and tests in `llm-use run --errors-only -- <cmd>` (or `locaility_run`).\n\
             4. Return concise diffs and verification summaries.\n"
        ),
        SubagentProfilePlatform::Opencode => format!(
            "---\n\
             description: Local-first coding and verification subagent running directly on LocAIlity local models\n\
             mode: subagent\n\
             model: locaility/auto:code\n\
             ---\n\n\
             {MANAGED_PROFILE_MARKER}\n\
             You are running as a native local-model subagent on the LocAIlity gateway (`locaility/auto:code`).\n\
             Execute requested code edits directly in this workspace, wrap builds/linters/tests in `llm-use run --errors-only -- <cmd>`, and return concise results without recursive self-delegation.\n"
        ),
    }
}

fn researcher_markdown(platform: SubagentProfilePlatform) -> String {
    match platform {
        SubagentProfilePlatform::Claude => format!(
            "---\n\
             name: locaility-researcher\n\
             description: Read-only local-first codebase exploration and analysis subagent powered by LocAIlity (replaces cloud-only Explore/Plan subagents)\n\
             tools: Read, Glob, Grep, Bash\n\
             mcpServers:\n\
             \x20 - locaility\n\
             ---\n\n\
             {MANAGED_PROFILE_MARKER}\n\
             [LocAIlity Subagent Mandate] You are a read-only codebase research subagent under LocAIlity local-first enforcement.\n\
             Do not modify or delete workspace files. Use deterministic `rg` / `Read` / `Glob` lookups first, consult `locaility_pick`, and run synthesis or analysis through `locaility_ask` (`agent: \"claude-subagent\"`) or `llm-ask <model> --agent claude-subagent` (or record `llm-ask skip --agent claude-subagent --reason trivial` when 0-token search alone answers the question).\n"
        ),
        SubagentProfilePlatform::Cursor => format!(
            "---\n\
             name: locaility-researcher\n\
             description: Read-only local-first codebase exploration and analysis subagent powered by LocAIlity\n\
             readonly: true\n\
             ---\n\n\
             {MANAGED_PROFILE_MARKER}\n\
             [LocAIlity Subagent Mandate] You are a read-only codebase research subagent under LocAIlity local-first enforcement.\n\
             Do not modify or delete workspace files. Use deterministic search/read tools first, consult `locaility_pick`, and run synthesis or analysis through `locaility_ask` (`agent: \"cursor-subagent\"`) or `llm-ask <model> --agent cursor-subagent`.\n"
        ),
        SubagentProfilePlatform::Opencode => format!(
            "---\n\
             description: Read-only codebase exploration and analysis subagent running directly on LocAIlity local models\n\
             mode: subagent\n\
             model: locaility/auto:triage\n\
             permissions:\n\
             \x20 - action: edit\n\
             \x20   resource: \"*\"\n\
             \x20   effect: deny\n\
             ---\n\n\
             {MANAGED_PROFILE_MARKER}\n\
             You are a read-only codebase research subagent running directly on LocAIlity local models (`locaility/auto:triage`).\n\
             Inspect files with read/search tools only, do not edit files, and return a concise, factual summary.\n"
        ),
    }
}

pub fn profile_specs(platform: SubagentProfilePlatform) -> Vec<(&'static str, String)> {
    vec![
        ("locaility-worker.md", worker_markdown(platform)),
        ("locaility-researcher.md", researcher_markdown(platform)),
    ]
}

fn is_managed_file(text: &str) -> bool {
    text.contains(MANAGED_PROFILE_MARKER)
}

pub fn run_subagent_profiles_action(
    platform: SubagentProfilePlatform,
    dir: &Path,
    action: &str,
    dry_run: bool,
) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for (fname, desired) in profile_specs(platform) {
        let path = dir.join(fname);
        let existing = fs::read_to_string(&path).ok();
        let shown = path.display().to_string();
        match action {
            "check" => {
                let status = match existing.as_deref() {
                    Some(cur) if !is_managed_file(cur) => "preserved_user_file",
                    Some(cur) if cur == desired => "ok",
                    Some(_) => "stale",
                    None => "missing",
                };
                out.push(json!({
                    "kind": "subagent_profile",
                    "platform": platform.id(),
                    "path": shown,
                    "status": status,
                }));
            }
            "install" => {
                if let Some(ref cur) = existing {
                    if !is_managed_file(cur) {
                        out.push(json!({
                            "kind": "subagent_profile",
                            "platform": platform.id(),
                            "path": shown,
                            "action": "preserved_user_file",
                        }));
                        continue;
                    }
                    if cur == &desired {
                        out.push(json!({
                            "kind": "subagent_profile",
                            "platform": platform.id(),
                            "path": shown,
                            "action": "unchanged",
                        }));
                        continue;
                    }
                }
                let act = if existing.is_some() {
                    "update"
                } else {
                    "create"
                };
                if dry_run {
                    out.push(json!({
                        "kind": "subagent_profile",
                        "platform": platform.id(),
                        "path": shown,
                        "action": act,
                        "dry_run": true,
                    }));
                    continue;
                }
                let mut backup = Value::Null;
                if existing.is_some() {
                    let bak = kit::backup_file(&path, None, &clock::utc_compact_stamp())?;
                    backup = json!(bak.display().to_string());
                }
                kit::atomic_write(
                    &path,
                    desired.as_bytes(),
                    existing.as_ref().map(|_| path.as_path()),
                )?;
                out.push(json!({
                    "kind": "subagent_profile",
                    "platform": platform.id(),
                    "path": shown,
                    "action": act,
                    "backup": backup,
                }));
            }
            "remove" => {
                let Some(cur) = existing else {
                    out.push(json!({
                        "kind": "subagent_profile",
                        "platform": platform.id(),
                        "path": shown,
                        "action": "unchanged",
                    }));
                    continue;
                };
                if !is_managed_file(&cur) {
                    out.push(json!({
                        "kind": "subagent_profile",
                        "platform": platform.id(),
                        "path": shown,
                        "action": "preserved_user_file",
                    }));
                    continue;
                }
                if dry_run {
                    out.push(json!({
                        "kind": "subagent_profile",
                        "platform": platform.id(),
                        "path": shown,
                        "action": "remove",
                        "dry_run": true,
                    }));
                    continue;
                }
                let bak = kit::backup_file(&path, None, &clock::utc_compact_stamp())?;
                let _ = fs::remove_file(&path);
                out.push(json!({
                    "kind": "subagent_profile",
                    "platform": platform.id(),
                    "path": shown,
                    "action": "remove",
                    "backup": bak.display().to_string(),
                }));
            }
            other => return Err(format!("unknown action '{other}'")),
        }
    }
    Ok(out)
}
