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

pub use super::preferences_copy::{
    choice_short_label, choice_summary, classify_platform_scope, PlatformScopeKind,
    AGENT_SCOPE_OPTIONS, AGENT_SCOPE_QUESTION, GROKBOT_OPTIONS, GROKBOT_QUESTION, PROJECT_OPTIONS,
    PROJECT_QUESTION,
};
use crate::kit;

pub const STATE_FILE: &str = "setup-state.json";
pub const PAYLOAD_SCHEMA: &str = "locaility.configure.v1";
pub const INTRODUCED_IN: &str = "0.10.0";

pub const LEGACY_SCOPE_AGENTS_ID: &str = "scope_grokbot";
pub const LEGACY_THIS_AGENT_VAL: &str = "this-bot";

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
        id: "scope_agents",
        label: "Individual AI agents and bots",
        description: "For AI systems that spin up separate named, persistent, scheduled, or \
                      orchestrated agents or bots with their own identity or memory (such as \
                      Grok Bot, OpenClaw, Letta, Hermes Agent, or Google Antigravity \
                      Orchestrator): choose whether all of them use LocAIlity, only the current \
                      one does, or each new one asks first.",
        kind: "enum",
        choices: &["all", "this-agent", "ask-new"],
        default: "ask-new",
    },
    PrefKey {
        id: "scope_projects",
        label: "Project and folder workspaces",
        description: "For coding tools working inside code folders and repositories on this \
                      computer (such as Claude Code, Codex, Cursor, opencode, Grok Build, or \
                      Antigravity in a repo): choose whether LocAIlity applies in every project, \
                      only the current project, or asks when you open a new project.",
        kind: "enum",
        choices: &["global", "project", "ask-new"],
        default: "ask-new",
    },
    PrefKey {
        id: "cloud_fallback",
        label: "When local models need cloud help",
        description: "What to do if a task is too large or difficult for your local models: ask \
                      you first, fall back to a cloud AI automatically, or stay strictly local.",
        kind: "enum",
        choices: &["ask", "auto", "never"],
        default: "ask",
    },
    PrefKey {
        id: "model_downloads",
        label: "Downloading new AI models",
        description: "Always ask before downloading a model to disk, or allow automatic \
                      downloads for models up to the size limit below.",
        kind: "enum",
        choices: &["ask", "auto"],
        default: "ask",
    },
    PrefKey {
        id: "model_download_limit_gib",
        label: "Automatic download size limit (GiB)",
        description: "Largest model size (in GiB) that can download automatically when \
                      model_downloads is set to auto. Set to 0 so every download still asks.",
        kind: "number",
        choices: &[],
        default: "0",
    },
    PrefKey {
        id: "heavy_gpu",
        label: "Heavy graphics card (GPU) jobs",
        description: "Allow heavy background GPU work such as speed benchmarks anytime, or only \
                      during your quiet-hours window when you are away.",
        kind: "enum",
        choices: &["anytime", "quiet-hours"],
        default: "quiet-hours",
    },
    PrefKey {
        id: "quiet_hours",
        label: "Quiet-hours time window",
        description: "Local 24-hour time window (HH:MM-HH:MM, for example 02:00-08:00) when \
                      heavy GPU jobs may run. A start time later than the end crosses midnight.",
        kind: "time_range",
        choices: &[],
        default: "02:00-08:00",
    },
    PrefKey {
        id: "networked_nodes",
        label: "Other computers on your network",
        description: "Allow LocAIlity to run local models across other paired worker computers \
                      on your LAN or Tailscale network. Off unless you turn it on.",
        kind: "enum",
        choices: &["off", "on"],
        default: "off",
    },
    PrefKey {
        id: "updates",
        label: "LocAIlity software updates",
        description: "Update manually yourself, get notified when a new release is ready, or \
                      install verified updates automatically after automated CI checks pass.",
        kind: "enum",
        choices: &["manual", "notify", "auto"],
        default: "notify",
    },
    PrefKey {
        id: "usage_log",
        label: "Local usage and savings log",
        description: "Keep a private local log of local versus cloud requests so the dashboard \
                      can show your local share and estimated cost savings.",
        kind: "enum",
        choices: &["on", "off"],
        default: "on",
    },
    PrefKey {
        id: "profile_posture",
        label: "Model speed vs quality balance",
        description: "Default tuning posture for model parameter profiles: eco (faster and lower \
                      power), balanced (recommended default), or quality (extra reasoning \
                      headroom).",
        kind: "enum",
        choices: &["eco", "balanced", "quality"],
        default: "balanced",
    },
    PrefKey {
        id: "profile_sync",
        label: "Community model profile updates",
        description: "Download SHA-256 verified model tuning profiles from \
                      TunedChaos/locaility-profiles during install, update, and model downloads \
                      (never during AI prompts).",
        kind: "enum",
        choices: &["on", "off"],
        default: "on",
    },
];

/// Non-prompted advanced security and hook preferences accepted by `locaility configure --set`.
pub const OPTIONAL_PREF_KEYS: &[PrefKey] = &[
    PrefKey {
        id: "require_attestation",
        label: "Require cryptographic build attestation",
        description: "Strictly require GitHub OIDC SLSA v1 build-provenance verification via \
                      'gh attestation verify' whenever downloading remote profiles or binaries.",
        kind: "enum",
        choices: &["off", "on"],
        default: "off",
    },
    PrefKey {
        id: "hook_enforcement",
        label: "Pre-tool hook enforcement level",
        description: "Lifecycle hook delegation enforcement mode: enforce (default, blocks unwrapped test/build commands and unconsulted delegatable code edits while failing open when gateway is offline), warn (non-blocking notices), or off.",
        kind: "enum",
        choices: &["off", "warn", "enforce"],
        default: "enforce",
    },
    PrefKey {
        id: "auto_trial",
        label: "Weekly idle sandbox trials",
        description: "Weekly quiet/idle trial scope: off (default, zero-download checks only), harnesses (isolated temp-HOME sandbox trials), or all (sandbox harnesses plus top Pareto model challengers).",
        kind: "enum",
        choices: &["off", "harnesses", "all"],
        default: "off",
    },
];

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

fn is_legacy_grokbot_platform(platform: Option<&str>) -> bool {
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

fn default_value(key: &PrefKey) -> Value {
    if key.kind == "number" {
        json!(key.default.parse::<f64>().unwrap_or(0.0))
    } else {
        json!(key.default)
    }
}

fn direct_config_value<'a>(cfg: &'a Value, key: &PrefKey) -> Option<&'a Value> {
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

fn put_config(cfg: &mut Value, id: &str, value: Value) -> Result<(), String> {
    let cid = canonical_key_id(id);
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    let prefs = obj
        .entry("preferences".to_string())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "config preferences section is not an object".to_string())?;
    if cid == "scope_agents" {
        prefs.remove(LEGACY_SCOPE_AGENTS_ID);
    }
    prefs.insert(cid.to_string(), value);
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
/// does not already hold a canonical value, and record it as defaulted.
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
            if direct_config_value(cfg, key).is_none() && config_value(cfg, key).is_some() {
                put_config(cfg, key.id, effective_value(cfg, key))?;
            }
            continue;
        }
        if direct_config_value(cfg, key).is_none() {
            put_config(cfg, key.id, effective_value(cfg, key))?;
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
            if direct_config_value(cfg, key).is_none() && config_value(cfg, key).is_some() {
                put_config(cfg, key.id, effective_value(cfg, key))?;
            }
            continue;
        }
        if direct_config_value(cfg, key).is_none() {
            put_config(cfg, key.id, effective_value(cfg, key))?;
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

pub fn option_text(key: &PrefKey, choice: &str) -> String {
    choice_summary(key.id, choice)
}

pub(super) fn question_text(key: &PrefKey) -> String {
    match key.id {
        "scope_agents" => AGENT_SCOPE_QUESTION.to_string(),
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
            options.push(json!({
                "choice": c,
                "label": choice_short_label(key.id, c),
                "text": option_text(key, c),
            }));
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
    let kind = classify_platform_scope(platform);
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
    if matches!(
        kind,
        PlatformScopeKind::AgentsOnly | PlatformScopeKind::Hybrid
    ) {
        out["agent_question"] = json!({
            "id": "scope_agents",
            "question": AGENT_SCOPE_QUESTION,
            "options": AGENT_SCOPE_OPTIONS
                .iter()
                .map(|(c, t)| json!({"choice": c, "text": t}))
                .collect::<Vec<_>>(),
        });
    }
    // Preserve `grokbot_question` as a legacy mirror when unfiltered or explicitly on grokbot.
    if platform.is_none() || is_legacy_grokbot_platform(platform) {
        out["grokbot_question"] = json!({
            "id": LEGACY_SCOPE_AGENTS_ID,
            "question": GROKBOT_QUESTION,
            "options": GROKBOT_OPTIONS
                .iter()
                .map(|(c, t)| json!({"choice": c, "text": t}))
                .collect::<Vec<_>>(),
        });
    }
    if matches!(
        kind,
        PlatformScopeKind::ProjectsOnly | PlatformScopeKind::Hybrid
    ) {
        out["project_question"] = json!({
            "id": "scope_projects",
            "question": PROJECT_QUESTION,
            "options": PROJECT_OPTIONS
                .iter()
                .map(|(c, t)| json!({"choice": c, "text": t}))
                .collect::<Vec<_>>(),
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
