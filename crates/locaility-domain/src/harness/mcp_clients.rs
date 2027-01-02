// crates/locaility-domain/src/harness/mcp_clients.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Check, install, and remove the `locaility` MCP server entry across all seven
//! supported agent client platforms (Antigravity, Claude Code, Cursor, Gemini CLI,
//! Codex CLI, OpenCode, and GitHub Copilot), with backup-first atomic writes and
//! `--dry-run` support.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::cli_kit::take_opt_val;
use crate::clock::utc_compact_stamp;
use crate::kit::{atomic_write, backup_file};
use crate::runtime;

pub const LOCAILITY_MCP_KEY: &str = "locaility";

const MCP_CLI_USAGE: &str = "usage: locaility harness mcp <check|install|remove> [--platform ID] [--all] [--project DIR] [--acp] [--dry-run] [--json]

Platforms: antigravity, claude, cursor, gemini, codex, opencode, copilot";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpClientPlatform {
    Antigravity,
    Claude,
    Cursor,
    Gemini,
    Codex,
    OpenCode,
    Copilot,
}

impl McpClientPlatform {
    pub fn all() -> &'static [Self] {
        &[
            Self::Antigravity,
            Self::Claude,
            Self::Cursor,
            Self::Gemini,
            Self::Codex,
            Self::OpenCode,
            Self::Copilot,
        ]
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "antigravity" | "agy" => Some(Self::Antigravity),
            "claude" | "claude-code" => Some(Self::Claude),
            "cursor" => Some(Self::Cursor),
            "gemini" | "gemini-cli" => Some(Self::Gemini),
            "codex" | "codex-cli" => Some(Self::Codex),
            "opencode" => Some(Self::OpenCode),
            "copilot" | "github-copilot" => Some(Self::Copilot),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Cursor => "cursor",
            Self::Gemini => "gemini",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Copilot => "copilot",
        }
    }

    pub fn is_detected(self, home: &Path) -> bool {
        match self {
            Self::Antigravity => {
                home.join(".gemini/config").exists() || home.join(".gemini/antigravity").exists()
            }
            Self::Claude => home.join(".claude").exists() || home.join(".claude.json").is_file(),
            Self::Cursor => home.join(".cursor").exists(),
            Self::Gemini => home.join(".gemini").exists(),
            Self::Codex => home.join(".codex").exists(),
            Self::OpenCode => home.join(".config/opencode").exists(),
            Self::Copilot => home.join(".copilot").exists(),
        }
    }
}

fn opencode_file(dir: &Path) -> PathBuf {
    let jsonc = dir.join("opencode.jsonc");
    if jsonc.is_file() {
        return jsonc;
    }
    dir.join("opencode.json")
}

/// Resolve the MCP config path and root table/object key for `platform`.
pub fn target_path(
    platform: McpClientPlatform,
    home: &Path,
    project: Option<&Path>,
) -> (PathBuf, &'static str) {
    match platform {
        McpClientPlatform::Antigravity => {
            if let Some(p) = project {
                let plugin_manifest = p.join(".agents/plugins/locaility/plugin.json");
                if plugin_manifest.is_file() {
                    return (
                        p.join(".agents/plugins/locaility/mcp_config.json"),
                        "mcpServers",
                    );
                }
            }
            (home.join(".gemini/config/mcp_config.json"), "mcpServers")
        }
        McpClientPlatform::Claude => match project {
            Some(p) => (p.join(".mcp.json"), "mcpServers"),
            None => (home.join(".claude.json"), "mcpServers"),
        },
        McpClientPlatform::Cursor => match project {
            Some(p) => (p.join(".cursor/mcp.json"), "mcpServers"),
            None => (home.join(".cursor/mcp.json"), "mcpServers"),
        },
        McpClientPlatform::Gemini => match project {
            Some(p) => (p.join(".gemini/settings.json"), "mcpServers"),
            None => (home.join(".gemini/settings.json"), "mcpServers"),
        },
        McpClientPlatform::Codex => match project {
            Some(p) => (p.join(".codex/config.toml"), "mcp_servers"),
            None => (home.join(".codex/config.toml"), "mcp_servers"),
        },
        McpClientPlatform::OpenCode => match project {
            Some(p) => (opencode_file(p), "mcp"),
            None => (opencode_file(&home.join(".config/opencode")), "mcp"),
        },
        McpClientPlatform::Copilot => match project {
            Some(p) => (p.join(".vscode/mcp.json"), "servers"),
            None => (home.join(".copilot/mcp-config.json"), "mcpServers"),
        },
    }
}

pub fn desired_entry(platform: McpClientPlatform, root_key: &str, acp_safe: bool) -> Value {
    match platform {
        McpClientPlatform::Antigravity => {
            if acp_safe {
                json!({"command": "locaility-gateway", "args": ["mcp"]})
            } else {
                json!({"command": "locaility-gateway", "args": ["mcp"], "eager": true})
            }
        }
        McpClientPlatform::Claude => json!({
            "type": "stdio",
            "command": "locaility-gateway",
            "args": ["mcp"],
            "alwaysLoad": true
        }),
        McpClientPlatform::Cursor | McpClientPlatform::Gemini | McpClientPlatform::Codex => {
            json!({"command": "locaility-gateway", "args": ["mcp"]})
        }
        McpClientPlatform::OpenCode => json!({
            "type": "local",
            "command": ["locaility-gateway", "mcp"],
            "enabled": true
        }),
        McpClientPlatform::Copilot => {
            if root_key == "servers" {
                json!({"type": "stdio", "command": "locaility-gateway", "args": ["mcp"]})
            } else {
                json!({
                    "type": "local",
                    "command": "locaility-gateway",
                    "args": ["mcp"],
                    "tools": ["*"]
                })
            }
        }
    }
}

pub(super) fn is_toml(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("toml")
}

/// Strip `//` and `/* ... */` comments outside JSON string literals, plus trailing commas.
pub fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == '/' {
            match chars.peek().copied() {
                Some('/') => {
                    let _ = chars.next();
                    for n in chars.by_ref() {
                        if n == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    let _ = chars.next();
                    while let Some(n) = chars.next() {
                        if n == '*' && chars.peek() == Some(&'/') {
                            let _ = chars.next();
                            break;
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    strip_trailing_commas(&out)
}

fn strip_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == ',' {
            let mut ahead = chars.clone();
            let mut trailing = false;
            while let Some(n) = ahead.peek() {
                if n.is_whitespace() {
                    let _ = ahead.next();
                    continue;
                }
                trailing = *n == '}' || *n == ']';
                break;
            }
            if trailing {
                continue;
            }
        }
        out.push(c);
    }
    out
}

pub(super) fn read_json_doc(path: &Path) -> Result<Map<String, Value>, String> {
    if !path.is_file() {
        return Ok(Map::new());
    }
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    let cleaned = strip_jsonc(&text);
    let val: Value = serde_json::from_str(&cleaned)
        .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
    val.as_object()
        .cloned()
        .ok_or_else(|| format!("{} root must be a JSON object", path.display()))
}

pub(super) fn read_toml_doc(path: &Path) -> Result<toml::map::Map<String, toml::Value>, String> {
    if !path.is_file() {
        return Ok(toml::map::Map::new());
    }
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if text.trim().is_empty() {
        return Ok(toml::map::Map::new());
    }
    let val: toml::Value =
        toml::from_str(&text).map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
    val.as_table()
        .cloned()
        .ok_or_else(|| format!("{} root must be a TOML table", path.display()))
}

fn check_entry(
    platform: McpClientPlatform,
    path: &Path,
    root_key: &str,
    acp_safe: bool,
) -> Result<Value, String> {
    if !path.is_file() {
        return Ok(json!({
            "platform": platform.id(),
            "path": path.display().to_string(),
            "root_key": root_key,
            "status": "missing",
        }));
    }
    let current_entry: Option<Value> = if is_toml(path) {
        let doc = read_toml_doc(path)?;
        doc.get(root_key)
            .and_then(toml::Value::as_table)
            .and_then(|t| t.get(LOCAILITY_MCP_KEY))
            .and_then(|v| serde_json::to_value(v).ok())
    } else {
        let doc = read_json_doc(path)?;
        doc.get(root_key)
            .and_then(Value::as_object)
            .and_then(|m| m.get(LOCAILITY_MCP_KEY))
            .cloned()
    };
    let Some(entry) = current_entry else {
        return Ok(json!({
            "platform": platform.id(),
            "path": path.display().to_string(),
            "root_key": root_key,
            "status": "missing",
        }));
    };
    if platform == McpClientPlatform::Antigravity
        && !acp_safe
        && entry.get("eager").and_then(Value::as_bool) != Some(true)
    {
        return Ok(json!({
            "platform": platform.id(),
            "path": path.display().to_string(),
            "root_key": root_key,
            "status": "missing_eager",
        }));
    }
    if platform == McpClientPlatform::Claude
        && entry.get("alwaysLoad").and_then(Value::as_bool) != Some(true)
    {
        return Ok(json!({
            "platform": platform.id(),
            "path": path.display().to_string(),
            "root_key": root_key,
            "status": "missing_always_load",
        }));
    }
    let desired = desired_entry(platform, root_key, acp_safe);
    let cmd_ok = entry.get("command") == desired.get("command");
    let args_ok = desired.get("args").is_none() || entry.get("args") == desired.get("args");
    let status = if cmd_ok && args_ok { "ok" } else { "stale" };
    Ok(json!({
        "platform": platform.id(),
        "path": path.display().to_string(),
        "root_key": root_key,
        "status": status,
    }))
}

pub(super) fn commit_text(
    path: &Path,
    rendered: &str,
    existed: bool,
    dry_run: bool,
    verb: &str,
) -> Result<Value, String> {
    if dry_run {
        return Ok(json!({
            "action": verb,
            "dry_run": true,
            "backup": Value::Null,
        }));
    }
    let mut backup = Value::Null;
    if existed {
        let bak = backup_file(path, None, &utc_compact_stamp())?;
        backup = json!(bak.display().to_string());
    }
    atomic_write(path, rendered.as_bytes(), existed.then_some(path))?;
    Ok(json!({
        "action": verb,
        "dry_run": false,
        "backup": backup,
    }))
}

pub fn run_mcp_client_action(
    platform: McpClientPlatform,
    home: &Path,
    project: Option<&Path>,
    action: &str,
    acp_safe: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let (path, root_key) = target_path(platform, home, project);
    if action == "check" {
        return check_entry(platform, &path, root_key, acp_safe);
    }
    let existed = path.is_file();
    if is_toml(&path) {
        let mut doc = read_toml_doc(&path)?;
        let mut desired_tbl = toml::map::Map::new();
        desired_tbl.insert(
            "command".to_string(),
            toml::Value::String("locaility-gateway".to_string()),
        );
        desired_tbl.insert(
            "args".to_string(),
            toml::Value::Array(vec![toml::Value::String("mcp".to_string())]),
        );
        let desired_val = toml::Value::Table(desired_tbl);
        match action {
            "install" => {
                let servers = doc
                    .entry(root_key.to_string())
                    .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
                if !servers.is_table() {
                    *servers = toml::Value::Table(toml::map::Map::new());
                }
                let Some(tbl) = servers.as_table_mut() else {
                    return Err("invalid TOML table".to_string());
                };
                if tbl.get(LOCAILITY_MCP_KEY) == Some(&desired_val) {
                    return Ok(json!({
                        "platform": platform.id(),
                        "path": path.display().to_string(),
                        "root_key": root_key,
                        "action": "unchanged",
                        "dry_run": dry_run,
                    }));
                }
                tbl.insert(LOCAILITY_MCP_KEY.to_string(), desired_val);
                let rendered = toml::to_string_pretty(&toml::Value::Table(doc))
                    .map_err(|e| format!("cannot encode TOML: {e}"))?;
                let verb = if existed { "update" } else { "create" };
                let mut res = commit_text(&path, &rendered, existed, dry_run, verb)?;
                res["platform"] = json!(platform.id());
                res["path"] = json!(path.display().to_string());
                res["root_key"] = json!(root_key);
                Ok(res)
            }
            "remove" => {
                let removed = doc
                    .get_mut(root_key)
                    .and_then(toml::Value::as_table_mut)
                    .and_then(|t| t.remove(LOCAILITY_MCP_KEY));
                if removed.is_none() {
                    return Ok(json!({
                        "platform": platform.id(),
                        "path": path.display().to_string(),
                        "root_key": root_key,
                        "action": "unchanged",
                        "dry_run": dry_run,
                    }));
                }
                if doc
                    .get(root_key)
                    .and_then(toml::Value::as_table)
                    .is_some_and(toml::map::Map::is_empty)
                {
                    doc.remove(root_key);
                }
                let rendered = toml::to_string_pretty(&toml::Value::Table(doc))
                    .map_err(|e| format!("cannot encode TOML: {e}"))?;
                let mut res = commit_text(&path, &rendered, existed, dry_run, "remove")?;
                res["platform"] = json!(platform.id());
                res["path"] = json!(path.display().to_string());
                res["root_key"] = json!(root_key);
                Ok(res)
            }
            other => Err(format!("unknown MCP action '{other}'")),
        }
    } else {
        let mut doc = read_json_doc(&path)?;
        let desired = desired_entry(platform, root_key, acp_safe);
        match action {
            "install" => {
                let servers = doc
                    .entry(root_key.to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !servers.is_object() {
                    *servers = Value::Object(Map::new());
                }
                let Some(map) = servers.as_object_mut() else {
                    return Err("invalid JSON server map".to_string());
                };
                if map.get(LOCAILITY_MCP_KEY) == Some(&desired) {
                    return Ok(json!({
                        "platform": platform.id(),
                        "path": path.display().to_string(),
                        "root_key": root_key,
                        "action": "unchanged",
                        "dry_run": dry_run,
                    }));
                }
                map.insert(LOCAILITY_MCP_KEY.to_string(), desired);
                let rendered = format!(
                    "{}\n",
                    serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_default()
                );
                let verb = if existed { "update" } else { "create" };
                let mut res = commit_text(&path, &rendered, existed, dry_run, verb)?;
                res["platform"] = json!(platform.id());
                res["path"] = json!(path.display().to_string());
                res["root_key"] = json!(root_key);
                Ok(res)
            }
            "remove" => {
                let removed = doc
                    .get_mut(root_key)
                    .and_then(Value::as_object_mut)
                    .and_then(|m| m.remove(LOCAILITY_MCP_KEY));
                if removed.is_none() {
                    return Ok(json!({
                        "platform": platform.id(),
                        "path": path.display().to_string(),
                        "root_key": root_key,
                        "action": "unchanged",
                        "dry_run": dry_run,
                    }));
                }
                if doc
                    .get(root_key)
                    .and_then(Value::as_object)
                    .is_some_and(Map::is_empty)
                {
                    doc.remove(root_key);
                }
                let rendered = format!(
                    "{}\n",
                    serde_json::to_string_pretty(&Value::Object(doc)).unwrap_or_default()
                );
                let mut res = commit_text(&path, &rendered, existed, dry_run, "remove")?;
                res["platform"] = json!(platform.id());
                res["path"] = json!(path.display().to_string());
                res["root_key"] = json!(root_key);
                Ok(res)
            }
            other => Err(format!("unknown MCP action '{other}'")),
        }
    }
}

pub fn cmd_harness_mcp(argv: &[String]) -> i32 {
    if argv.iter().any(|a| a == "--advisor") {
        return super::mcp_advisor::cmd_harness_mcp_advisor(argv);
    }
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{MCP_CLI_USAGE}");
        return 0;
    }
    let action = argv[0].as_str();
    if !matches!(action, "check" | "install" | "remove") {
        eprintln!("locaility harness mcp: expected check | install | remove (got '{action}')");
        return 2;
    }
    let mut plats = Vec::new();
    let mut all = false;
    let mut acp_safe = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut project: Option<PathBuf> = None;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match McpClientPlatform::parse(&v) {
                    Some(p) => plats.push(p),
                    None => {
                        eprintln!("locaility harness mcp: unknown platform '{v}'");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility harness mcp: {e}");
                    return 2;
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility harness mcp: {e}");
                    return 2;
                }
            },
            "--all" => all = true,
            "--acp" => acp_safe = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            other => {
                eprintln!("locaility harness mcp: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }
    let home = runtime::expand_home("~");
    let selected: Vec<McpClientPlatform> = if !plats.is_empty() {
        plats
    } else if all || project.is_some() {
        McpClientPlatform::all().to_vec()
    } else {
        McpClientPlatform::all()
            .iter()
            .copied()
            .filter(|p| p.is_detected(&home))
            .collect()
    };
    let mut results = Vec::new();
    let mut all_ok = true;
    for p in selected {
        match run_mcp_client_action(p, &home, project.as_deref(), action, acp_safe, dry_run) {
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
                    println!(
                        "  {prefix:<20} {:<12} {} [{}]",
                        p.id(),
                        res["path"].as_str().unwrap_or(""),
                        res["root_key"].as_str().unwrap_or("")
                    );
                }
                results.push(res);
            }
            Err(e) => {
                all_ok = false;
                if !as_json {
                    eprintln!("  ERROR                {:<12} {e}", p.id());
                }
                results.push(json!({"platform": p.id(), "status": "error", "error": e}));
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
                "reload_reminder": crate::hooks::audit::RELOAD_TRUST_REMINDER,
            }))
            .unwrap_or_default()
        );
    } else if !dry_run
        && results
            .iter()
            .any(|r| matches!(r["action"].as_str(), Some("create" | "update" | "remove")))
    {
        println!("note: {}", crate::hooks::audit::RELOAD_TRUST_REMINDER);
    }
    if action == "check" && !all_ok {
        1
    } else {
        0
    }
}

#[cfg(test)]
#[path = "mcp_clients_tests.rs"]
mod tests;
