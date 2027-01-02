// crates/locaility-domain/src/setup/preferences_mutate.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Preference mutation helpers (`set_pref`, `keep_defaults`, `reset_defaults`,
//! `apply_defaults_noninteractive`) and JSON prompt/status payload builders.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use super::{
    applies, canonical_key_id, choice_short_label, choice_summary, classify_platform_scope,
    config_value, default_value, direct_config_value, effective_value, find_key,
    is_legacy_grokbot_platform, key_status, load_answers, mark, pending_keys, save_answers,
    AnswerState, PlatformScopeKind, PrefKey, AGENT_SCOPE_OPTIONS, AGENT_SCOPE_QUESTION,
    GROKBOT_OPTIONS, GROKBOT_QUESTION, INTRODUCED_IN, LEGACY_SCOPE_AGENTS_ID, PAYLOAD_SCHEMA,
    PREF_KEYS, PROJECT_OPTIONS, PROJECT_QUESTION,
};
use crate::kit;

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

pub(in crate::setup) fn write_config(state_dir: &Path, cfg: &Value) -> Result<(), String> {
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
    let value = super::validate(key, raw)?;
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

pub fn option_text(key: &PrefKey, choice: &str) -> String {
    choice_summary(key.id, choice)
}

pub(in crate::setup) fn question_text(key: &PrefKey) -> String {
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
