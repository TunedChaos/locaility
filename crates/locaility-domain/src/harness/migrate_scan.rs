// crates/locaility-domain/src/harness/migrate_scan.rs
//! Inventory model and secret-sanitization helpers for capability-aware
//! selective migration. Discovery lives in migrate_sources.rs; applying lives
//! in migrate_apply.rs and migrate_mcp.rs. Nothing here writes anything, and
//! secret-looking env values are never copied: only their key names and
//! warnings are recorded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::runtime;

/// Source platforms scanned by `locaility harness migrate`.
pub const SOURCE_PLATFORMS: &[&str] = &[
    "claude",
    "codex",
    "gemini",
    "cursor",
    "windsurf",
    "cline",
    "roo",
    "zed",
    "grok",
    "shared-agents",
];

/// Markers of a previously migrated rules block. Stripped before re-scan so
/// re-running migrate stays idempotent.
pub const MIGRATED_RULES_BEGIN: &str = "<!-- BEGIN locaility migrated-rules -->";
pub const MIGRATED_RULES_END: &str = "<!-- END locaility migrated-rules -->";

const SECRET_KEY_MARKERS: &[&str] = &[
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "AUTH",
    "CREDENTIAL",
    "APIKEY",
    "PRIVATE",
];
const SECRET_VALUE_PREFIXES: &[&str] = &["sk-", "ghp_", "github_pat_", "hf_", "AKIA", "xox"];

#[derive(Debug, Clone)]
pub struct MigratedRule {
    pub source: String,
    pub path: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct MigratedSkill {
    pub source: String,
    pub name: String,
    /// Skill root the skill was found under; used for native-skill-dir skips.
    pub root: PathBuf,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct MigratedMcp {
    pub source: String,
    pub name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    /// Non-secret env values, copied verbatim.
    pub env: BTreeMap<String, String>,
    /// Names of secret-looking env vars; their values are never copied.
    pub secret_env: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct MigratedAgent {
    pub source: String,
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Default)]
pub struct ScanInventory {
    pub rules: Vec<MigratedRule>,
    pub skills: Vec<MigratedSkill>,
    pub mcp: Vec<MigratedMcp>,
    pub agents: Vec<MigratedAgent>,
    /// Env key names that looked secret anywhere in the scan.
    pub secret_env_keys: Vec<String>,
    pub warnings: Vec<String>,
}

/// Resolve a `~`-relative source path against `home` (test injection point).
pub fn resolve(home: &Path, rel: &str) -> PathBuf {
    match rel.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => runtime::expand_home(rel),
    }
}

pub fn key_looks_secret(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SECRET_KEY_MARKERS.iter().any(|m| upper.contains(m))
}

pub fn value_looks_secret(value: &str) -> bool {
    SECRET_VALUE_PREFIXES.iter().any(|p| value.starts_with(p))
        || value.contains("Bearer ")
        || value.contains("-----BEGIN ")
}

pub fn is_internal_server(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("locaility") || lower.contains("bridge")
}

/// Remove one `begin`..`end` marked span (inclusive), keeping everything else.
pub fn strip_marked_block(text: &str, begin: &str, end: &str) -> String {
    let Some(b) = text.find(begin) else {
        return text.to_string();
    };
    let Some(rel) = text[b..].find(end) else {
        return text[..b].to_string();
    };
    format!("{}{}", &text[..b], &text[b + rel + end.len()..])
}

/// Scan every source platform except `target_id` (and except platforms not in
/// `from_filter` when the filter is non-empty), rooted at the real home.
/// Read-only.
pub fn scan_inventory(target_id: &str, from_filter: &[String]) -> ScanInventory {
    scan_inventory_home(target_id, from_filter, &runtime::expand_home("~"))
}

/// Same as `scan_inventory` but rooted at `home`; used by tests and callers
/// that need an explicit source root.
pub fn scan_inventory_home(target_id: &str, from_filter: &[String], home: &Path) -> ScanInventory {
    let mut inv = ScanInventory::default();
    for platform in SOURCE_PLATFORMS {
        if *platform == target_id {
            continue;
        }
        if !from_filter.is_empty() && !from_filter.iter().any(|f| f == platform) {
            continue;
        }
        super::migrate_sources::scan_platform(platform, home, &mut inv);
    }
    inv
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn tmp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("locaility-migrate-scan-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn secret_value() -> String {
        // Built dynamically so no literal token-like string lands in the repo.
        format!("{}{}", "sk-", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4")
    }

    #[test]
    fn secret_detection_covers_keys_values_and_internal_servers() {
        assert!(key_looks_secret("MY_API_KEY"));
        assert!(key_looks_secret("github_token"));
        assert!(key_looks_secret("PRIVATE_CERT"));
        assert!(!key_looks_secret("HOME"));
        assert!(value_looks_secret(&secret_value()));
        assert!(value_looks_secret(&format!("{}short", "ghp_")));
        assert!(value_looks_secret("Bearer abc"));
        assert!(value_looks_secret("-----BEGIN RSA PRIVATE KEY-----"));
        assert!(!value_looks_secret("/usr/bin/npx"));
        assert!(is_internal_server("locaility-gateway"));
        assert!(is_internal_server("windsurf-ide-bridge"));
        assert!(!is_internal_server("github"));
    }

    #[test]
    fn strip_marked_block_removes_inclusive_span() {
        let text = format!("keep\n{MIGRATED_RULES_BEGIN}\ngone\n{MIGRATED_RULES_END}\ntail\n");
        let stripped = strip_marked_block(&text, MIGRATED_RULES_BEGIN, MIGRATED_RULES_END);
        // The span itself is removed; the newline that followed the end marker
        // stays, leaving a blank line. Callers (apply_rules, append_yaml_mcp)
        // trim_end before writing.
        assert_eq!(stripped, "keep\n\ntail\n");
    }

    #[test]
    fn rules_strip_managed_and_migrated_blocks_and_skip_empty() {
        let home = tmp_home("rules");
        let claude = home.join(".claude");
        fs::create_dir_all(&claude).unwrap();
        fs::write(
            claude.join("CLAUDE.md"),
            format!(
                "User notes\n{}\nmanaged rules here\n{}\n\n{MIGRATED_RULES_BEGIN}\nold migrated\n{MIGRATED_RULES_END}\n",
                crate::rules::BEGIN,
                crate::rules::END
            ),
        )
        .unwrap();
        // A file holding only managed blocks must be skipped as empty.
        fs::write(
            claude.join("empty.md"),
            format!("{}\nx\n{}", crate::rules::BEGIN, crate::rules::END),
        )
        .unwrap();
        let inv = scan_inventory_home("opencode", &[], &home);
        assert_eq!(inv.rules.len(), 1);
        assert_eq!(inv.rules[0].source, "claude");
        assert!(inv.rules[0].text.contains("User notes"));
        assert!(!inv.rules[0].text.contains("managed rules here"));
        assert!(!inv.rules[0].text.contains("old migrated"));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn skills_agents_and_mcp_discovery_with_secret_sanitization() {
        let home = tmp_home("full");
        // Skills: one valid, one without SKILL.md.
        let skill = home.join(".claude/skills/demo-skill");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "# Demo\n").unwrap();
        fs::create_dir_all(home.join(".claude/skills/notaskill")).unwrap();
        // Custom agents.
        let agents = home.join(".claude/agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(agents.join("reviewer.md"), "# Reviewer\n").unwrap();
        // MCP: JSON with a secret env value, an internal server, and a plain
        // server; TOML with a plain server.
        fs::write(
            home.join(".claude.json"),
            json!({
                "mcpServers": {
                    "github": {
                        "command": "npx",
                        "args": ["-y", "@modelcontextprotocol/server-github"],
                        "env": {"GITHUB_TOKEN": secret_value(), "HOME_DIR": "/tmp"}
                    },
                    "locaility-gateway": {"command": "locaility-gateway", "args": ["mcp"]},
                    "weather": {"url": "https://example.com/mcp"}
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::write(
            home.join(".codex/config.toml"),
            "[mcp_servers.plain]\ncommand = \"echo\"\nargs = [\"hi\"]\n",
        )
        .unwrap();
        let inv = scan_inventory_home("opencode", &[], &home);
        assert_eq!(inv.skills.len(), 1);
        assert_eq!(inv.skills[0].name, "demo-skill");
        assert_eq!(inv.agents.len(), 1);
        assert_eq!(inv.agents[0].name, "reviewer");
        let names: Vec<&str> = inv.mcp.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["github", "weather", "plain"]);
        let gh = inv.mcp.iter().find(|m| m.name == "github").unwrap();
        assert!(gh.secret_env.contains(&"GITHUB_TOKEN".to_string()));
        assert_eq!(gh.env.get("HOME_DIR").map(String::as_str), Some("/tmp"));
        assert!(!gh.env.values().any(|v| v.starts_with("sk-")));
        assert!(inv.secret_env_keys.contains(&"GITHUB_TOKEN".to_string()));
        assert!(inv
            .warnings
            .iter()
            .any(|w| w.contains("GITHUB_TOKEN") && w.contains("not copied")));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn scan_respects_target_and_from_filter() {
        let home = tmp_home("filter");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::write(home.join(".claude/CLAUDE.md"), "Claude rules\n").unwrap();
        fs::create_dir_all(home.join(".grok")).unwrap();
        fs::write(home.join(".grok/AGENTS.md"), "Grok rules\n").unwrap();
        // Target platform is never scanned.
        let inv = scan_inventory_home("claude", &[], &home);
        assert_eq!(inv.rules.len(), 1);
        assert_eq!(inv.rules[0].source, "grok");
        // --from filters to the listed platforms only.
        let inv = scan_inventory_home("opencode", &["grok".to_string()], &home);
        assert_eq!(inv.rules.len(), 1);
        assert_eq!(inv.rules[0].source, "grok");
        let inv = scan_inventory_home("opencode", &["no-such".to_string()], &home);
        assert!(inv.rules.is_empty());
        let _ = fs::remove_dir_all(&home);
    }
}
