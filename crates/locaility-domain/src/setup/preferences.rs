// crates/locaility-domain/src/setup/preferences.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install-scope and behavior preferences for "locaility configure".
//!
//! Values live in config.json under "preferences". Which keys the user has
//! actually answered lives in setup-state.json under "preferences":
//! {"answered": [...], "defaulted": [...]}. A key in neither list was never
//! configured (pending). A key in "defaulted" received its default from a
//! non-interactive run and is still waiting for the user's answer, so it is
//! prompted again the next time a session is interactive.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};

pub use super::preferences_copy::{
    choice_short_label, choice_summary, classify_platform_scope, PlatformScopeKind, PrefKey,
    AGENT_SCOPE_OPTIONS, AGENT_SCOPE_QUESTION, GROKBOT_OPTIONS, GROKBOT_QUESTION,
    OPTIONAL_PREF_KEYS, PREF_KEYS, PROJECT_OPTIONS, PROJECT_QUESTION,
};
use crate::kit;

pub const STATE_FILE: &str = "setup-state.json";
pub const PAYLOAD_SCHEMA: &str = "locaility.configure.v1";
pub const INTRODUCED_IN: &str = "0.10.0";

pub const LEGACY_SCOPE_AGENTS_ID: &str = "scope_grokbot";
pub const LEGACY_THIS_AGENT_VAL: &str = "this-bot";

/// Map legacy preference IDs (such as `scope_grokbot`) to their canonical ID.
pub fn canonical_key_id(id: &str) -> &str {
    let trimmed = id.trim();
    if trimmed.eq_ignore_ascii_case(LEGACY_SCOPE_AGENTS_ID) {
        "scope_agents"
    } else {
        trimmed
    }
}

pub fn find_key(id: &str) -> Option<&'static PrefKey> {
    let cid = canonical_key_id(id);
    PREF_KEYS
        .iter()
        .chain(OPTIONAL_PREF_KEYS.iter())
        .find(|k| k.id.eq_ignore_ascii_case(cid))
}

pub(super) fn is_legacy_grokbot_platform(platform: Option<&str>) -> bool {
    platform.is_some_and(|p| p.trim().eq_ignore_ascii_case("grokbot"))
}

/// Whether `key` applies to `platform`:
/// - `AgentsOnly` platforms (Grok Bot, OpenClaw, Letta, Hermes, etc.): `scope_agents`
/// - `ProjectsOnly` platforms (Codex, Claude Code, Grok Build, Cursor, etc.): `scope_projects`
/// - `Hybrid` platforms (Antigravity / Orchestrator, Factory, Goose, or None): both
pub fn applies(key: &PrefKey, platform: Option<&str>) -> bool {
    let kind = classify_platform_scope(platform);
    match key.id {
        "scope_agents" => matches!(
            kind,
            PlatformScopeKind::AgentsOnly | PlatformScopeKind::Hybrid
        ),
        "scope_projects" => matches!(
            kind,
            PlatformScopeKind::ProjectsOnly | PlatformScopeKind::Hybrid
        ),
        _ => true,
    }
}

pub(super) fn normalize_platform(p: Option<&str>) -> Result<Option<String>, String> {
    match p.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) if s.eq_ignore_ascii_case("other") || s.eq_ignore_ascii_case("all") => Ok(None),
        Some(s) => Ok(Some(s.to_ascii_lowercase())),
    }
}

// ---------- state ----------

fn read_state(state_dir: &Path) -> Map<String, Value> {
    fs::read_to_string(state_dir.join(STATE_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn list_field(state: &Map<String, Value>, field: &str) -> BTreeSet<String> {
    state
        .get("preferences")
        .and_then(|p| p.get(field))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| canonical_key_id(s).to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Default, Debug, Clone)]
pub struct AnswerState {
    pub answered: BTreeSet<String>,
    pub defaulted: BTreeSet<String>,
}

/// Loads answered/defaulted sets, mapping legacy `scope_grokbot` entries to
/// `scope_agents` in memory so upgraded installs are never re-prompted.
pub fn load_answers(state_dir: &Path) -> AnswerState {
    let st = read_state(state_dir);
    let answered = list_field(&st, "answered");
    let mut defaulted = list_field(&st, "defaulted");
    for id in &answered {
        defaulted.remove(id);
    }
    AnswerState {
        answered,
        defaulted,
    }
}

pub(super) fn save_answers(state_dir: &Path, a: &AnswerState) -> Result<(), String> {
    let mut st = read_state(state_dir);
    st.entry("version".to_string()).or_insert(json!(1));
    st.insert(
        "preferences".to_string(),
        json!({
            "answered": a.answered.iter().collect::<Vec<_>>(),
            "defaulted": a.defaulted.iter().collect::<Vec<_>>(),
        }),
    );
    let body = serde_json::to_string_pretty(&Value::Object(st))
        .map_err(|e| format!("cannot encode {STATE_FILE}: {e}"))?;
    fs::create_dir_all(state_dir).map_err(|e| format!("cannot create state dir: {e}"))?;
    let path = state_dir.join(STATE_FILE);
    kit::atomic_write(&path, body.as_bytes(), None)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

pub(super) fn mark(a: &mut AnswerState, id: &str, answered: bool) {
    let cid = canonical_key_id(id);
    if answered {
        a.defaulted.remove(cid);
        a.answered.insert(cid.to_string());
    } else if !a.answered.contains(cid) {
        a.defaulted.insert(cid.to_string());
    }
}

/// "answered", "defaulted", or "pending".
pub fn key_status(a: &AnswerState, id: &str) -> &'static str {
    let cid = canonical_key_id(id);
    if a.answered.contains(cid) {
        "answered"
    } else if a.defaulted.contains(cid) {
        "defaulted"
    } else {
        "pending"
    }
}

/// Keys the user has not answered yet (never configured, or defaulted by a
/// non-interactive run), filtered by platform.
pub fn pending_keys(state_dir: &Path, platform: Option<&str>) -> Vec<&'static PrefKey> {
    let a = load_answers(state_dir);
    PREF_KEYS
        .iter()
        .filter(|k| !a.answered.contains(k.id))
        .filter(|k| applies(k, platform))
        .collect()
}

// ---------- values ----------

pub(super) fn default_value(key: &PrefKey) -> Value {
    if key.kind == "number" {
        json!(key.default.parse::<f64>().unwrap_or(0.0))
    } else {
        json!(key.default)
    }
}

pub(super) fn direct_config_value<'a>(cfg: &'a Value, key: &PrefKey) -> Option<&'a Value> {
    cfg.get("preferences").and_then(|p| p.get(key.id))
}

pub fn config_value<'a>(cfg: &'a Value, key: &PrefKey) -> Option<&'a Value> {
    if let Some(v) = direct_config_value(cfg, key) {
        return Some(v);
    }
    if key.id == "scope_agents" {
        return cfg
            .get("preferences")
            .and_then(|p| p.get(LEGACY_SCOPE_AGENTS_ID));
    }
    None
}

const ON_ALIASES: &[&str] = &["on", "true", "1", "yes", "y", "enabled"];
const OFF_ALIASES: &[&str] = &["off", "false", "0", "no", "n", "disabled"];

fn canonical_enum_choice(key: &PrefKey, raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if key.id == "scope_agents" && lower == LEGACY_THIS_AGENT_VAL {
        return Some("this-agent");
    }
    if let Some(c) = key.choices.iter().copied().find(|c| *c == lower) {
        return Some(c);
    }
    key.choices.iter().copied().find(|&c| match c {
        "on" | "true" => ON_ALIASES.contains(&lower.as_str()),
        "off" | "false" => OFF_ALIASES.contains(&lower.as_str()),
        _ => false,
    })
}

fn canonical_enum_json(key: &PrefKey, val: &Value) -> Value {
    if key.kind != "enum" {
        return val.clone();
    }
    match val {
        Value::String(s) => canonical_enum_choice(key, s)
            .map(|c| json!(c))
            .unwrap_or_else(|| val.clone()),
        Value::Bool(b) => canonical_enum_choice(key, if *b { "true" } else { "false" })
            .map(|c| json!(c))
            .unwrap_or_else(|| val.clone()),
        Value::Number(n) => n
            .as_i64()
            .and_then(|i| canonical_enum_choice(key, if i != 0 { "1" } else { "0" }))
            .map(|c| json!(c))
            .unwrap_or_else(|| val.clone()),
        _ => val.clone(),
    }
}

pub fn effective_value(cfg: &Value, key: &PrefKey) -> Value {
    if let Some(val) = config_value(cfg, key) {
        return canonical_enum_json(key, val);
    }
    default_value(key)
}

fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

pub fn validate(key: &PrefKey, raw: &str) -> Result<Value, String> {
    let raw = raw.trim();
    let raw = if raw.is_empty() { key.default } else { raw };
    match key.kind {
        "number" => {
            let n: f64 = raw
                .parse()
                .map_err(|_| format!("{} expects a number, got '{raw}'", key.id))?;
            if !n.is_finite() || n < 0.0 {
                return Err(format!("{} cannot be negative ({raw})", key.id));
            }
            Ok(json!(n))
        }
        "time_range" => {
            let ok =
                raw.split_once('-')
                    .is_some_and(|(s, e)| match (parse_hhmm(s), parse_hhmm(e)) {
                        (Some(a), Some(b)) => a != b,
                        _ => false,
                    });
            if !ok {
                return Err(format!(
                    "{} expects HH:MM-HH:MM with different start and end, got '{raw}'",
                    key.id
                ));
            }
            Ok(json!(raw))
        }
        _ => canonical_enum_choice(key, raw)
            .map(|c| json!(c))
            .ok_or_else(|| {
                format!(
                    "{} expects one of {}, got '{raw}'",
                    key.id,
                    key.choices.join(", ")
                )
            }),
    }
}

#[path = "preferences_mutate.rs"]
mod preferences_mutate;
pub use preferences_mutate::{
    apply_defaults_noninteractive, keep_defaults, mark_answered, option_text, prompt_payload,
    reset_defaults, set_pref, status_json,
};
pub(super) use preferences_mutate::{question_text, write_config};

/// Build the structured UI/API preferences descriptor list for `<state_dir>/config.json`.
pub fn build_preferences(
    state_dir: &std::path::Path,
    cfg: &serde_json::Value,
) -> Vec<serde_json::Value> {
    let answers = load_answers(state_dir);
    PREF_KEYS
        .iter()
        .chain(OPTIONAL_PREF_KEYS.iter())
        .map(|k| {
            let choice_options: Vec<serde_json::Value> = k
                .choices
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "value": c,
                        "label": choice_short_label(k.id, c),
                        "summary": option_text(k, c),
                    })
                })
                .collect();
            serde_json::json!({
                "id": k.id,
                "path": format!("preferences.{}", k.id),
                "label": k.label,
                "description": k.description,
                "kind": k.kind,
                "choices": k.choices,
                "choice_options": choice_options,
                "default": k.default,
                "value": effective_value(cfg, k),
                "status": key_status(&answers, k.id),
            })
        })
        .collect()
}
