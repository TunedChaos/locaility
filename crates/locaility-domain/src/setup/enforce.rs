// crates/locaility-domain/src/setup/enforce.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Enforcement of the preferences written by `locaility configure`.
//!
//! Values come from config.json "preferences"; a missing value means the
//! default. Answer status comes from setup-state.json.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::hooks::subagent_overrides::{parse_subagent_overrides, SubagentOverride};

/// Hook delegation enforcement posture (`off`, `warn`, or `enforce`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EnforcementLevel {
    Off,
    Warn,
    #[default]
    Enforce,
}

impl EnforcementLevel {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" | "0" | "disabled" => Some(Self::Off),
            "warn" | "warning" | "advisory" => Some(Self::Warn),
            "enforce" | "strict" | "block" | "on" | "true" | "1" => Some(Self::Enforce),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Enforce => "enforce",
        }
    }
}

/// Hook subagent-spawn and subagent-stop enforcement policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubagentPolicy {
    #[default]
    DenyIncapable,
    Rewrite,
    StrictAsk,
    Off,
}

impl SubagentPolicy {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "deny-incapable" | "deny_incapable" | "deny" | "default" | "on" | "true" | "1" => {
                Some(Self::DenyIncapable)
            }
            "rewrite" | "upgrade" | "auto-upgrade" => Some(Self::Rewrite),
            "strict-ask" | "strict_ask" | "ask" | "force-ask" => Some(Self::StrictAsk),
            "off" | "none" | "false" | "0" | "disabled" => Some(Self::Off),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DenyIncapable => "deny-incapable",
            Self::Rewrite => "rewrite",
            Self::StrictAsk => "strict-ask",
            Self::Off => "off",
        }
    }
}

/// Resolved hook enforcement configuration from env vars + `config.json`.
#[derive(Debug, Clone)]
pub struct HooksPolicyConfig {
    pub enforcement: EnforcementLevel,
    pub subagent_policy: SubagentPolicy,
    pub auto_approve: bool,
    pub max_direct_edit_lines: usize,
    pub max_rounds: u32,
    pub allowlist_paths: Vec<String>,
    pub allowlist_subagents: Vec<String>,
    pub subagent_overrides: BTreeMap<String, SubagentOverride>,
}

pub fn bypass_hooks_env_active() -> bool {
    std::env::var("LOCAILITY_BYPASS_HOOKS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub fn resolve_hooks_policy(
    raw_cfg: &Value,
    override_max_lines: Option<usize>,
) -> HooksPolicyConfig {
    let enforcement = if bypass_hooks_env_active() {
        EnforcementLevel::Off
    } else if let Some(lvl) = std::env::var("LOCAILITY_HOOK_ENFORCEMENT")
        .ok()
        .and_then(|v| EnforcementLevel::parse(&v))
    {
        lvl
    } else if let Some(lvl) = raw_cfg
        .pointer("/hooks/enforcement")
        .and_then(Value::as_str)
        .and_then(EnforcementLevel::parse)
    {
        lvl
    } else if raw_cfg.pointer("/hooks/enabled").and_then(Value::as_bool) == Some(false) {
        EnforcementLevel::Off
    } else if let Some(lvl) = raw_cfg
        .pointer("/preferences/hook_enforcement")
        .and_then(Value::as_str)
        .and_then(EnforcementLevel::parse)
    {
        lvl
    } else {
        EnforcementLevel::Enforce
    };

    let auto_approve = std::env::var("LOCAILITY_HOOK_AUTO_APPROVE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        || raw_cfg
            .pointer("/hooks/auto_approve")
            .and_then(Value::as_bool)
            .unwrap_or(false);

    let max_direct_edit_lines = override_max_lines
        .or_else(|| {
            raw_cfg
                .pointer("/hooks/max_direct_edit_lines")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
        })
        .unwrap_or(25);

    let max_rounds = std::env::var("LOCAILITY_MAX_EXEC_ATTEMPTS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .or_else(|| {
            raw_cfg
                .pointer("/rules/max_rounds")
                .and_then(Value::as_u64)
                .map(|n| n as u32)
                .filter(|&n| n >= 1)
        })
        .unwrap_or(5);

    let subagent_policy = if bypass_hooks_env_active() {
        SubagentPolicy::Off
    } else if let Some(pol) = std::env::var("LOCAILITY_SUBAGENT_POLICY")
        .ok()
        .and_then(|v| SubagentPolicy::parse(&v))
    {
        pol
    } else if let Some(pol) = raw_cfg
        .pointer("/hooks/subagent_policy")
        .and_then(Value::as_str)
        .and_then(SubagentPolicy::parse)
    {
        pol
    } else if let Some(pol) = raw_cfg
        .pointer("/preferences/subagent_policy")
        .and_then(Value::as_str)
        .and_then(SubagentPolicy::parse)
    {
        pol
    } else {
        SubagentPolicy::DenyIncapable
    };

    let allowlist_paths = raw_cfg
        .pointer("/hooks/allowlist_paths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let allowlist_subagents = raw_cfg
        .pointer("/hooks/allowlist_subagents")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();

    let subagent_overrides = if bypass_hooks_env_active() {
        BTreeMap::new()
    } else {
        parse_subagent_overrides(raw_cfg)
    };

    HooksPolicyConfig {
        enforcement,
        subagent_policy,
        auto_approve,
        max_direct_edit_lines,
        max_rounds,
        allowlist_paths,
        allowlist_subagents,
        subagent_overrides,
    }
}

fn read_json(path: PathBuf) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

fn default_of(id: &str) -> &'static str {
    super::preferences::find_key(id)
        .map(|k| k.default)
        .unwrap_or("")
}

/// String value of a preference, or its default (resolving legacy aliases such
/// as `scope_grokbot` -> `scope_agents` and `this-bot` -> `this-agent`).
pub fn pref_str(state_dir: &Path, id: &str) -> String {
    let cfg = read_json(state_dir.join("config.json"));
    if let Some(key) = super::preferences::find_key(id) {
        if let Some(s) = super::preferences::effective_value(&cfg, key).as_str() {
            return s.to_string();
        }
    }
    cfg.get("preferences")
        .and_then(|p| p.get(id))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| default_of(id).to_string())
}

pub fn pref_f64(state_dir: &Path, id: &str) -> f64 {
    let cfg = read_json(state_dir.join("config.json"));
    cfg.get("preferences")
        .and_then(|p| p.get(id))
        .and_then(Value::as_f64)
        .unwrap_or_else(|| default_of(id).parse().unwrap_or(0.0))
}

/// True when the user explicitly answered this preference.
pub fn answered(state_dir: &Path, id: &str) -> bool {
    let cid = super::preferences::canonical_key_id(id);
    super::preferences::load_answers(state_dir)
        .answered
        .contains(cid)
}

fn config_has_nodes(state_dir: &Path) -> bool {
    let cfg = read_json(state_dir.join("config.json"));
    cfg.get("nodes")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty())
}

/// Whether remote nodes may be used. Migration safety: when remote nodes are
/// configured and the user never answered networked_nodes, keep them on.
pub fn networked_nodes_enabled(state_dir: &Path, nodes_configured: bool) -> bool {
    let value = pref_str(state_dir, "networked_nodes");
    if !answered(state_dir, "networked_nodes") && (nodes_configured || config_has_nodes(state_dir))
    {
        if value != "on" {
            eprintln!(
                "locaility: networked_nodes is not answered yet and remote nodes are configured; keeping remote nodes enabled"
            );
        }
        return true;
    }
    value == "on"
}

pub fn usage_log_enabled(state_dir: &Path) -> bool {
    pref_str(state_dir, "usage_log") != "off"
}

/// Download policy. Ok(()) when the download may proceed.
pub fn check_download(state_dir: &Path, size_gib: f64, confirmed: bool) -> Result<(), String> {
    if confirmed {
        return Ok(());
    }
    let mode = pref_str(state_dir, "model_downloads");
    let limit = pref_f64(state_dir, "model_download_limit_gib");
    if mode == "auto" && limit > 0.0 && size_gib <= limit {
        return Ok(());
    }
    Err(format!(
        "download of {size_gib:.1} GiB needs confirmation: preferences.model_downloads is '{mode}'{} ; ask the user, then re-run with --yes",
        if mode == "auto" {
            format!(" and model_download_limit_gib is {limit}")
        } else {
            String::new()
        }
    ))
}

fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    Some(h.parse::<u32>().ok()? * 60 + m.parse::<u32>().ok()?)
}

/// Whether `minute_of_day` is inside HH:MM-HH:MM (overnight windows allowed).
pub fn in_window(window: &str, minute_of_day: u32) -> bool {
    let Some((a, b)) = window.split_once('-') else {
        return true;
    };
    let (Some(start), Some(end)) = (parse_hhmm(a), parse_hhmm(b)) else {
        return true;
    };
    if start <= end {
        minute_of_day >= start && minute_of_day < end
    } else {
        minute_of_day >= start || minute_of_day < end
    }
}

pub fn local_minute_of_day() -> u32 {
    let (h, m) = crate::clock::local_hh_mm();
    h * 60 + m
}

/// Heavy GPU work policy with a caller-specific override hint (for example
/// `"pass --now"` for `locaility bench speed` or `"set LOCAILITY_FORCE_HEAVY=1"`).
pub fn check_heavy_with_hint(
    state_dir: &Path,
    what: &str,
    forced: bool,
    minute_of_day: u32,
    override_hint: &str,
) -> Result<(), String> {
    if forced || pref_str(state_dir, "heavy_gpu") == "anytime" {
        return Ok(());
    }
    let window = pref_str(state_dir, "quiet_hours");
    if in_window(&window, minute_of_day) {
        return Ok(());
    }
    Err(format!(
        "{what} is heavy GPU work and preferences.heavy_gpu is quiet-hours ({window} local); run it inside that window or {override_hint}"
    ))
}

/// Updates policy for unattended `locaility update` runs.
/// Returns Err(message) when an unattended update must not proceed.
pub fn check_unattended_update(state_dir: &Path, explicit_yes: bool) -> Result<(), String> {
    if explicit_yes || !answered(state_dir, "updates") {
        return Ok(());
    }
    match pref_str(state_dir, "updates").as_str() {
        "auto" => Ok(()),
        mode => Err(format!(
            "preferences.updates is '{mode}', so unattended updates are disabled; run locaility update from a terminal or pass --yes"
        )),
    }
}

/// What an agent should do about cloud use when the local model fails.
pub fn cloud_fallback_hint(state_dir: &Path) -> String {
    match pref_str(state_dir, "cloud_fallback").as_str() {
        "never" => "preferences.cloud_fallback is never: do not fall back to a cloud model; retry later or tell the user".to_string(),
        "auto" => "preferences.cloud_fallback is auto: falling back to a cloud model is allowed; record it with llm-ask cloud".to_string(),
        _ => "preferences.cloud_fallback is ask: ask the user before falling back to a cloud model".to_string(),
    }
}

/// Preferences rendered into the managed rules block. The gateway never calls
/// cloud models and cannot see which bots or projects an agent serves, so
/// cloud_fallback and scope are enforced only through this text and llm-ask.
pub fn rules_preferences_section(state_dir: &Path) -> String {
    let cloud = match pref_str(state_dir, "cloud_fallback").as_str() {
        "never" => "never fall back to a cloud model; if local models fail, retry later or tell the user",
        "auto" => "you may fall back to a cloud model when local models fail; record it with llm-ask cloud",
        _ => "ask the user before falling back to a cloud model",
    };
    let agents = match pref_str(state_dir, "scope_agents").as_str() {
        "all" => {
            "all standalone, persistent, scheduled, or orchestrated individual agents and bots use LocAIlity"
        }
        "this-agent" | "this-bot" => {
            "only the individual agent or bot that configured LocAIlity uses it unless the user enables another one"
        }
        _ => {
            "each new standalone, persistent, scheduled, or orchestrated agent or bot asks the user on its first run whether to use LocAIlity"
        }
    };
    let projects = match pref_str(state_dir, "scope_projects").as_str() {
        "global" => "LocAIlity rules apply in every project or repository workspace",
        "project" => "LocAIlity rules apply only in projects where they are installed",
        _ => "ask the user when first working in a project or repository workspace that has no LocAIlity rule",
    };
    format!(
        "\n## Saved preferences (`locaility configure`)\n\n- Cloud fallback: {cloud}.\n- Agent / subagent scope (subagents inherit scope and must use LocAIlity): {agents}.\n- Project scope: {projects}.\n"
    )
}

/// Add the updates preference and a note to `locaility update-check` output.
pub fn annotate_update_check(state_dir: &Path, res: &mut Value) {
    let mode = pref_str(state_dir, "updates");
    if let Some(obj) = res.as_object_mut() {
        obj.insert("updates_preference".into(), serde_json::json!(mode));
        if obj.get("status").and_then(Value::as_str) == Some("update-available") {
            let note = match mode.as_str() {
                "manual" => "updates are manual: update only when the user asks",
                "auto" => "updates are automatic after CI passes",
                _ => "notify the user and ask before updating",
            };
            obj.insert("updates_note".into(), serde_json::json!(note));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("locaility-enforce-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn answer(dir: &Path, id: &str) {
        let mut a = super::super::preferences::load_answers(dir);
        a.answered.insert(id.to_string());
        let body =
            serde_json::json!({"preferences": {"answered": a.answered.iter().collect::<Vec<_>>()}});
        std::fs::write(dir.join("setup-state.json"), body.to_string()).unwrap();
    }

    #[test]
    fn downloads_need_confirmation_by_default() {
        let d = temp("dl");
        assert!(check_download(&d, 5.0, false).is_err());
        assert!(check_download(&d, 5.0, true).is_ok());
        std::fs::write(
            d.join("config.json"),
            r#"{"preferences":{"model_downloads":"auto","model_download_limit_gib":10}}"#,
        )
        .unwrap();
        assert!(check_download(&d, 5.0, false).is_ok());
        assert!(check_download(&d, 15.0, false).is_err());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn heavy_work_respects_quiet_hours() {
        let d = temp("heavy");
        let err =
            check_heavy_with_hint(&d, "bench speed", false, 12 * 60, "pass --now").unwrap_err();
        assert!(err.contains("pass --now"), "{err}");
        assert!(!err.contains("--force"), "{err}");
        assert!(check_heavy_with_hint(&d, "bench", false, 3 * 60, "pass --now").is_ok());
        assert!(check_heavy_with_hint(&d, "bench", true, 12 * 60, "pass --now").is_ok());
        std::fs::write(
            d.join("config.json"),
            r#"{"preferences":{"heavy_gpu":"anytime"}}"#,
        )
        .unwrap();
        assert!(check_heavy_with_hint(&d, "bench", false, 12 * 60, "pass --now").is_ok());
        assert!(in_window("23:00-05:00", 60));
        assert!(!in_window("23:00-05:00", 12 * 60));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn networked_nodes_migration_keeps_configured_nodes() {
        let d = temp("nodes");
        assert!(!networked_nodes_enabled(&d, false));
        std::fs::write(
            d.join("config.json"),
            r#"{"nodes":{"worker":{"url":"http://localhost:1"}}}"#,
        )
        .unwrap();
        assert!(
            networked_nodes_enabled(&d, false),
            "unanswered with nodes stays on"
        );
        std::fs::write(
            d.join("config.json"),
            r#"{"nodes":{"worker":{"url":"http://localhost:1"}},"preferences":{"networked_nodes":"off"}}"#,
        )
        .unwrap();
        answer(&d, "networked_nodes");
        assert!(
            !networked_nodes_enabled(&d, false),
            "answered off is honored"
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn usage_log_and_updates_policy() {
        let d = temp("usage");
        assert!(usage_log_enabled(&d));
        std::fs::write(
            d.join("config.json"),
            r#"{"preferences":{"usage_log":"off","updates":"notify"}}"#,
        )
        .unwrap();
        assert!(!usage_log_enabled(&d));
        assert!(
            check_unattended_update(&d, false).is_ok(),
            "unanswered keeps current behavior"
        );
        answer(&d, "updates");
        assert!(check_unattended_update(&d, false).is_err());
        assert!(check_unattended_update(&d, true).is_ok());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn rules_section_reflects_cloud_and_scope() {
        let d = temp("rules");
        let s = rules_preferences_section(&d);
        assert!(
            s.contains("ask the user before falling back to a cloud model"),
            "{s}"
        );
        assert!(
            s.contains(
                "each new standalone, persistent, scheduled, or orchestrated agent or bot asks"
            ),
            "{s}"
        );
        // Legacy scope_grokbot / this-bot config values still render accurately.
        std::fs::write(
            d.join("config.json"),
            r#"{"preferences":{"cloud_fallback":"never","scope_grokbot":"this-bot","scope_projects":"global"}}"#,
        )
        .unwrap();
        let legacy = rules_preferences_section(&d);
        assert!(
            legacy.contains("never fall back to a cloud model"),
            "{legacy}"
        );
        assert!(
            legacy.contains("only the individual agent or bot that configured LocAIlity"),
            "{legacy}"
        );
        assert!(legacy.contains("every project"), "{legacy}");

        // Canonical scope_agents takes precedence over stale scope_grokbot.
        std::fs::write(
            d.join("config.json"),
            r#"{"preferences":{"cloud_fallback":"never","scope_agents":"all","scope_grokbot":"this-bot","scope_projects":"global"}}"#,
        )
        .unwrap();
        let s = rules_preferences_section(&d);
        assert!(
            s.contains(
                "all standalone, persistent, scheduled, or orchestrated individual agents and bots"
            ),
            "{s}"
        );
        assert!(cloud_fallback_hint(&d).contains("never"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn usage_log_off_writes_no_records() {
        let d = temp("usagedb");
        std::fs::write(
            d.join("config.json"),
            r#"{"preferences":{"usage_log":"off"}}"#,
        )
        .unwrap();
        let db = crate::usage::UsageDb::new(&d).unwrap();
        let rec = crate::usage::UsageRecord {
            kind: "local".to_string(),
            ..Default::default()
        };
        assert!(db.append_sync(&rec));
        let n: i64 = rusqlite::Connection::open(d.join("locaility.db"))
            .unwrap()
            .query_row("select count(*) from usage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        std::fs::write(
            d.join("config.json"),
            r#"{"preferences":{"usage_log":"on"}}"#,
        )
        .unwrap();
        assert!(db.append_sync(&rec));
        let n: i64 = rusqlite::Connection::open(d.join("locaility.db"))
            .unwrap()
            .query_row("select count(*) from usage", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        std::fs::remove_dir_all(&d).ok();
    }
}
