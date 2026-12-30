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
        ("scope_agents", "ask-new"),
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
    // Legacy alias resolves to canonical scope_agents.
    assert_eq!(find_key("scope_grokbot").unwrap().id, "scope_agents");
}

#[test]
fn validation_rejects_bad_values() {
    let sa = find_key("scope_agents").unwrap();
    assert!(validate(sa, " invalid ").is_err());
    assert_eq!(validate(sa, "all").unwrap(), json!("all"));
    assert_eq!(validate(sa, "this-agent").unwrap(), json!("this-agent"));
    assert_eq!(validate(sa, "THIS-BOT").unwrap(), json!("this-agent"));
    assert_eq!(validate(sa, "ask-new").unwrap(), json!("ask-new"));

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
fn legacy_scope_grokbot_migrates_without_reprompting() {
    let dir = temp_state("legacy-grokbot");
    let mut all_answered: Vec<&str> = PREF_KEYS
        .iter()
        .map(|k| {
            if k.id == "scope_agents" {
                "scope_grokbot"
            } else {
                k.id
            }
        })
        .collect();
    all_answered.sort_unstable();
    fs::write(
        dir.join(STATE_FILE),
        json!({"version": 1, "preferences": {"answered": all_answered, "defaulted": []}})
            .to_string(),
    )
    .unwrap();

    let mut cfg = json!({"preferences": {"scope_grokbot": "this-bot"}});
    let sa = find_key("scope_agents").unwrap();
    assert_eq!(effective_value(&cfg, sa), json!("this-agent"));
    let a = load_answers(&dir);
    assert_eq!(key_status(&a, "scope_agents"), "answered");
    assert_eq!(key_status(&a, "scope_grokbot"), "answered");
    assert!(pending_keys(&dir, None).is_empty());

    let p = prompt_payload(&dir, &cfg, Some("agents"));
    assert_eq!(p["action_required"], json!(false));

    // Writing via legacy alias normalizes key and value and strips stale scope_grokbot.
    let v = set_pref(&dir, &mut cfg, "scope_grokbot", "this-bot", false).unwrap();
    assert_eq!(v, json!("this-agent"));
    assert_eq!(cfg["preferences"]["scope_agents"], json!("this-agent"));
    assert!(cfg["preferences"].get("scope_grokbot").is_none());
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
fn platform_filters_agents_hybrid_and_projects_scopes() {
    let dir = temp_state("plat");
    for agent_plat in ["agents", "grokbot", "openclaw", "letta", "hermes"] {
        let keys: Vec<&str> = pending_keys(&dir, Some(agent_plat))
            .iter()
            .map(|k| k.id)
            .collect();
        assert!(keys.contains(&"scope_agents"), "{agent_plat}");
        assert!(!keys.contains(&"scope_projects"), "{agent_plat}");
    }
    for hybrid_plat in [
        "hybrid",
        "antigravity",
        "agy",
        "orchestrator",
        "factory",
        "goose",
        "unknown-future-agent",
    ] {
        let keys: Vec<&str> = pending_keys(&dir, Some(hybrid_plat))
            .iter()
            .map(|k| k.id)
            .collect();
        assert!(keys.contains(&"scope_agents"), "{hybrid_plat}");
        assert!(keys.contains(&"scope_projects"), "{hybrid_plat}");
    }
    for proj_plat in ["codex", "claude", "gemini", "grok", "cursor", "opencode"] {
        let keys: Vec<&str> = pending_keys(&dir, Some(proj_plat))
            .iter()
            .map(|k| k.id)
            .collect();
        assert!(!keys.contains(&"scope_agents"), "{proj_plat}");
        assert!(keys.contains(&"scope_projects"), "{proj_plat}");
    }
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
fn prompt_payload_lists_keep_defaults_first_and_preserves_legacy_mirror() {
    let dir = temp_state("payload");
    let cfg = json!({});
    let p = prompt_payload(&dir, &cfg, Some("grokbot"));
    assert_eq!(p["schema"], json!(PAYLOAD_SCHEMA));
    assert_eq!(p["action_required"], json!(true));
    assert_eq!(p["keys"][0]["options"][0]["choice"], json!("keep-defaults"));
    assert_eq!(p["agent_question"]["id"], json!("scope_agents"));
    assert_eq!(
        p["grokbot_question"]["options"][0]["text"],
        json!("Have all Grok Bots utilize LocAIlity from now on")
    );
    assert!(p.get("project_question").is_none());

    let oc = prompt_payload(&dir, &cfg, Some("openclaw"));
    assert_eq!(oc["agent_question"]["id"], json!("scope_agents"));
    assert!(oc.get("grokbot_question").is_none());
    assert!(oc.get("project_question").is_none());

    let agy = prompt_payload(&dir, &cfg, Some("antigravity"));
    assert_eq!(agy["agent_question"]["id"], json!("scope_agents"));
    assert_eq!(agy["project_question"]["id"], json!("scope_projects"));

    let o = prompt_payload(&dir, &cfg, Some("codex"));
    assert!(o.get("agent_question").is_none());
    assert_eq!(o["project_question"]["question"], json!(PROJECT_QUESTION));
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

#[test]
fn every_preference_key_has_unique_choices_and_unique_short_labels() {
    use std::collections::BTreeSet;

    for key in PREF_KEYS.iter().chain(OPTIONAL_PREF_KEYS.iter()) {
        let mut seen_choices = BTreeSet::new();
        let mut seen_labels = BTreeSet::new();
        for choice in key.choices {
            assert!(
                seen_choices.insert(*choice),
                "preference '{}' declares duplicate choice '{choice}'",
                key.id
            );
            let label = choice_short_label(key.id, choice)
                .trim()
                .to_ascii_lowercase();
            assert!(
                seen_labels.insert(label.clone()),
                "preference '{}' renders duplicate short label '{}' for choice '{choice}'",
                key.id,
                choice_short_label(key.id, choice)
            );
        }
    }
}

#[test]
fn require_attestation_exposes_canonical_choices_and_normalizes_aliases() {
    let dir = temp_state("attest-canon");
    let key = find_key("require_attestation").expect("require_attestation key");
    assert_eq!(key.choices, &["off", "on"]);

    for truthy in ["on", "ON", "true", "TRUE", "1", "yes", "enabled", " true "] {
        assert_eq!(validate(key, truthy).unwrap(), json!("on"), "raw={truthy}");
    }
    for falsy in [
        "off", "OFF", "false", "FALSE", "0", "no", "disabled", " false ",
    ] {
        assert_eq!(validate(key, falsy).unwrap(), json!("off"), "raw={falsy}");
    }
    assert_eq!(validate(key, "").unwrap(), json!("off"));
    assert!(validate(key, "maybe").is_err());

    for (stored, want) in [
        (json!("on"), json!("on")),
        (json!("true"), json!("on")),
        (json!("TRUE"), json!("on")),
        (json!(true), json!("on")),
        (json!(1), json!("on")),
        (json!("off"), json!("off")),
        (json!("false"), json!("off")),
        (json!(false), json!("off")),
        (json!(0), json!("off")),
    ] {
        let cfg = json!({"preferences": {"require_attestation": stored}});
        assert_eq!(effective_value(&cfg, key), want);
    }

    let mut cfg = json!({});
    let written = set_pref(&dir, &mut cfg, "require_attestation", "true", false).unwrap();
    assert_eq!(written, json!("on"));
    assert_eq!(cfg["preferences"]["require_attestation"], json!("on"));

    let built = crate::control::config_diff::build_preferences(
        &dir,
        &json!({"preferences": {"require_attestation": true}}),
    );
    let item = built
        .iter()
        .find(|p| p["id"] == "require_attestation")
        .expect("require_attestation in build_preferences");
    assert_eq!(item["choices"], json!(["off", "on"]));
    assert_eq!(item["value"], json!("on"));
    assert_eq!(item["choice_options"].as_array().unwrap().len(), 2);
    fs::remove_dir_all(&dir).ok();
}
