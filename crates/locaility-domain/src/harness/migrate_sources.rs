// crates/locaility-domain/src/harness/migrate_sources.rs
//! Per-platform source tables and read-only collectors for `locaility harness
//! migrate`. Each collector appends to the shared ScanInventory; duplicate
//! names resolve to the first platform in SOURCE_PLATFORMS priority order.
//! Internal locaility/IDE-bridge MCP servers and secret-looking values are
//! filtered out here so nothing sensitive ever reaches the apply step.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::migrate_scan::{
    is_internal_server, key_looks_secret, resolve, strip_marked_block, value_looks_secret,
    MigratedAgent, MigratedMcp, MigratedRule, MigratedSkill, ScanInventory, MIGRATED_RULES_BEGIN,
    MIGRATED_RULES_END,
};

fn collect_rule_text(source: &str, path: &Path, inv: &mut ScanInventory) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    // Strip the installer-managed locaility rules block, then any previously
    // migrated block; skip files left empty.
    let stripped = match crate::rules::remove_block(Some(&text)) {
        Ok(s) => s,
        Err(e) => {
            inv.warnings
                .push(format!("skipped {}: {e}", path.display()));
            return;
        }
    };
    let stripped = strip_marked_block(&stripped, MIGRATED_RULES_BEGIN, MIGRATED_RULES_END);
    let stripped = stripped.trim().to_string();
    if stripped.is_empty() {
        return;
    }
    inv.rules.push(MigratedRule {
        source: source.to_string(),
        path: path.display().to_string(),
        text: stripped,
    });
}

fn collect_rules_for(source: &str, home: &Path, rel: &str, inv: &mut ScanInventory) {
    let path = resolve(home, rel);
    if !path.is_dir() {
        if path.is_file() {
            collect_rule_text(source, &path, inv);
        }
        return;
    }
    let Ok(rd) = fs::read_dir(&path) else {
        return;
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && matches!(
                    p.extension().and_then(|e| e.to_str()),
                    Some("md") | Some("mdc")
                )
        })
        .collect();
    files.sort();
    for f in files {
        collect_rule_text(source, &f, inv);
    }
}

fn collect_skills_for(source: &str, home: &Path, rel: &str, inv: &mut ScanInventory) {
    let root = resolve(home, rel);
    let Ok(rd) = fs::read_dir(&root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        if !dir.join("SKILL.md").is_file() {
            continue;
        }
        let Some(name) = dir.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        // First platform in priority order wins on duplicate skill names.
        if inv.skills.iter().any(|s| s.name == name) {
            continue;
        }
        inv.skills.push(MigratedSkill {
            source: source.to_string(),
            name,
            root: root.clone(),
            path: dir,
        });
    }
}

fn push_server(source: &str, name: &str, cfg: &Value, inv: &mut ScanInventory) {
    if is_internal_server(name) || inv.mcp.iter().any(|m| m.name == name) {
        return;
    }
    let command = cfg
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_string);
    let args: Vec<String> = cfg
        .get("args")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if command.as_deref().is_some_and(value_looks_secret)
        || args.iter().any(|a| value_looks_secret(a))
    {
        inv.warnings.push(format!(
            "skipped MCP server '{name}': command or args contain a secret-looking value"
        ));
        return;
    }
    let url = cfg.get("url").and_then(Value::as_str).map(str::to_string);
    let mut env = std::collections::BTreeMap::new();
    let mut secret_env = Vec::new();
    if let Some(map) = cfg.get("env").and_then(Value::as_object) {
        for (key, val) in map {
            let Some(val_str) = val.as_str() else {
                continue;
            };
            if key_looks_secret(key) || value_looks_secret(val_str) {
                if !secret_env.iter().any(|k| k == key) {
                    secret_env.push(key.clone());
                }
                if !inv.secret_env_keys.iter().any(|k| k == key) {
                    inv.secret_env_keys.push(key.clone());
                }
                inv.warnings.push(format!(
                    "MCP server '{name}': env var '{key}' looks secret; value not copied"
                ));
            } else {
                env.insert(key.clone(), val_str.to_string());
            }
        }
    }
    inv.mcp.push(MigratedMcp {
        source: source.to_string(),
        name: name.to_string(),
        command,
        args,
        url,
        env,
        secret_env,
    });
}

fn collect_mcp_json(source: &str, home: &Path, rel: &str, pointer: &str, inv: &mut ScanInventory) {
    let path = resolve(home, rel);
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        inv.warnings
            .push(format!("skipped {}: invalid JSON", path.display()));
        return;
    };
    let Some(servers) = v.pointer(pointer).and_then(Value::as_object) else {
        return;
    };
    for (name, cfg) in servers {
        push_server(source, name, cfg, inv);
    }
}

fn collect_mcp_toml(source: &str, home: &Path, rel: &str, inv: &mut ScanInventory) {
    let path = resolve(home, rel);
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    // NOTE: use toml::from_str, not text.parse::<toml::Value>(); the toml 1.x
    // FromStr impl for Value misparses whole documents.
    let Ok(parsed) = toml::from_str::<toml::Value>(&text) else {
        inv.warnings
            .push(format!("skipped {}: invalid TOML", path.display()));
        return;
    };
    let Some(servers) = parsed.get("mcp_servers").and_then(|v| v.as_table()) else {
        return;
    };
    let Ok(v) = serde_json::to_value(servers) else {
        return;
    };
    let Some(obj) = v.as_object() else {
        return;
    };
    for (name, cfg) in obj {
        push_server(source, name, cfg, inv);
    }
}

fn collect_agents_for(source: &str, home: &Path, rel: &str, inv: &mut ScanInventory) {
    let dir = resolve(home, rel);
    let Ok(rd) = fs::read_dir(&dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    files.sort();
    for f in files {
        let Some(name) = f.file_stem().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        if inv.agents.iter().any(|a| a.name == name) {
            continue;
        }
        inv.agents.push(MigratedAgent {
            source: source.to_string(),
            name,
            path: f,
        });
    }
}

fn rules_sources(platform: &str) -> &'static [&'static str] {
    match platform {
        "claude" => &["~/.claude/CLAUDE.md"],
        "codex" => &["~/.codex/AGENTS.md"],
        "gemini" => &["~/.gemini/GEMINI.md"],
        "cursor" => &["~/.cursor/rules"],
        "windsurf" => &["~/.codeium/windsurf/memories/global_rules.md"],
        "cline" => &["~/Documents/Cline/Rules"],
        "roo" => &["~/.roo/rules"],
        "zed" => &["~/.config/zed/AGENTS.md"],
        "grok" => &["~/.grok/AGENTS.md"],
        "shared-agents" => &["~/.agents/AGENTS.md"],
        _ => &[],
    }
}

fn skill_roots(platform: &str) -> &'static [&'static str] {
    match platform {
        "claude" => &["~/.claude/skills"],
        "codex" => &["~/.codex/skills"],
        "gemini" => &["~/.gemini/config/skills", "~/.gemini/antigravity/skills"],
        "cursor" => &["~/.cursor/skills"],
        "shared-agents" => &["~/.agents/skills"],
        _ => &[],
    }
}

fn mcp_json_sources(platform: &str) -> &'static [(&'static str, &'static str)] {
    match platform {
        "claude" => &[
            ("~/.claude.json", "/mcpServers"),
            ("~/.claude/mcp.json", "/mcpServers"),
        ],
        "gemini" => &[
            ("~/.gemini/settings.json", "/mcpServers"),
            ("~/.gemini/config/mcp_config.json", "/mcpServers"),
            ("~/.gemini/antigravity/mcp_config.json", "/mcpServers"),
        ],
        "cursor" => &[("~/.cursor/mcp.json", "/mcpServers")],
        "copilot" => &[("~/.copilot/mcp-config.json", "/mcpServers")],
        "zed" => &[("~/.config/zed/settings.json", "/context_servers")],
        _ => &[],
    }
}

fn mcp_toml_sources(platform: &str) -> &'static [&'static str] {
    match platform {
        "codex" => &["~/.codex/config.toml"],
        _ => &[],
    }
}

fn agent_dirs(platform: &str) -> &'static [&'static str] {
    match platform {
        "claude" => &["~/.claude/agents"],
        "codex" => &["~/.codex/agents"],
        "gemini" => &["~/.gemini/agents"],
        _ => &[],
    }
}

/// Collect everything one source platform offers into `inv`, rooted at `home`.
pub(super) fn scan_platform(platform: &str, home: &Path, inv: &mut ScanInventory) {
    for rel in rules_sources(platform) {
        collect_rules_for(platform, home, rel, inv);
    }
    for rel in skill_roots(platform) {
        collect_skills_for(platform, home, rel, inv);
    }
    for (rel, pointer) in mcp_json_sources(platform) {
        collect_mcp_json(platform, home, rel, pointer, inv);
    }
    for rel in mcp_toml_sources(platform) {
        collect_mcp_toml(platform, home, rel, inv);
    }
    for rel in agent_dirs(platform) {
        collect_agents_for(platform, home, rel, inv);
    }
}
