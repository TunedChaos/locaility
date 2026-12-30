// gateway/src/rules_audit.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only rule file audit (`locaility rules audit`) and `locaility doctor`
//! integration (issue #64): detects oversized or near-truncation rule files,
//! duplicate/conflicting local-first sections outside the managed block, and
//! stale `.bak-*` / backup clutter inside rule directories.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use crate::cli_kit::{
    is_detected, load_config_json, load_platforms, platform_role, rule_target, select_platforms,
    take_opt_val, PlatformEntry,
};
use crate::doctor::Check;
use crate::rules::{BEGIN, END};
use crate::runtime;

#[path = "rules_audit_checks.rs"]
pub mod checks;

pub const DEFAULT_SOFT_MAX_LINES: usize = 200;
pub const DEFAULT_SOFT_MAX_BYTES: usize = 12_000;
pub const DEFAULT_WARN_RATIO: f64 = 0.80;

const AUDIT_USAGE: &str = "usage: locaility rules audit [--json] [--all] [--platform ID] [--project DIR] [--max-lines N] [--max-bytes N] [--prune-backups] [--dry-run]

Audit detected agent rule files (read-only by default):
  - file size (lines and bytes) vs soft budget and platform truncation limits
  - likely duplicate or conflicting local-first sections outside the managed block
  - stale .bak-* / backup files sitting inside active rule directories

Options:
  --prune-backups   safely remove legacy *.locaility-bak-* files from scanned rule dirs
  --dry-run         with --prune-backups, show what would be removed without deleting";

#[derive(Debug, Clone, Serialize)]
pub struct AuditFinding {
    pub severity: String,
    pub code: String,
    pub platform: String,
    pub path: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_loaded: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlatformAudit {
    pub id: String,
    pub name: String,
    pub role: String,
    pub target: Option<String>,
    pub exists: bool,
    pub lines: usize,
    pub bytes: usize,
    pub has_managed_block: bool,
    pub truncation_bytes: Option<usize>,
    pub auto_load_dir: bool,
    pub worker_capable: bool,
    pub warnings: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditReport {
    pub ok: bool,
    pub soft_max_lines: usize,
    pub soft_max_bytes: usize,
    pub warn_ratio: f64,
    pub platforms: Vec<PlatformAudit>,
    pub findings: Vec<AuditFinding>,
}

#[derive(Debug, Clone, Default)]
pub struct AuditOpts {
    pub platforms: Vec<String>,
    pub all: bool,
    pub project: Option<PathBuf>,
    pub max_lines: Option<usize>,
    pub max_bytes: Option<usize>,
}

/// Remove the LocAIlity managed block (if present) and return `(outside_text, has_block)`.
pub fn strip_managed_block(text: &str) -> (String, bool) {
    let Some(begin) = text.find(BEGIN) else {
        return (text.to_string(), false);
    };
    let Some(end) = text.find(END) else {
        return (text.to_string(), true);
    };
    if end < begin {
        return (text.to_string(), true);
    }
    let stop = end + END.len();
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..begin]);
    // Preserve line numbers for lines following the managed block by replacing
    // managed lines with blank lines.
    let newline_count = text[begin..stop].bytes().filter(|&b| b == b'\n').count();
    for _ in 0..newline_count {
        out.push('\n');
    }
    out.push_str(&text[stop..]);
    (out, true)
}

/// Scan non-managed text for headings or directives that look like a legacy or
/// duplicated local-first / model-routing rules section outside the managed block.
pub fn find_duplicate_sections(text: &str) -> Vec<(usize, String)> {
    let (outside, has_block) = strip_managed_block(text);
    let mut hits = Vec::new();
    let mut in_fence = false;
    for (idx, line) in outside.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let is_heading = trimmed.starts_with('#');
        let heading_conflict = is_heading
            && (lower.contains("local-first")
                || lower.contains("local first")
                || lower.contains("local-ai")
                || lower.contains("local ai")
                || lower.contains("local llm")
                || lower.contains("local model routing")
                || lower.contains("model routing")
                || lower.contains("locaility"));
        let directive_conflict = has_block
            && !is_heading
            && (lower.contains("llm-ask ")
                || lower.contains("llm-use ")
                || lower.contains("always use local model")
                || lower.contains("route to local model"));
        if heading_conflict || directive_conflict {
            hits.push((idx + 1, trimmed.chars().take(100).collect()));
        }
    }
    hits
}

fn is_backup_filename(name: &str, target_filename: Option<&str>) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".bak")
        || lower.contains(".bak-")
        || lower.contains(".bak.")
        || lower.contains(".locaility-bak")
        || lower.ends_with('~')
        || lower.ends_with(".orig")
    {
        return true;
    }
    if let Some(tf) = target_filename {
        let tf_low = tf.to_ascii_lowercase();
        if lower.starts_with(&format!("{tf_low}.bak"))
            || lower.starts_with(&format!("{tf_low}.locaility-bak"))
        {
            return true;
        }
    }
    false
}

fn scan_backup_files(
    dir: &Path,
    target_filename: Option<&str>,
    auto_load_dir: bool,
) -> Vec<PathBuf> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if auto_load_dir {
            if is_backup_filename(name, target_filename) {
                found.push(path);
            }
        } else if let Some(tf) = target_filename {
            let tf_low = tf.to_ascii_lowercase();
            let low = name.to_ascii_lowercase();
            if low.starts_with(&format!("{tf_low}.bak"))
                || low.starts_with(&format!("{tf_low}.locaility-bak"))
                || low == format!("{tf_low}~")
                || low == format!("{tf_low}.orig")
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Run a strictly read-only audit across the selected platforms.
pub fn audit_rules(state_dir: &Path, opts: &AuditOpts) -> Result<AuditReport, String> {
    let cfg = load_config_json(state_dir);
    let soft_max_lines = opts
        .max_lines
        .or_else(|| {
            cfg.pointer("/rules/audit/soft_max_lines")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
        })
        .unwrap_or(DEFAULT_SOFT_MAX_LINES);
    let soft_max_bytes = opts
        .max_bytes
        .or_else(|| {
            cfg.pointer("/rules/audit/soft_max_bytes")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
        })
        .unwrap_or(DEFAULT_SOFT_MAX_BYTES);
    let warn_ratio = cfg
        .pointer("/rules/audit/warn_ratio")
        .and_then(Value::as_f64)
        .filter(|r| *r > 0.0 && *r <= 1.0)
        .unwrap_or(DEFAULT_WARN_RATIO);

    let all_plats = load_platforms(state_dir)?;
    let selected = select_platforms(all_plats, &opts.platforms, opts.all)?;
    let mut platforms = Vec::new();
    let mut findings = Vec::new();
    let mut seen_backups: BTreeSet<PathBuf> = BTreeSet::new();

    for p in &selected {
        let role = platform_role(p, &cfg, &[], &[]).to_string();
        let target_opt = rule_target(p, opts.project.as_deref());
        let Some((target, fmt)) = target_opt else {
            // Check Cursor global rules dir for backup clutter if present.
            if p.id == "cursor" {
                let cursor_dir = runtime::expand_home("~/.cursor/rules");
                for bak in scan_backup_files(&cursor_dir, None, true) {
                    if seen_backups.insert(bak.clone()) {
                        findings.push(AuditFinding {
                            severity: "warn".to_string(),
                            code: "backup_clutter".to_string(),
                            platform: p.id.clone(),
                            path: bak.display().to_string(),
                            message: format!(
                                "stale backup file inside auto-loaded rule directory: {}",
                                bak.display()
                            ),
                            line: None,
                            auto_loaded: Some(true),
                        });
                    }
                }
            }
            platforms.push(PlatformAudit {
                id: p.id.clone(),
                name: p.name.clone(),
                role,
                target: None,
                exists: false,
                lines: 0,
                bytes: 0,
                has_managed_block: false,
                truncation_bytes: p.truncation_bytes,
                auto_load_dir: p.auto_load_dir,
                worker_capable: p.worker_capable,
                warnings: 0,
            });
            continue;
        };

        let mut plat_warnings = 0usize;
        let exists = target.is_file();
        let mut lines = 0usize;
        let mut bytes = 0usize;
        let mut has_managed_block = false;

        if exists {
            if let Ok(content) = fs::read_to_string(&target) {
                bytes = content.len();
                lines = content.lines().count();
                let (_, has_blk) = strip_managed_block(&content);
                has_managed_block = has_blk;

                if let Some(limit) = p.truncation_bytes {
                    let warn_at = (limit as f64 * warn_ratio).ceil() as usize;
                    if bytes >= warn_at {
                        plat_warnings += 1;
                        findings.push(AuditFinding {
                            severity: "warn".to_string(),
                            code: "near_truncation".to_string(),
                            platform: p.id.clone(),
                            path: target.display().to_string(),
                            message: format!(
                                "{} is {} bytes ({} lines), approaching or exceeding {} truncation threshold ({} bytes)",
                                target.display(),
                                bytes,
                                lines,
                                p.id,
                                limit
                            ),
                            line: None,
                            auto_loaded: None,
                        });
                    }
                }
                if lines > soft_max_lines || bytes > soft_max_bytes {
                    plat_warnings += 1;
                    findings.push(AuditFinding {
                        severity: "warn".to_string(),
                        code: "oversized".to_string(),
                        platform: p.id.clone(),
                        path: target.display().to_string(),
                        message: format!(
                            "{} is {} lines / {} bytes (soft budget: {} lines / {} bytes)",
                            target.display(),
                            lines,
                            bytes,
                            soft_max_lines,
                            soft_max_bytes
                        ),
                        line: None,
                        auto_loaded: None,
                    });
                }

                let dups = find_duplicate_sections(&content);
                if let Some((first_line, snippet)) = dups.first() {
                    plat_warnings += 1;
                    findings.push(AuditFinding {
                        severity: "warn".to_string(),
                        code: "duplicate_local_first".to_string(),
                        platform: p.id.clone(),
                        path: target.display().to_string(),
                        message: format!(
                            "{} has {} likely duplicate/conflicting local-first line(s) outside the managed block (first at line {}: '{}')",
                            target.display(),
                            dups.len(),
                            first_line,
                            snippet
                        ),
                        line: Some(*first_line),
                        auto_loaded: None,
                    });
                }

                let fm_findings = checks::check_rule_frontmatter(&p.id, &fmt, &target, &content);
                plat_warnings += fm_findings.len();
                findings.extend(fm_findings);
            }
        }

        if let Some(parent) = target.parent() {
            let tf = target.file_name().and_then(|n| n.to_str());
            for bak in scan_backup_files(parent, tf, p.auto_load_dir) {
                if seen_backups.insert(bak.clone()) {
                    plat_warnings += 1;
                    let kind_note = if p.auto_load_dir {
                        "auto-loaded rule directory"
                    } else {
                        "rule directory"
                    };
                    findings.push(AuditFinding {
                        severity: "warn".to_string(),
                        code: "backup_clutter".to_string(),
                        platform: p.id.clone(),
                        path: bak.display().to_string(),
                        message: format!("stale backup file in {kind_note}: {}", bak.display()),
                        line: None,
                        auto_loaded: Some(p.auto_load_dir),
                    });
                }
            }
        }

        platforms.push(PlatformAudit {
            id: p.id.clone(),
            name: p.name.clone(),
            role,
            target: Some(target.display().to_string()),
            exists,
            lines,
            bytes,
            has_managed_block,
            truncation_bytes: p.truncation_bytes,
            auto_load_dir: p.auto_load_dir,
            worker_capable: p.worker_capable,
            warnings: plat_warnings,
        });
    }

    if selected
        .iter()
        .any(|p| p.id == "antigravity" || p.id == "gemini")
    {
        let home = runtime::expand_home("~");
        let budget_findings =
            checks::audit_antigravity_token_budget(&home, opts.project.as_deref(), warn_ratio);
        if !budget_findings.is_empty() {
            if let Some(pa) = platforms.iter_mut().find(|p| p.id == "antigravity") {
                pa.warnings += budget_findings.len();
            } else if let Some(pa) = platforms.iter_mut().find(|p| p.id == "gemini") {
                pa.warnings += budget_findings.len();
            }
            findings.extend(budget_findings);
        }
    }

    let ok = findings.is_empty();
    Ok(AuditReport {
        ok,
        soft_max_lines,
        soft_max_bytes,
        warn_ratio,
        platforms,
        findings,
    })
}

/// True only for regular (non-symlink) legacy LocAIlity backup files.
fn is_prunable_locaility_backup(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().contains(".locaility-bak-"))
}

/// Remove (or preview removing) legacy `*.locaility-bak-*` files reported in
/// `report.findings`. Returns `(candidate_or_removed_paths, errors)`.
pub fn prune_legacy_backups(report: &AuditReport, dry_run: bool) -> (Vec<String>, Vec<String>) {
    let mut seen = BTreeSet::new();
    let mut targets = Vec::new();
    for f in &report.findings {
        if f.code != "backup_clutter" {
            continue;
        }
        let p = PathBuf::from(&f.path);
        if is_prunable_locaility_backup(&p) && seen.insert(p.clone()) {
            targets.push(p);
        }
    }
    if dry_run {
        let preview = targets
            .into_iter()
            .map(|p| p.display().to_string())
            .collect();
        return (preview, Vec::new());
    }
    let mut removed = Vec::new();
    let mut errors = Vec::new();
    for p in targets {
        match fs::remove_file(&p) {
            Ok(()) => removed.push(p.display().to_string()),
            Err(e) => errors.push(format!("{}: {e}", p.display())),
        }
    }
    (removed, errors)
}

/// Surface `rules_audit` in `locaility doctor` whenever `config.json` exists.
pub fn doctor_check(state_dir: &Path) -> Option<Check> {
    if !state_dir.join("config.json").is_file() {
        return None;
    }
    match audit_rules(state_dir, &AuditOpts::default()) {
        Err(e) => Some(Check {
            id: "rules_audit",
            status: "warn",
            detail: format!("cannot audit rules: {e}"),
        }),
        Ok(rep) if rep.findings.is_empty() => Some(Check {
            id: "rules_audit",
            status: "ok",
            detail: format!(
                "{} platform rule target(s) audited cleanly (no size, duplicate, or backup warnings)",
                rep.platforms.len()
            ),
        }),
        Ok(rep) => {
            let preview: Vec<String> = rep
                .findings
                .iter()
                .take(3)
                .map(|f| format!("{}:{}", f.platform, f.code))
                .collect();
            let has_prunable = rep
                .findings
                .iter()
                .any(|f| f.code == "backup_clutter" && is_prunable_locaility_backup(Path::new(&f.path)));
            let hint = if has_prunable {
                "locaility rules audit --prune-backups"
            } else {
                "locaility rules audit"
            };
            Some(Check {
                id: "rules_audit",
                status: "warn",
                detail: format!(
                    "{} rule audit warning(s) ({}); run: {hint}",
                    rep.findings.len(),
                    preview.join(", ")
                ),
            })
        }
    }
}

/// Helper used by `locaility rules list` to check whether a platform is detected.
#[allow(dead_code)]
pub(crate) fn detected_platforms(plats: &[PlatformEntry]) -> usize {
    plats.iter().filter(|p| is_detected(p)).count()
}

pub fn cmd_rules_audit(argv: &[String], state_dir: &Path) -> i32 {
    let mut opts = AuditOpts::default();
    let mut as_json = false;
    let mut prune_backups = false;
    let mut dry_run = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "-h" | "--help" | "help" => {
                println!("{AUDIT_USAGE}");
                return 0;
            }
            "--json" => as_json = true,
            "--all" => opts.all = true,
            "--prune-backups" => prune_backups = true,
            "--dry-run" => dry_run = true,
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.platforms.push(v),
                Err(e) => {
                    eprintln!("locaility rules audit: {e}");
                    return 2;
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility rules audit: {e}");
                    return 2;
                }
            },
            "--max-lines" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse::<usize>().map_err(|_| "bad --max-lines".into()))
            {
                Ok(n) => opts.max_lines = Some(n),
                Err(e) => {
                    eprintln!("locaility rules audit: {e}");
                    return 2;
                }
            },
            "--max-bytes" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse::<usize>().map_err(|_| "bad --max-bytes".into()))
            {
                Ok(n) => opts.max_bytes = Some(n),
                Err(e) => {
                    eprintln!("locaility rules audit: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("locaility rules audit: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    let report = match audit_rules(state_dir, &opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility rules audit: {e}");
            return 2;
        }
    };

    if prune_backups {
        let (paths, errors) = prune_legacy_backups(&report, dry_run);
        if dry_run {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "dry_run": true,
                        "would_prune": paths,
                        "pruned": [],
                        "report": report,
                    }))
                    .unwrap_or_default()
                );
                return 0;
            }
            for p in &paths {
                println!("  would remove {p}");
            }
            println!(
                "dry run: would remove {} legacy LocAIlity backup file(s) (no files were modified)",
                paths.len()
            );
            return 0;
        }
        let post = match audit_rules(state_dir, &opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("locaility rules audit: {e}");
                return 2;
            }
        };
        let ok = post.ok && errors.is_empty();
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": ok,
                    "dry_run": false,
                    "pruned": paths,
                    "errors": errors,
                    "report": post,
                }))
                .unwrap_or_default()
            );
            return if ok { 0 } else { 1 };
        }
        println!("pruned {} legacy LocAIlity backup file(s)", paths.len());
        for err in &errors {
            eprintln!("  error: {err}");
        }
        if post.findings.is_empty() && errors.is_empty() {
            println!(
                "rules audit clean: {} platform(s) checked, 0 warnings",
                post.platforms.len()
            );
            return 0;
        }
        if !post.findings.is_empty() {
            println!("\nRemaining warnings ({}):", post.findings.len());
            for f in &post.findings {
                println!("  [{}] {}: {}", f.code, f.platform, f.message);
            }
        }
        return 1;
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!(report)).unwrap_or_default()
        );
        return if report.ok { 0 } else { 1 };
    }

    for p in &report.platforms {
        let target_s = p.target.as_deref().unwrap_or("(project only)");
        let state = if !p.exists {
            "missing".to_string()
        } else {
            format!("{} lines, {} bytes", p.lines, p.bytes)
        };
        let status = if p.warnings == 0 { "ok" } else { "warn" };
        println!(
            "  {status:<5} {:<12} [{:<12}] {:<24} {target_s}",
            p.id, p.role, state
        );
    }
    if report.findings.is_empty() {
        println!(
            "rules audit clean: {} platform(s) checked, 0 warnings",
            report.platforms.len()
        );
        return 0;
    }
    println!("\nWarnings ({}):", report.findings.len());
    for f in &report.findings {
        println!("  [{}] {}: {}", f.code, f.platform, f.message);
    }
    println!("(read-only audit: no files were modified)");
    1
}

#[cfg(test)]
#[path = "rules_audit_tests.rs"]
mod tests;
