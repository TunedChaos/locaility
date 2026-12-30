// gateway/src/setup/preferences.rs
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

use crate::kit;

pub const STATE_FILE: &str = "setup-state.json";
pub const PAYLOAD_SCHEMA: &str = "locaility.configure.v1";
pub const INTRODUCED_IN: &str = "0.10.0";

pub struct PrefKey {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// "enum", "number", or "time_range".
    pub kind: &'static str,
    pub choices: &'static [&'static str],
    pub default: &'static str,
}

pub const PREF_KEYS: &[PrefKey] = &[
    PrefKey {
        id: "scope_grokbot",
        label: "Grok Bot scope",
        description: "Which Grok Bots use LocAIlity: all bots from now on, only this bot, \
                      or ask each time a new bot is created.",
        kind: "enum",
        choices: &["all", "this-bot", "ask-new"],
        default: "ask-new",
    },
    PrefKey {
        id: "scope_projects",
        label: "Project scope",
        description: "Where this agent tool uses LocAIlity: every project or workspace, \
                      only this project, or ask in each new project.",
        kind: "enum",
        choices: &["global", "project", "ask-new"],
        default: "ask-new",
    },
    PrefKey {
        id: "cloud_fallback",
        label: "Cloud fallback",
        description: "What to do when local models cannot serve a job: ask each time, \
                      fall back to cloud automatically, or never use cloud.",
        kind: "enum",
        choices: &["ask", "auto", "never"],
        default: "ask",
    },
    PrefKey {
        id: "model_downloads",
        label: "Model downloads",
        description: "Always ask before downloading a model, or allow downloads \
                      automatically up to model_download_limit_gib.",
        kind: "enum",
        choices: &["ask", "auto"],
        default: "ask",
    },
    PrefKey {
        id: "model_download_limit_gib",
        label: "Automatic download size limit (GiB)",
        description: "Largest model that model_downloads=auto may download without asking. \
                      0 means every download still asks.",
        kind: "number",
        choices: &[],
        default: "0",
    },
    PrefKey {
        id: "heavy_gpu",
        label: "Heavy GPU work",
        description: "Run heavy GPU work anytime, or only inside the quiet_hours window.",
        kind: "enum",
        choices: &["anytime", "quiet-hours"],
        default: "quiet-hours",
    },
    PrefKey {
        id: "quiet_hours",
        label: "Quiet-hours window",
        description: "Local-time window HH:MM-HH:MM for heavy GPU work when heavy_gpu is \
                      quiet-hours. A start later than the end means the window crosses midnight.",
        kind: "time_range",
        choices: &[],
        default: "02:00-08:00",
    },
    PrefKey {
        id: "networked_nodes",
        label: "Networked nodes",
        description: "Use other machines on your network for local models. Off unless you \
                      turn it on.",
        kind: "enum",
        choices: &["off", "on"],
        default: "off",
    },
    PrefKey {
        id: "updates",
        label: "Updates",
        description: "Update manually, get notified when an update is available, or install \
                      automatically after CI passes.",
        kind: "enum",
        choices: &["manual", "notify", "auto"],
        default: "notify",
    },
    PrefKey {
        id: "usage_log",
        label: "Usage log",
        description: "Record local versus non-local usage in the usage log.",
        kind: "enum",
        choices: &["on", "off"],
        default: "on",
    },
    PrefKey {
        id: "profile_posture",
        label: "Model profile posture",
        description: "Default optimization posture for per-model parameter profiles: eco (lower spend and faster), balanced (default), or quality (higher token and effort headroom).",
        kind: "enum",
        choices: &["eco", "balanced", "quality"],
        default: "balanced",
    },
    PrefKey {
        id: "profile_sync",
        label: "Model profile sync",
        description: "Sync SHA-256 verified model profiles from TunedChaos/locaility-profiles during install, update, and model downloads (never during inference).",
        kind: "enum",
        choices: &["on", "off"],
        default: "on",
    },
];

/// Non-prompted advanced security preferences accepted by `locaility configure --set`.
pub const OPTIONAL_PREF_KEYS: &[PrefKey] = &[PrefKey {
    id: "require_attestation",
    label: "Require SLSA provenance attestation",
    description: "Require GitHub OIDC SLSA v1 build-provenance attestation verification via gh attestation verify on remote profile and binary downloads.",
    kind: "enum",
    choices: &["off", "on", "true", "false"],
    default: "off",
}];

pub const GROKBOT_QUESTION: &str = "How should LocAIlity apply to your Grok Bots?";
pub const GROKBOT_OPTIONS: &[(&str, &str)] = &[
    ("all", "Have all Grok Bots utilize LocAIlity from now on"),
    (
        "this-bot",
        "Have only this bot utilize LocAIlity from now on",
    ),
    (
        "ask-new",
        "Ask the user every time a new bot is created if they want to use LocAIlity on the new bot",
    ),
];
pub const PROJECT_QUESTION: &str = "Where should this agent tool use LocAIlity?";
pub const PROJECT_OPTIONS: &[(&str, &str)] = &[
    ("global", "Use LocAIlity in every project or workspace"),
    ("project", "Use LocAIlity only in this project"),
    ("ask-new", "Ask in each new project or workspace"),
];

pub fn find_key(id: &str) -> Option<&'static PrefKey> {
    PREF_KEYS
        .iter()
        .chain(OPTIONAL_PREF_KEYS.iter())
        .find(|k| k.id == id)
}

fn is_grokbot(platform: Option<&str>) -> bool {
    platform.is_some_and(|p| p.eq_ignore_ascii_case("grokbot"))
}

/// scope_grokbot is only offered to Grok Bot; scope_projects to every other
/// tool. With no platform given, both are offered.
pub fn applies(key: &PrefKey, platform: Option<&str>) -> bool {
    match (key.id, platform) {
        (_, None) => true,
        ("scope_grokbot", p) => is_grokbot(p),
        ("scope_projects", p) => !is_grokbot(p),
        _ => true,
    }
}

pub(super) fn normalize_platform(p: Option<&str>) -> Result<Option<String>, String> {
    match p {
        None => Ok(None),
        Some(s) if s.eq_ignore_ascii_case("grokbot") => Ok(Some("grokbot".into())),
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
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Default, Debug, Clone)]
pub struct AnswerState {
    pub answered: BTreeSet<String>,
    pub defaulted: BTreeSet<String>,
}

pub fn load_answers(state_dir: &Path) -> AnswerState {
    let st = read_state(state_dir);
    AnswerState {
        answered: list_field(&st, "answered"),
        defaulted: list_field(&st, "defaulted"),
    }
}

fn save_answers(state_dir: &Path, a: &AnswerState) -> Result<(), String> {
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

fn mark(a: &mut AnswerState, id: &str, answered: bool) {
    if answered {
        a.defaulted.remove(id);
        a.answered.insert(id.to_string());
    } else if !a.answered.contains(id) {
        a.defaulted.insert(id.to_string());
    }
}

/// "answered", "defaulted", or "pending".
pub fn key_status(a: &AnswerState, id: &str) -> &'static str {
    if a.answered.contains(id) {
        "answered"
    } else if a.defaulted.contains(id) {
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

fn default_value(key: &PrefKey) -> Value {
    if key.kind == "number" {
        json!(key.default.parse::<f64>().unwrap_or(0.0))
    } else {
        json!(key.default)
    }
}

pub fn config_value<'a>(cfg: &'a Value, key: &PrefKey) -> Option<&'a Value> {
    cfg.get("preferences").and_then(|p| p.get(key.id))
}

pub fn effective_value(cfg: &Value, key: &PrefKey) -> Value {
    config_value(cfg, key)
        .cloned()
        .unwrap_or_else(|| default_value(key))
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
        _ => {
            let lower = raw.to_ascii_lowercase();
            key.choices
                .iter()
                .find(|c| **c == lower)
                .map(|c| json!(c))
                .ok_or_else(|| {
                    format!(
                        "{} expects one of {}, got '{raw}'",
                        key.id,
                        key.choices.join(", ")
                    )
                })
        }
    }
}

fn put_config(cfg: &mut Value, id: &str, value: Value) -> Result<(), String> {
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    obj.entry("preferences".to_string())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "config preferences section is not an object".to_string())?
        .insert(id.to_string(), value);
    Ok(())
}

pub(super) fn write_config(state_dir: &Path, cfg: &Value) -> Result<(), String> {
    let _ = crate::version::backup_config(state_dir);
    fs::create_dir_all(state_dir).map_err(|e| format!("cannot create state dir: {e}"))?;
    let path = state_dir.join("config.json");
    let mut body = serde_json::to_string_pretty(cfg).unwrap_or_default();
    body.push('\n');
    kit::atomic_write(&path, body.as_bytes(), None)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Set one key in memory and mark it answered. Writes only setup-state.json
/// (unless dry_run); the caller writes config.json.
pub fn set_pref(
    state_dir: &Path,
    cfg: &mut Value,
    id: &str,
    raw: &str,
    dry_run: bool,
) -> Result<Value, String> {
    let key = find_key(id).ok_or_else(|| {
        format!(
            "unknown preference '{id}' (valid: {})",
            PREF_KEYS
                .iter()
                .map(|k| k.id)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let value = validate(key, raw)?;
    put_config(cfg, key.id, value.clone())?;
    if !dry_run {
        let mut a = load_answers(state_dir);
        mark(&mut a, key.id, true);
        save_answers(state_dir, &a)?;
    }
    Ok(value)
}

/// Non-interactive: give every unanswered key its default when the config
/// does not already hold a value, and record it as defaulted (not answered).
/// Returns the ids that are still waiting for an answer.
pub fn apply_defaults_noninteractive(
    state_dir: &Path,
    cfg: &mut Value,
    dry_run: bool,
) -> Result<Vec<String>, String> {
    let mut a = load_answers(state_dir);
    let mut changed = false;
    for key in PREF_KEYS {
        if a.answered.contains(key.id) {
            continue;
        }
        if config_value(cfg, key).is_none() {
            put_config(cfg, key.id, default_value(key))?;
            changed = true;
        }
        if !a.defaulted.contains(key.id) {
            a.defaulted.insert(key.id.to_string());
            changed = true;
        }
    }
    if changed && !dry_run {
        save_answers(state_dir, &a)?;
    }
    Ok(pending_ids_from(&a, None))
}

fn pending_ids_from(a: &AnswerState, platform: Option<&str>) -> Vec<String> {
    PREF_KEYS
        .iter()
        .filter(|k| !a.answered.contains(k.id) && applies(k, platform))
        .map(|k| k.id.to_string())
        .collect()
}

/// Accept the current values (defaults unless changed) for every unanswered
/// applicable key and mark them answered.
pub fn keep_defaults(
    state_dir: &Path,
    cfg: &mut Value,
    platform: Option<&str>,
    dry_run: bool,
) -> Result<Vec<String>, String> {
    let mut a = load_answers(state_dir);
    let mut kept = Vec::new();
    for key in PREF_KEYS {
        if a.answered.contains(key.id) || !applies(key, platform) {
            continue;
        }
        if config_value(cfg, key).is_none() {
            put_config(cfg, key.id, default_value(key))?;
        }
        mark(&mut a, key.id, true);
        kept.push(key.id.to_string());
    }
    if !dry_run && !kept.is_empty() {
        save_answers(state_dir, &a)?;
    }
    Ok(kept)
}

pub fn reset_defaults(state_dir: &Path, cfg: &mut Value, dry_run: bool) -> Result<(), String> {
    let mut a = load_answers(state_dir);
    for key in PREF_KEYS {
        put_config(cfg, key.id, default_value(key))?;
        mark(&mut a, key.id, true);
    }
    if !dry_run {
        save_answers(state_dir, &a)?;
    }
    Ok(())
}

/// Mark named preference ids as answered in `<state_dir>/setup-state.json`.
pub fn mark_answered(state_dir: &Path, ids: &[String]) -> Result<(), String> {
    let clean: Vec<&str> = ids
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if clean.is_empty() {
        return Ok(());
    }
    let mut a = load_answers(state_dir);
    for id in clean {
        mark(&mut a, id, true);
    }
    save_answers(state_dir, &a)
}

// ---------- payloads ----------

pub(super) fn option_text(key: &PrefKey, choice: &str) -> String {
    let table: &[(&str, &str)] = match key.id {
        "scope_grokbot" => GROKBOT_OPTIONS,
        "scope_projects" => PROJECT_OPTIONS,
        _ => &[],
    };
    table
        .iter()
        .find(|(c, _)| *c == choice)
        .map(|(_, t)| (*t).to_string())
        .unwrap_or_else(|| choice.to_string())
}

pub(super) fn question_text(key: &PrefKey) -> String {
    match key.id {
        "scope_grokbot" => GROKBOT_QUESTION.to_string(),
        "scope_projects" => PROJECT_QUESTION.to_string(),
        _ => key.label.to_string(),
    }
}

fn key_json(state_dir_status: &str, cfg: &Value, key: &PrefKey) -> Value {
    let current = effective_value(cfg, key);
    let mut options = vec![json!({
        "choice": "keep-defaults",
        "text": format!("Keep defaults ({})", key.default),
    })];
    if key.kind == "enum" {
        for c in key.choices {
            options.push(json!({"choice": c, "text": option_text(key, c)}));
        }
    }
    json!({
        "id": key.id,
        "path": format!("preferences.{}", key.id),
        "label": key.label,
        "description": key.description,
        "kind": key.kind,
        "choices": key.choices,
        "default": key.default,
        "current": current,
        "status": state_dir_status,
        "introduced_in": INTRODUCED_IN,
        "question": question_text(key),
        "options": options,
        "set_command": format!("locaility configure --set {}=<value>", key.id),
    })
}

pub fn prompt_payload(state_dir: &Path, cfg: &Value, platform: Option<&str>) -> Value {
    let a = load_answers(state_dir);
    let keys: Vec<Value> = pending_keys(state_dir, platform)
        .iter()
        .map(|k| key_json(key_status(&a, k.id), cfg, k))
        .collect();
    let mut out = json!({
        "schema": PAYLOAD_SCHEMA,
        "action_required": !keys.is_empty(),
        "instructions": "These settings were never answered by the user. Offer 'Keep defaults' \
                         first. If the user keeps defaults, run keep_defaults_command. Otherwise \
                         record each answer with its set_command. In a non-interactive install the \
                         defaults are applied and marked defaulted; ask again the next time the \
                         user is present.",
        "keep_defaults_command": "locaility configure --keep-defaults",
        "keys": keys,
    });
    if platform.is_none() || is_grokbot(platform) {
        out["grokbot_question"] = json!({
            "id": "scope_grokbot",
            "question": GROKBOT_QUESTION,
            "options": GROKBOT_OPTIONS.iter().map(|(c, t)| json!({"choice": c, "text": t})).collect::<Vec<_>>(),
        });
    }
    if !is_grokbot(platform) {
        out["project_question"] = json!({
            "id": "scope_projects",
            "question": PROJECT_QUESTION,
            "options": PROJECT_OPTIONS.iter().map(|(c, t)| json!({"choice": c, "text": t})).collect::<Vec<_>>(),
        });
    }
    out
}

pub fn status_json(state_dir: &Path, cfg: &Value, platform: Option<&str>) -> Value {
    let a = load_answers(state_dir);
    let keys: Vec<Value> = PREF_KEYS
        .iter()
        .filter(|k| applies(k, platform))
        .map(|k| {
            json!({
                "id": k.id,
                "path": format!("preferences.{}", k.id),
                "value": effective_value(cfg, k),
                "default": k.default,
                "status": key_status(&a, k.id),
            })
        })
        .collect();
    let unanswered = keys
        .iter()
        .filter(|k| k["status"] != json!("answered"))
        .count();
    json!({
        "schema": PAYLOAD_SCHEMA,
        "unanswered_count": unanswered,
        "keys": keys,
    })
}
