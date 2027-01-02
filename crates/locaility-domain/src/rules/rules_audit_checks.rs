// crates/locaility-domain/src/rules/rules_audit_checks.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Platform-specific rule frontmatter validation and Antigravity 24 KB / 20k-token
//! shared always-on rules budget estimation for `locaility rules audit`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::rules_audit::AuditFinding;

/// Per-file ceiling for Antigravity rule markdown (24,000 bytes).
pub const AGY_PER_FILE_MAX_BYTES: usize = 24_000;
/// Shared token budget across Antigravity global and `always_on` rule files.
pub const AGY_SHARED_BUDGET_TOKENS: usize = 20_000;

const AGY_PLATFORM: &str = "antigravity";

fn warn(platform: &str, code: &str, path: &Path, message: String) -> AuditFinding {
    AuditFinding {
        severity: "warn".to_string(),
        code: code.to_string(),
        platform: platform.to_string(),
        path: path.display().to_string(),
        message,
        line: None,
        auto_loaded: None,
    }
}

/// Split a leading `--- ... ---` YAML frontmatter block from the markdown body (LF or CRLF).
pub fn extract_frontmatter(content: &str) -> Option<(&str, &str)> {
    let head = content.strip_prefix("---")?;
    let mut pos = 3usize;
    if head.starts_with("\r\n") {
        pos += 2;
    } else if head.starts_with('\n') {
        pos += 1;
    } else {
        return None;
    }
    let mut cursor = pos;
    for raw_line in content[pos..].split('\n') {
        if raw_line.trim_end_matches('\r') == "---" {
            let fm = content[pos..cursor].trim_end_matches(['\r', '\n']);
            let body_start = (cursor + raw_line.len() + 1).min(content.len());
            return Some((fm, &content[body_start..]));
        }
        cursor += raw_line.len() + 1;
    }
    None
}

fn fm_value<'a>(fm: &'a str, key: &str) -> Option<&'a str> {
    for line in fm.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix(key) else {
            continue;
        };
        let Some(value) = rest.strip_prefix(':') else {
            continue;
        };
        return Some(value.trim());
    }
    None
}

fn is_snake_case(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn has_component_run(path: &Path, run: &[&str]) -> bool {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let want: Vec<String> = run.iter().map(|s| (*s).to_string()).collect();
    parts.windows(want.len()).any(|w| w == want)
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonical_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize(path))
}

fn md_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let is_md = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if is_md && path.is_file() {
            out.push(path);
        }
    }
    out.sort();
    out
}

fn sub_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.push(path);
        }
    }
    out.sort();
    out
}

/// True when an Antigravity rule file loads unconditionally (`always_on` or directory rule).
fn is_auto_loaded(content: &str) -> bool {
    let Some((fm, _)) = extract_frontmatter(content) else {
        return true;
    };
    match fm_value(fm, "trigger") {
        None => true,
        Some(v) => v.eq_ignore_ascii_case("always_on"),
    }
}

fn check_agy_frontmatter(platform_id: &str, path: &Path, fm: &str) -> Vec<AuditFinding> {
    let mut out = Vec::new();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if fm.contains("alwaysOn") {
        out.push(warn(
            platform_id,
            "agy_invalid_trigger",
            path,
            format!(
                "{} uses camelCase 'alwaysOn'; Antigravity requires exact snake_case 'trigger: always_on'",
                path.display()
            ),
        ));
    } else {
        let trigger = fm_value(fm, "trigger");
        let invalid = match trigger {
            None => true,
            Some(v) if name == "local-first.md" => v != "always_on",
            Some(v) => !is_snake_case(v),
        };
        if invalid {
            out.push(warn(
                platform_id,
                "agy_invalid_trigger",
                path,
                format!(
                    "{} needs a snake_case 'trigger:' key ('trigger: always_on' for local-first.md)",
                    path.display()
                ),
            ));
        }
    }
    match fm_value(fm, "description") {
        None => out.push(warn(
            platform_id,
            "agy_missing_description",
            path,
            format!(
                "{} has no 'description:' key in YAML frontmatter",
                path.display()
            ),
        )),
        Some("") => out.push(warn(
            platform_id,
            "agy_missing_description",
            path,
            format!("{} has an empty 'description:' value", path.display()),
        )),
        Some(_) => {}
    }
    out
}

fn check_standalone_frontmatter(platform_id: &str, path: &Path, fm: &str) -> Vec<AuditFinding> {
    let hits: Vec<&str> = ["trigger:", "alwaysOn", "alwaysApply:"]
        .into_iter()
        .filter(|k| fm.contains(*k))
        .collect();
    if hits.is_empty() {
        return Vec::new();
    }
    vec![warn(
        platform_id,
        "unexpected_frontmatter",
        path,
        format!(
            "{} is a standalone AGENTS.md/GEMINI.md file and must not carry rule-trigger YAML frontmatter ({})",
            path.display(),
            hits.join(", ")
        ),
    )]
}

/// Validate frontmatter conventions for one rule file.
pub fn check_rule_frontmatter(
    platform_id: &str,
    format: &str,
    path: &Path,
    content: &str,
) -> Vec<AuditFinding> {
    let in_agents_rules = has_component_run(path, &[".agents", "rules"]);
    let in_gemini_rules = has_component_run(path, &[".gemini", "config", "rules"]);
    let agy_scope = format == "agy-md" || in_agents_rules || in_gemini_rules;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let standalone =
        (name == "AGENTS.md" || name == "GEMINI.md") && !in_agents_rules && !in_gemini_rules;
    if !agy_scope && !standalone {
        return Vec::new();
    }
    let Some((fm, _body)) = extract_frontmatter(content) else {
        if agy_scope {
            return vec![warn(
                platform_id,
                "agy_missing_frontmatter",
                path,
                format!(
                    "{} lacks YAML frontmatter; Antigravity rules in .agents/rules/ and ~/.gemini/config/rules/ require 'trigger: always_on' + 'description'",
                    path.display()
                ),
            )];
        }
        return Vec::new();
    };
    if agy_scope {
        return check_agy_frontmatter(platform_id, path, fm);
    }
    check_standalone_frontmatter(platform_id, path, fm)
}

fn collect_budget_paths(home: &Path, project: Option<&Path>) -> Vec<(PathBuf, PathBuf)> {
    let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut push = |path: PathBuf| {
        if path.is_file() {
            pairs.push((canonical_key(&path), path));
        }
    };
    let gemini = home.join(".gemini");
    push(gemini.join("GEMINI.md"));
    for file in md_files(&gemini.join("config").join("rules")) {
        push(file);
    }
    for plugin in sub_dirs(&gemini.join("config").join("plugins")) {
        for file in md_files(&plugin.join("rules")) {
            push(file);
        }
    }
    if let Some(proj) = project {
        push(proj.join("AGENTS.md"));
        push(proj.join("GEMINI.md"));
        for file in md_files(&proj.join(".agents").join("rules")) {
            push(file);
        }
    }
    pairs
}

/// Estimate the shared 20,000-token Antigravity budget across auto-loaded rule files.
pub fn audit_antigravity_token_budget(
    home: &Path,
    project: Option<&Path>,
    warn_ratio: f64,
) -> Vec<AuditFinding> {
    let ratio = if warn_ratio > 0.0 && warn_ratio <= 1.0 {
        warn_ratio
    } else {
        1.0
    };
    let mut seen = BTreeSet::new();
    let mut total_bytes = 0usize;
    let mut counted = 0usize;
    let mut first_path: Option<PathBuf> = None;
    for (key, path) in collect_budget_paths(home, project) {
        if !seen.insert(key) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if !is_auto_loaded(&content) {
            continue;
        }
        if first_path.is_none() {
            first_path = Some(path);
        }
        total_bytes = total_bytes.saturating_add(content.len());
        counted += 1;
    }
    if counted == 0 {
        return Vec::new();
    }
    let est_tokens = total_bytes.div_ceil(4);
    let threshold = (AGY_SHARED_BUDGET_TOKENS as f64 * ratio).ceil() as usize;
    if est_tokens < threshold {
        return Vec::new();
    }
    let report = first_path.unwrap_or_else(|| home.join(".gemini").join("GEMINI.md"));
    vec![warn(
        AGY_PLATFORM,
        "agy_token_budget",
        &report,
        format!(
            "{counted} Antigravity always-on/global rule file(s) total {total_bytes} bytes (~{est_tokens} tokens), approaching or exceeding the {AGY_SHARED_BUDGET_TOKENS}-token shared budget (warn at {threshold} tokens; per-file cap {AGY_PER_FILE_MAX_BYTES} bytes)"
        ),
    )]
}
