// gateway/src/setup/preferences_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use crate::setup::preferences::*;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_state(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("locaility-prefs-{tag}-{}-{n}", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn read_json(path: PathBuf) -> Value {
    serde_json::from_str(&fs::read_to_string(path).expect("read")).expect("json")
}

#[test]
fn defaults_are_safe() {
    let want = [
        ("scope_grokbot", "ask-new"),
        ("scope_projects", "ask-new"),
        ("cloud_fallback", "ask"),
        ("model_downloads", "ask"),
        ("model_download_limit_gib", "0"),
        ("heavy_gpu", "quiet-hours"),
        ("quiet_hours", "02:00-08:00"),
        ("networked_nodes", "off"),
        ("updates", "notify"),
        ("usage_log", "on"),
        ("profile_posture", "balanced"),
        ("profile_sync", "on"),
    ];
    assert_eq!(PREF_KEYS.len(), want.len());
    for (id, def) in want {
        assert_eq!(find_key(id).expect(id).default, def, "{id}");
    }
}

#[test]
fn validation_rejects_bad_values() {
    let cf = find_key("cloud_fallback").unwrap();
    assert!(validate(cf, "sometimes").is_err());
    assert_eq!(validate(cf, "NEVER").unwrap(), json!("never"));
    let q = find_key("quiet_hours").unwrap();
    assert!(validate(q, "2am-8am").is_err());
    assert!(validate(q, "25:00-08:00").is_err());
    assert!(validate(q, "08:00-08:00").is_err());
    assert_eq!(validate(q, "23:00-05:00").unwrap(), json!("23:00-05:00"));
    let n = find_key("model_download_limit_gib").unwrap();
    assert!(validate(n, "-1").is_err());
    assert!(validate(n, "big").is_err());
    assert_eq!(validate(n, "12.5").unwrap(), json!(12.5));
    let pp = find_key("profile_posture").unwrap();
    assert!(validate(pp, "turbo").is_err());
    assert_eq!(validate(pp, "ECO").unwrap(), json!("eco"));
    assert_eq!(validate(pp, "balanced").unwrap(), json!("balanced"));
    assert_eq!(validate(pp, "quality").unwrap(), json!("quality"));
    let ps = find_key("profile_sync").unwrap();
    assert!(validate(ps, "maybe").is_err());
    assert_eq!(validate(ps, "OFF").unwrap(), json!("off"));
    assert_eq!(validate(ps, "on").unwrap(), json!("on"));
}

#[test]
fn fresh_state_is_all_pending() {
    let dir = temp_state("fresh");
    assert_eq!(pending_keys(&dir, None).len(), PREF_KEYS.len());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn non_interactive_defaults_stay_unanswered() {
    let dir = temp_state("nonint");
    let mut cfg = json!({});
    let waiting = apply_defaults_noninteractive(&dir, &mut cfg, false).unwrap();
    assert_eq!(waiting.len(), PREF_KEYS.len());
    assert_eq!(cfg["preferences"]["networked_nodes"], json!("off"));
    assert_eq!(cfg["preferences"]["quiet_hours"], json!("02:00-08:00"));
    let a = load_answers(&dir);
    assert!(a.answered.is_empty());
    assert_eq!(a.defaulted.len(), PREF_KEYS.len());
    assert_eq!(key_status(&a, "updates"), "defaulted");
    // Still pending, so the next interactive session asks again.
    assert_eq!(pending_keys(&dir, None).len(), PREF_KEYS.len());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn non_interactive_keeps_existing_config_values() {
    let dir = temp_state("existing");
    let mut cfg = json!({"preferences": {"updates": "manual"}});
    apply_defaults_noninteractive(&dir, &mut cfg, false).unwrap();
    assert_eq!(cfg["preferences"]["updates"], json!("manual"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn set_marks_answered_and_clears_defaulted() {
    let dir = temp_state("set");
    let mut cfg = json!({});
    apply_defaults_noninteractive(&dir, &mut cfg, false).unwrap();
    let v = set_pref(&dir, &mut cfg, "cloud_fallback", "never", false).unwrap();
    assert_eq!(v, json!("never"));
    let a = load_answers(&dir);
    assert!(a.answered.contains("cloud_fallback"));
    assert!(!a.defaulted.contains("cloud_fallback"));
    assert!(!pending_keys(&dir, None)
        .iter()
        .any(|k| k.id == "cloud_fallback"));
    assert!(set_pref(&dir, &mut cfg, "nope", "x", false).is_err());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn keep_defaults_marks_answered_without_changing_values() {
    let dir = temp_state("keep");
    let mut cfg = json!({});
    apply_defaults_noninteractive(&dir, &mut cfg, false).unwrap();
    set_pref(&dir, &mut cfg, "updates", "manual", false).unwrap();
    let kept = keep_defaults(&dir, &mut cfg, None, false).unwrap();
    assert_eq!(kept.len(), PREF_KEYS.len() - 1);
    assert_eq!(cfg["preferences"]["updates"], json!("manual"));
    assert!(pending_keys(&dir, None).is_empty());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn keep_defaults_respects_platform() {
    let dir = temp_state("keepplat");
    let mut cfg = json!({});
    keep_defaults(&dir, &mut cfg, Some("grokbot"), false).unwrap();
    let pending: Vec<&str> = pending_keys(&dir, None).iter().map(|k| k.id).collect();
    assert_eq!(pending, vec!["scope_projects"]);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn platform_filters_scope_keys() {
    let dir = temp_state("plat");
    let grok: Vec<&str> = pending_keys(&dir, Some("grokbot"))
        .iter()
        .map(|k| k.id)
        .collect();
    assert!(grok.contains(&"scope_grokbot"));
    assert!(!grok.contains(&"scope_projects"));
    let other: Vec<&str> = pending_keys(&dir, Some("codex"))
        .iter()
        .map(|k| k.id)
        .collect();
    assert!(!other.contains(&"scope_grokbot"));
    assert!(other.contains(&"scope_projects"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn seen_options_survive_preference_writes() {
    let dir = temp_state("seen");
    fs::write(
        dir.join(STATE_FILE),
        r#"{"version": 1, "seen_options": ["secret_guard"]}"#,
    )
    .unwrap();
    let mut cfg = json!({});
    apply_defaults_noninteractive(&dir, &mut cfg, false).unwrap();
    let st = read_json(dir.join(STATE_FILE));
    assert_eq!(st["seen_options"], json!(["secret_guard"]));
    let seen = crate::setup::options::load_seen_options(&dir, &cfg);
    crate::setup::options::save_seen_options(&dir, &seen).unwrap();
    let st = read_json(dir.join(STATE_FILE));
    assert_eq!(st["seen_options"], json!(["secret_guard"]));
    assert!(st["preferences"]["defaulted"].as_array().unwrap().len() == PREF_KEYS.len());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn dry_run_writes_nothing() {
    let dir = temp_state("dry");
    let mut cfg = json!({});
    apply_defaults_noninteractive(&dir, &mut cfg, true).unwrap();
    keep_defaults(&dir, &mut cfg, None, true).unwrap();
    assert!(!dir.join(STATE_FILE).exists());
    assert!(!dir.join("config.json").exists());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn prompt_payload_lists_keep_defaults_first() {
    let dir = temp_state("payload");
    let cfg = json!({});
    let p = prompt_payload(&dir, &cfg, Some("grokbot"));
    assert_eq!(p["schema"], json!(PAYLOAD_SCHEMA));
    assert_eq!(p["action_required"], json!(true));
    assert_eq!(p["keys"][0]["options"][0]["choice"], json!("keep-defaults"));
    assert_eq!(
        p["grokbot_question"]["options"][0]["text"],
        json!("Have all Grok Bots utilize LocAIlity from now on")
    );
    assert!(p.get("project_question").is_none());
    let o = prompt_payload(&dir, &cfg, Some("codex"));
    assert_eq!(
        o["project_question"]["question"],
        json!("Where should this agent tool use LocAIlity?")
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn newly_added_key_is_prompted_after_others_were_answered() {
    let dir = temp_state("newkey");
    let mut cfg = json!({});
    keep_defaults(&dir, &mut cfg, None, false).unwrap();
    // Simulate an older state that predates one key.
    let mut st = read_json(dir.join(STATE_FILE));
    let answered: Vec<Value> = st["preferences"]["answered"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| *v != "usage_log")
        .cloned()
        .collect();
    st["preferences"]["answered"] = json!(answered);
    fs::write(dir.join(STATE_FILE), st.to_string()).unwrap();
    let pending: Vec<&str> = pending_keys(&dir, None).iter().map(|k| k.id).collect();
    assert_eq!(pending, vec!["usage_log"]);
    fs::remove_dir_all(&dir).ok();
}
