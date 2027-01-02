// crates/locaility-domain/src/rules/rules.rs
//! Render, apply, check, and remove the managed LocAIlity rules block.

use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::clock;
use crate::kit;

pub const BEGIN: &str = "<!-- BEGIN locaility rules (managed block: edit rules/local-first.md in the kit and re-run the installer) -->";
pub const END: &str = "<!-- END locaility rules -->";
pub const MDC_FRONT_MATTER: &str =
    "---\ndescription: Local-first AI rules\nalwaysApply: true\n---\n\n";
pub const AGY_FRONT_MATTER: &str =
    "---\ntrigger: always_on\ndescription: Local-first AI delegation and heavy-job execution rules (LocAIlity)\n---\n\n";

pub const DEFAULT_LEVEL: &str = "iterate";
pub const DEFAULT_MAX_ROUNDS: usize = 5;
pub const DEFAULT_MAX_SEND_BACKS: usize = 3;

/// Minimal managed block for harnesses marked with the `worker` role (issue #64).
/// Avoids wasting context on cloud-orchestrator routing or causing self-delegation.
pub const WORKER_RULES_TEXT: &str = "# Local Worker Role\n\nYou are running as a local first-pass coding worker invoked by an orchestrator.\nExecute the requested edits, builds, linters, and tests directly in this workspace; do not delegate back to yourself or invoke cloud-orchestrator routing commands.";

#[derive(Debug, Clone, Serialize)]
pub struct TargetResult {
    pub path: String,
    pub action: String,
    pub backup: Option<String>,
}

pub fn normalize_level(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "single" => Ok("single"),
        "2" | "iterate" => Ok("iterate"),
        "3" | "local-only" => Ok("local-only"),
        _ => Err(format!(
            "invalid iteration level: {raw} (expected one of: single, iterate, local-only, or 1, 2, 3)"
        )),
    }
}

fn parse_level_begin(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix("<!--")?.strip_suffix("-->")?.trim();
    inner.strip_prefix("level:").map(str::trim)
}

fn is_level_end(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed
        .strip_prefix("<!--")
        .and_then(|s| s.strip_suffix("-->"))
        .is_some_and(|inner| inner.trim() == "/level")
}

fn collapse_blank_runs(text: &str) -> String {
    let mut out = Vec::new();
    let mut run = 0usize;
    for line in text.split('\n') {
        if !line.trim().is_empty() {
            run = 0;
            out.push(line);
        } else {
            run += 1;
            if run <= 1 {
                out.push(line);
            }
        }
    }
    out.join("\n")
}

/// Normalize CRLF / CR / LF to a single LF.
///
/// Collapses any run of `\r` plus one optional trailing `\n` into exactly one
/// `\n`. Idempotent, and repairs `\r\r\n` artifacts from a naive
/// `replace('\n', "\r\n")`.
pub fn normalize_newlines(input: &str) -> Cow<'_, str> {
    if !input.as_bytes().contains(&b'\r') {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\r' {
            out.push(c);
            continue;
        }
        while chars.peek() == Some(&'\r') {
            chars.next();
        }
        if chars.peek() == Some(&'\n') {
            chars.next();
        }
        out.push('\n');
    }
    Cow::Owned(out)
}

/// Keep only the chosen iteration level variant and substitute placeholders.
pub fn render_level(
    text: &str,
    level: &str,
    max_rounds: usize,
    max_send_backs: usize,
) -> Result<String, String> {
    if max_rounds < 1 {
        return Err(format!("max_rounds must be >= 1, got {max_rounds}"));
    }
    let level = normalize_level(level)?;
    let clean_text = normalize_newlines(text);
    let lines: Vec<&str> = clean_text.split('\n').collect();
    let mut out: Vec<&str> = Vec::new();
    let mut found = false;
    let mut i = 0;
    while i < lines.len() {
        let Some(variant_raw) = parse_level_begin(lines[i]) else {
            out.push(lines[i]);
            i += 1;
            continue;
        };
        found = true;
        let variant = normalize_level(variant_raw)?;
        i += 1;
        let mut inner = Vec::new();
        while i < lines.len() && !is_level_end(lines[i]) {
            inner.push(lines[i]);
            i += 1;
        }
        if i < lines.len() {
            i += 1;
        }
        if variant == level {
            out.extend(inner);
        }
    }
    if !found {
        return Ok(clean_text.into_owned());
    }
    let joined = out
        .join("\n")
        .replace("{max_rounds}", &max_rounds.to_string())
        .replace("{max_send_backs}", &max_send_backs.to_string())
        .replace("{level}", level);
    Ok(collapse_blank_runs(&joined))
}

pub fn render_block(rules_text: &str) -> String {
    let clean = normalize_newlines(rules_text.trim());
    format!("{BEGIN}\n{clean}\n{END}\n")
}

fn find_block(text: &str) -> Result<Option<(usize, usize)>, String> {
    let n_begin = text.matches(BEGIN).count();
    let n_end = text.matches(END).count();
    if n_begin == 0 && n_end == 0 {
        return Ok(None);
    }
    if n_begin != 1 || n_end != 1 {
        return Err(format!(
            "expected exactly one BEGIN and one END marker, found {n_begin} BEGIN and {n_end} END"
        ));
    }
    let begin = text.find(BEGIN).unwrap();
    let end = text.find(END).unwrap();
    if end < begin {
        return Err("END marker appears before the BEGIN marker".to_string());
    }
    Ok(Some((begin, end)))
}

fn stop_after_end(text: &str, end: usize) -> usize {
    let mut stop = end + END.len();
    if text.as_bytes().get(stop) == Some(&b'\n') {
        stop += 1;
    }
    stop
}

pub fn apply_block(existing: Option<&str>, rules_text: &str, fmt: &str) -> Result<String, String> {
    let block = render_block(rules_text);
    let Some(cur) = existing.filter(|s| !s.trim().is_empty()) else {
        return Ok(match fmt {
            "mdc" => format!("{MDC_FRONT_MATTER}{block}"),
            "agy-md" => format!("{AGY_FRONT_MATTER}{block}"),
            _ => block,
        });
    };
    match find_block(cur)? {
        None => Ok(format!("{}\n\n{block}", cur.trim_end())),
        Some((begin, end)) => Ok(format!(
            "{}{block}{}",
            &cur[..begin],
            &cur[stop_after_end(cur, end)..]
        )),
    }
}

fn only_front_matter(text: &str) -> bool {
    let s = text.trim();
    if s.is_empty() || s == MDC_FRONT_MATTER.trim() || s == AGY_FRONT_MATTER.trim() {
        return true;
    }
    if let Some(rest) = s.strip_prefix("---") {
        if let Some(close) = rest.find("---") {
            return close + 6 == s.len();
        }
    }
    false
}

pub fn remove_block(existing: Option<&str>) -> Result<String, String> {
    let Some(cur) = existing.filter(|s| !s.trim().is_empty()) else {
        return Ok(String::new());
    };
    let Some((begin, end)) = find_block(cur)? else {
        return Ok(cur.to_string());
    };
    let prefix = if cur[..begin].ends_with("\r\n\r\n") {
        &cur[..begin - 2]
    } else if cur[..begin].ends_with("\n\n") {
        &cur[..begin - 1]
    } else {
        &cur[..begin]
    };
    let result = format!("{prefix}{}", &cur[stop_after_end(cur, end)..]);
    if only_front_matter(&result) {
        Ok(String::new())
    } else {
        Ok(result)
    }
}

fn real_target_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn write_target(
    path: &Path,
    rules_text: &str,
    fmt: &str,
    dry_run: bool,
) -> Result<TargetResult, String> {
    write_target_with_backup_dir(path, rules_text, fmt, dry_run, None)
}

pub fn write_target_with_backup_dir(
    path: &Path,
    rules_text: &str,
    fmt: &str,
    dry_run: bool,
    backup_dir: Option<&Path>,
) -> Result<TargetResult, String> {
    let real = real_target_path(path);
    let existing = if real.is_file() {
        Some(
            fs::read_to_string(&real)
                .map_err(|e| format!("cannot read {}: {e}", real.display()))?,
        )
    } else {
        None
    };
    let new_content = apply_block(existing.as_deref(), rules_text, fmt)?;
    if existing.as_deref() == Some(new_content.as_str()) {
        return Ok(TargetResult {
            path: real.display().to_string(),
            action: "unchanged".to_string(),
            backup: None,
        });
    }
    let action = if existing.is_some() {
        "update"
    } else {
        "create"
    }
    .to_string();
    if dry_run {
        return Ok(TargetResult {
            path: real.display().to_string(),
            action,
            backup: None,
        });
    }
    let mut backup = None;
    if existing.is_some() {
        let bak = kit::backup_file(&real, backup_dir, &clock::utc_compact_stamp())?;
        if let Some(dir) = backup_dir {
            let _ = kit::prune_backup_dir(dir, &real, kit::RULE_BACKUP_KEEP);
        }
        backup = Some(bak.display().to_string());
    }
    let mode_src = if existing.is_some() {
        Some(real.as_path())
    } else {
        None
    };
    kit::atomic_write(&real, new_content.as_bytes(), mode_src)?;
    Ok(TargetResult {
        path: real.display().to_string(),
        action,
        backup,
    })
}

pub fn remove_target_with_backup_dir(
    path: &Path,
    dry_run: bool,
    backup_dir: Option<&Path>,
) -> Result<TargetResult, String> {
    let real = real_target_path(path);
    if !real.is_file() {
        return Ok(TargetResult {
            path: real.display().to_string(),
            action: "unchanged".to_string(),
            backup: None,
        });
    }
    let existing =
        fs::read_to_string(&real).map_err(|e| format!("cannot read {}: {e}", real.display()))?;
    let new_content = remove_block(Some(&existing))?;
    if new_content == existing {
        return Ok(TargetResult {
            path: real.display().to_string(),
            action: "unchanged".to_string(),
            backup: None,
        });
    }
    if dry_run {
        return Ok(TargetResult {
            path: real.display().to_string(),
            action: "remove".to_string(),
            backup: None,
        });
    }
    let bak = kit::backup_file(&real, backup_dir, &clock::utc_compact_stamp())?;
    if let Some(dir) = backup_dir {
        let _ = kit::prune_backup_dir(dir, &real, kit::RULE_BACKUP_KEEP);
    }
    if new_content.trim().is_empty() {
        fs::remove_file(&real).map_err(|e| format!("cannot remove {}: {e}", real.display()))?;
    } else {
        kit::atomic_write(&real, new_content.as_bytes(), Some(&real))?;
    }
    Ok(TargetResult {
        path: real.display().to_string(),
        action: "remove".to_string(),
        backup: Some(bak.display().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_level_and_applies_and_removes_idempotently() {
        let tpl = "Header\n<!-- level:single -->\nSingle {level}\n<!-- /level -->\n<!-- level:iterate -->\nIter {max_rounds}\n<!-- /level -->\nFooter\n";
        let rendered = render_level(tpl, "2", 7, 3).unwrap();
        assert!(rendered.contains("Iter 7"));
        assert!(!rendered.contains("Single"));

        let applied = apply_block(Some("User header"), &rendered, "md").unwrap();
        assert!(applied.starts_with("User header\n\n<!-- BEGIN"));
        let again = apply_block(Some(&applied), &rendered, "md").unwrap();
        assert_eq!(applied, again);

        let removed = remove_block(Some(&applied)).unwrap();
        assert_eq!(removed.trim(), "User header");
    }

    #[test]
    fn substitutes_max_send_backs_placeholders() {
        let tpl =
            "<!-- level:iterate -->\nCap rounds at {max_rounds}; cap send-backs at {max_send_backs}.\n<!-- /level -->\n";
        let rendered = render_level(tpl, "iterate", 5, 3).unwrap();
        assert!(rendered.contains("Cap rounds at 5; cap send-backs at 3."));
        assert!(!rendered.contains("{max_send_backs}"));
        assert!(!rendered.contains("{max_rounds}"));
    }

    #[test]
    fn max_send_backs_zero_is_valid() {
        let tpl = "<!-- level:iterate -->\nsend-backs: {max_send_backs}\n<!-- /level -->\n";
        let rendered = render_level(tpl, "iterate", 5, 0).unwrap();
        assert!(rendered.contains("send-backs: 0"));
        assert!(!rendered.contains("{max_send_backs}"));
    }

    #[test]
    fn max_send_backs_custom_value() {
        let tpl = "<!-- level:single -->\nsend-backs: {max_send_backs}\n<!-- /level -->\n";
        let rendered = render_level(tpl, "single", 1, 42).unwrap();
        assert!(rendered.contains("send-backs: 42"));
        assert!(!rendered.contains("{max_send_backs}"));
    }

    #[test]
    fn max_rounds_zero_is_rejected() {
        let tpl = "rounds: {max_rounds}\n";
        let err = render_level(tpl, "iterate", 0, 3).unwrap_err();
        assert_eq!(err, "max_rounds must be >= 1, got 0");
    }

    #[test]
    fn mdc_and_agy_front_matter_are_preserved_and_cleaned() {
        let content = apply_block(None, "Rules", "mdc").unwrap();
        assert!(content.starts_with(MDC_FRONT_MATTER));
        assert_eq!(remove_block(Some(&content)).unwrap(), "");

        let agy = apply_block(None, "Rules", "agy-md").unwrap();
        assert!(agy.starts_with(AGY_FRONT_MATTER));
        assert!(agy.contains("trigger: always_on"));
        assert_eq!(remove_block(Some(&agy)).unwrap(), "");

        let plain = apply_block(None, "Rules", "md").unwrap();
        assert!(!plain.starts_with("---"));
    }
}
