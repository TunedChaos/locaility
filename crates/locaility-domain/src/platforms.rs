// crates/locaility-domain/src/platforms.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Coding-agent platform catalog (`rules/platforms.json`), rule target
//! resolution, per-platform rule rendering, and rule drift detection.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

pub use locaility_core::cli_primitives::{load_config_json, take_opt_val};
use locaility_core::fs_paths::expand_home;
use locaility_core::kit;

use crate::rules::{self, DEFAULT_LEVEL, DEFAULT_MAX_ROUNDS, DEFAULT_MAX_SEND_BACKS};

#[derive(Debug, Clone, Deserialize)]
pub struct PlatformEntry {
    pub id: String,
    pub name: String,
    pub target: Option<String>,
    #[serde(default)]
    pub project_target: Option<String>,
    #[serde(default = "default_fmt")]
    pub format: String,
    #[serde(default)]
    pub detect: Vec<String>,
    pub notes: Option<String>,
    #[serde(default)]
    pub auto_load_dir: bool,
    #[serde(default)]
    pub worker_capable: bool,
    #[serde(default)]
    pub truncation_bytes: Option<usize>,
    #[serde(default)]
    pub default_role: Option<String>,
    #[serde(default)]
    pub harness_id: Option<String>,
}

fn default_fmt() -> String {
    "md".to_string()
}

#[derive(Debug, Deserialize)]
struct PlatformsFile {
    platforms: Vec<PlatformEntry>,
}

pub fn load_platforms(state_dir: &Path) -> Result<Vec<PlatformEntry>, String> {
    let raw = kit::read_kit_text(
        state_dir,
        "rules/platforms.json",
        kit::EMBEDDED_PLATFORMS_JSON,
    );
    let parsed: PlatformsFile =
        serde_json::from_str(&raw).map_err(|e| format!("bad platforms.json: {e}"))?;
    Ok(parsed.platforms)
}

pub fn saved_rules_choice(state_dir: &Path) -> (&'static str, usize, usize) {
    let cfg = load_config_json(state_dir);
    let rules_obj = cfg.get("rules").and_then(Value::as_object);
    let level = rules_obj
        .and_then(|r| r.get("iteration_level"))
        .and_then(Value::as_str)
        .and_then(|s| rules::normalize_level(s).ok())
        .unwrap_or(DEFAULT_LEVEL);
    let rounds = rules_obj
        .and_then(|r| r.get("max_rounds"))
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .filter(|&n| n >= 1)
        .unwrap_or(DEFAULT_MAX_ROUNDS);
    let send_backs = rules_obj
        .and_then(|r| r.get("max_send_backs"))
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_SEND_BACKS);
    (level, rounds, send_backs)
}

pub fn is_detected(p: &PlatformEntry) -> bool {
    p.detect.is_empty() || p.detect.iter().any(|d| expand_home(d).exists())
}

/// Resolve a platform's configured rule role (`orchestrator`, `worker`, or `skip`).
pub fn platform_role(
    p: &PlatformEntry,
    cfg: &Value,
    cli_workers: &[String],
    cli_excludes: &[String],
) -> &'static str {
    if cli_excludes.iter().any(|id| id == &p.id) {
        return "skip";
    }
    if cli_workers.iter().any(|id| id == &p.id) {
        return "worker";
    }
    if let Some(role) = cfg
        .pointer(&format!("/rules/platform_roles/{}", p.id))
        .and_then(Value::as_str)
    {
        return match role.trim().to_ascii_lowercase().as_str() {
            "worker" => "worker",
            "skip" | "exclude" | "none" => "skip",
            _ => "orchestrator",
        };
    }
    if cfg
        .pointer("/rules/exclude_platforms")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().filter_map(Value::as_str).any(|id| id == p.id))
    {
        return "skip";
    }
    if cfg
        .pointer("/rules/worker_platforms")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().filter_map(Value::as_str).any(|id| id == p.id))
    {
        return "worker";
    }
    match p.default_role.as_deref() {
        Some("worker") => "worker",
        Some("skip") => "skip",
        _ => "orchestrator",
    }
}

pub fn rules_text_for_platform<'a>(
    p: &PlatformEntry,
    orchestrator_text: &'a str,
    cfg: &Value,
    cli_workers: &[String],
    cli_excludes: &[String],
) -> Option<(&'static str, &'a str)> {
    let role = platform_role(p, cfg, cli_workers, cli_excludes);
    match role {
        "skip" => None,
        "worker" => {
            let mode = cfg
                .pointer("/rules/worker_mode")
                .and_then(Value::as_str)
                .unwrap_or("minimal");
            if mode.eq_ignore_ascii_case("skip") || mode.eq_ignore_ascii_case("none") {
                None
            } else {
                Some(("worker", rules::WORKER_RULES_TEXT))
            }
        }
        _ => Some(("orchestrator", orchestrator_text)),
    }
}

pub fn select_platforms(
    all_plats: Vec<PlatformEntry>,
    ids: &[String],
    all: bool,
) -> Result<Vec<PlatformEntry>, String> {
    if !ids.is_empty() {
        for id in ids {
            if !all_plats.iter().any(|p| &p.id == id) {
                return Err(format!(
                    "unknown platform '{id}' (see: locaility rules list)"
                ));
            }
        }
        return Ok(all_plats
            .into_iter()
            .filter(|p| ids.contains(&p.id))
            .collect());
    }
    if all {
        return Ok(all_plats);
    }
    Ok(all_plats.into_iter().filter(is_detected).collect())
}

pub fn rule_target(p: &PlatformEntry, project: Option<&Path>) -> Option<(PathBuf, String)> {
    if let Some(proj) = project {
        let rel = p.project_target.as_deref().unwrap_or(if p.id == "cursor" {
            ".cursor/rules/local-first.mdc"
        } else {
            "AGENTS.md"
        });
        let fmt = if rel.ends_with(".mdc") {
            "mdc"
        } else if p.format == "agy-md" && rel.contains(".agents/rules/") {
            "agy-md"
        } else {
            "md"
        };
        return Some((proj.join(rel), fmt.to_string()));
    }
    let t = p.target.as_deref()?;
    Some((expand_home(t), p.format.clone()))
}

pub fn render_rules_for(
    state_dir: &Path,
    level: &str,
    max_rounds: usize,
    max_send_backs: usize,
) -> Result<String, String> {
    let tpl = kit::read_kit_text(state_dir, "rules/local-first.md", kit::EMBEDDED_RULES_MD);
    let mut text = rules::render_level(&tpl, level, max_rounds, max_send_backs)?;
    text.push_str(&crate::setup::enforce::rules_preferences_section(state_dir));
    Ok(text)
}

/// Doctor's `rule_drift` check: compare the rendered rules against every
/// detected platform's rule target file (dry run, nothing is written).
pub fn drift_check(state_dir: &Path) -> Result<(usize, Vec<String>), String> {
    let plats = load_platforms(state_dir)?;
    let cfg = load_config_json(state_dir);
    let (level, rounds, send_backs) = saved_rules_choice(state_dir);
    let text = render_rules_for(state_dir, level, rounds, send_backs)?;
    let mut checked = 0;
    let mut stale = Vec::new();
    for p in plats.iter().filter(|p| is_detected(p)) {
        let Some((target, fmt)) = rule_target(p, None) else {
            continue;
        };
        let Some((_, expected_text)) = rules_text_for_platform(p, &text, &cfg, &[], &[]) else {
            continue;
        };
        checked += 1;
        let action = rules::write_target(&target, expected_text, &fmt, true)
            .map(|res| res.action)
            .unwrap_or_else(|_| "error".to_string());
        if action != "unchanged" {
            stale.push(p.id.clone());
        }
    }
    Ok((checked, stale))
}
