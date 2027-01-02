// crates/locaility-domain/src/setup/options.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Post-update configuration option discovery.
//!
//! New `config.json` options can appear without an obvious place for a user to
//! notice them. This module keeps a durable record of which options the user has
//! already seen, and turns the unseen ones into a structured prompt payload that
//! either a human or an agent can act on.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::kit;

/// One configuration option that setup can explain, prompt for, and record.
#[derive(Debug, Clone)]
pub struct SchemaOption {
    /// Stable identifier used on the command line, e.g. `idle_timeout_s`.
    pub id: &'static str,
    /// Dotted JSON path inside config.json.
    pub path: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// One of `bool`, `int`, `float`, or `enum`.
    pub kind: &'static str,
    /// Allowed values for `enum` options; empty for the other kinds.
    pub choices: &'static [&'static str],
    pub default_value: &'static str,
    /// Version that introduced the option.
    pub introduced_in: &'static str,
}

/// Options that setup knows how to prompt for. Keep this list sorted by
/// introduction order so post-update prompts read like a changelog.
pub const SCHEMA_OPTIONS: &[SchemaOption] = &[
    SchemaOption {
        id: "idle_timeout_s",
        path: "gateway.idle_timeout_s",
        label: "Idle auto-unload timeout",
        description: "Seconds an idle model slot waits before its weights are \
                      unloaded. Use 0 to keep models loaded forever.",
        kind: "int",
        choices: &[],
        default_value: "900",
        introduced_in: "0.6.0",
    },
    SchemaOption {
        id: "secret_guard",
        path: "gateway.secret_guard",
        label: "Request secret guard",
        description: "How outbound requests treat likely secrets: redact them from \
                      logs, block the request, or leave them alone.",
        kind: "enum",
        choices: &["redact", "block", "off"],
        default_value: "redact",
        introduced_in: "0.6.0",
    },
    SchemaOption {
        id: "max_send_backs",
        path: "rules.max_send_backs",
        label: "Cloud-to-local send-backs",
        description: "How many times a cloud reviewer can send a prompt back to a \
                      local model before the run gives up. Use 0 to disable.",
        kind: "int",
        choices: &[],
        default_value: "3",
        introduced_in: "0.7.0",
    },
    SchemaOption {
        id: "prune_unused",
        path: "models_cleanup.prune_unused",
        label: "Prune unused models",
        description: "Let `llm-find prune` propose removing unused model entries \
                      from config.json while preserving active and sole-provider models.",
        kind: "bool",
        choices: &["true", "false"],
        default_value: "true",
        introduced_in: "0.8.1",
    },
    SchemaOption {
        id: "ups_enabled",
        path: "energy.ups.enabled",
        label: "UPS awareness",
        description: "Read wall-plug wattage from NUT or upower and unload local \
                      models when running on UPS battery power.",
        kind: "bool",
        choices: &["true", "false"],
        default_value: "false",
        introduced_in: "0.8.1",
    },
    SchemaOption {
        id: "persist_queued_prompts",
        path: "queue_store.persist_queued_prompts",
        label: "Persist queued prompts",
        description: "Store queued prompts in a private 0600 SQLite WAL queue.db \
                      (or Valkey) so the dashboard Upcoming panel survives restarts \
                      and surfaces crash-recovered interrupted prompts.",
        kind: "bool",
        choices: &["true", "false"],
        default_value: "true",
        introduced_in: "0.8.2",
    },
    SchemaOption {
        id: "queue_store_backend",
        path: "queue_store.backend",
        label: "Queue store backend",
        description: "Storage backend for queued prompts: local SQLite WAL (default), \
                      an optional external Valkey server, or memory-only.",
        kind: "enum",
        choices: &["sqlite", "valkey", "memory"],
        default_value: "sqlite",
        introduced_in: "0.8.2",
    },
    SchemaOption {
        id: "cost_per_kwh",
        path: "energy.cost_per_kwh",
        label: "Electricity rate per kWh",
        description: "Your utility provider's electricity rate per kWh (for example 0.16) \
                      used to compute wall-power cost and net-of-electricity ROI.",
        kind: "float",
        choices: &[],
        default_value: "0.16",
        introduced_in: "0.11.10",
    },
    SchemaOption {
        id: "router_enabled",
        path: "router.enabled",
        label: "Probabilistic bandit router",
        description: "Enable closed-loop expected-cost Thompson Sampling routing across \
                      installed local models and empirical hardware scorecards.",
        kind: "bool",
        choices: &["true", "false"],
        default_value: "true",
        introduced_in: "0.13.0",
    },
    SchemaOption {
        id: "router_cost_profile",
        path: "router.cost_profile",
        label: "Bandit router cost profile",
        description: "Tradeoff between electricity/cloud savings and latency when the \
                      probabilistic router picks a model: cheapest, balanced, or fastest.",
        kind: "enum",
        choices: &["cheapest", "balanced", "fastest"],
        default_value: "balanced",
        introduced_in: "0.13.0",
    },
    SchemaOption {
        id: "inspect_gguf_templates",
        path: "router.discovery.inspect_gguf_templates",
        label: "Inspect GGUF chat templates",
        description: "Validate GGUF header metadata and embedded chat templates during \
                      discovery and staging to catch broken or unsafe artifacts.",
        kind: "bool",
        choices: &["true", "false"],
        default_value: "true",
        introduced_in: "0.13.0",
    },
    SchemaOption {
        id: "auto_trial",
        path: "preferences.auto_trial",
        label: "Weekly idle sandbox trials",
        description: "Allow weekly intelligence sync during quiet/idle hours to trial \
                      uninstalled harnesses in an isolated temp sandbox ('harnesses') \
                      or both sandbox harnesses and top Pareto model challengers ('all'); \
                      'off' (default) runs zero-download checks only.",
        kind: "enum",
        choices: &["off", "harnesses", "all"],
        default_value: "off",
        introduced_in: "0.32.0",
    },
    SchemaOption {
        id: "subagent_policy",
        path: "preferences.subagent_policy",
        label: "Subagent local-first enforcement",
        description: "How lifecycle hooks handle host subagent spawns: 'deny-incapable' \
                      (default) blocks subagents that cannot reach LocAIlity while allowing \
                      host-UI subagents and requiring capable subagents to use LocAIlity; \
                      'rewrite' auto-upgrades incapable subagents where supported; \
                      'strict-ask' also prompts before host-UI subagents; 'off' disables \
                      subagent-spawn and subagent-stop checks.",
        kind: "enum",
        choices: &["deny-incapable", "rewrite", "strict-ask", "off"],
        default_value: "deny-incapable",
        introduced_in: "0.45.0",
    },
];

/// File that remembers which options the user has already been shown.
pub const STATE_FILE: &str = "setup-state.json";
/// Payload schema tag agents can match on.
pub const PAYLOAD_SCHEMA: &str = "locaility.option_prompts.v1";

fn find_option(id: &str) -> Option<&'static SchemaOption> {
    SCHEMA_OPTIONS.iter().find(|o| o.id == id)
}

fn json_path(pointer: &str) -> String {
    format!("/{}", pointer.replace('.', "/"))
}

fn set_at(cfg: &mut Value, pointer: &str, value: Value) -> Result<(), String> {
    let parts: Vec<&str> = pointer.split('.').collect();
    let mut node = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not an object".to_string())?;
    for part in &parts[..parts.len() - 1] {
        node = node
            .entry((*part).to_string())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| format!("config section '{part}' is not an object"))?;
    }
    node.insert(parts[parts.len() - 1].to_string(), value);
    Ok(())
}

/// Options the user has already been told about. `setup-state.json` is the
/// record of choice; `config.json["setup"]["seen_options"]` is the fallback
/// and is always merged in so nothing is prompted twice.
pub fn load_seen_options(state_dir: &Path, cfg: &Value) -> BTreeSet<String> {
    let mut seen: BTreeSet<String> = cfg
        .pointer("/setup/seen_options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let state_path = state_dir.join(STATE_FILE);
    if let Ok(body) = fs::read_to_string(&state_path) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
            if let Some(arr) = parsed.get("seen_options").and_then(Value::as_array) {
                for v in arr.iter().filter_map(Value::as_str) {
                    seen.insert(v.to_string());
                }
            }
        }
    }
    seen
}

/// Write the seen list to `<state_dir>/setup-state.json` atomically.
pub fn save_seen_options(state_dir: &Path, seen: &BTreeSet<String>) -> Result<(), String> {
    let path = state_dir.join(STATE_FILE);
    // Keep other sections (such as preference answer tracking) intact.
    let mut state = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    state["version"] = json!(1);
    state["seen_options"] = json!(seen.iter().collect::<Vec<_>>());
    let body = state;
    let body = serde_json::to_string_pretty(&body)
        .map_err(|e| format!("cannot encode {STATE_FILE}: {e}"))?;
    fs::create_dir_all(state_dir).map_err(|e| format!("cannot create state dir: {e}"))?;
    kit::atomic_write(&path, body.as_bytes(), None)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Record a single option id as seen in `<state_dir>/setup-state.json`.
pub fn mark_option_seen(state_dir: &Path, cfg: &Value, id: &str) -> Result<(), String> {
    let mut seen = load_seen_options(state_dir, cfg);
    seen.insert(id.to_string());
    save_seen_options(state_dir, &seen)
}

/// Record every known option as seen. Options that were previously recorded stay
/// recorded, so this is safe to call after a partial run.
pub fn mark_all_seen(state_dir: &Path, cfg: &Value) -> Result<(), String> {
    let mut seen = load_seen_options(state_dir, cfg);
    for opt in SCHEMA_OPTIONS {
        seen.insert(opt.id.to_string());
    }
    save_seen_options(state_dir, &seen)
}

/// Options that are neither recorded as seen nor already spelled out in the
/// config. The second condition matters: a hand-edited config.json should never
/// be nagged about.
pub fn unseen_options(state_dir: &Path, cfg: &Value) -> Vec<&'static SchemaOption> {
    let seen = load_seen_options(state_dir, cfg);
    SCHEMA_OPTIONS
        .iter()
        .filter(|opt| !seen.contains(opt.id))
        .filter(|opt| cfg.pointer(&json_path(opt.path)).is_none())
        .collect()
}

/// Validate `raw_value` against an option's kind and write it into `cfg`.
/// Returns the value that was written so callers can echo it back.
pub fn apply_option_setting(cfg: &mut Value, id: &str, raw_value: &str) -> Result<Value, String> {
    let opt = find_option(id).ok_or_else(|| {
        format!(
            "unknown option '{id}' (valid: {})",
            SCHEMA_OPTIONS
                .iter()
                .map(|o| o.id)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let raw = raw_value.trim();
    let raw = if raw.is_empty() {
        opt.default_value
    } else {
        raw
    };
    let value = match opt.kind {
        "bool" => {
            let lower = raw.to_ascii_lowercase();
            match lower.as_str() {
                "true" | "yes" | "on" | "1" => json!(true),
                "false" | "no" | "off" | "0" => json!(false),
                _ => {
                    return Err(format!(
                        "option '{id}' expects a boolean, got '{raw}' (true or false)"
                    ))
                }
            }
        }
        "int" => {
            let n: i64 = raw
                .parse()
                .map_err(|_| format!("option '{id}' expects a whole number, got '{raw}'"))?;
            if n < 0 {
                return Err(format!("option '{id}' cannot be negative ({n})"));
            }
            json!(n)
        }
        "float" => {
            let n: f64 = raw
                .parse()
                .map_err(|_| format!("option '{id}' expects a decimal number, got '{raw}'"))?;
            if !n.is_finite() || !(0.0..=10.0).contains(&n) {
                return Err(format!(
                    "option '{id}' expects a finite number in 0.0..=10.0, got '{raw}'"
                ));
            }
            json!(n)
        }
        _ => {
            let lower = raw.to_ascii_lowercase();
            let hit = opt
                .choices
                .iter()
                .find(|c| c.eq_ignore_ascii_case(&lower))
                .copied()
                .ok_or_else(|| {
                    format!(
                        "option '{id}' expects one of {}, got '{raw}'",
                        opt.choices.join(", ")
                    )
                })?;
            json!(hit)
        }
    };
    set_at(cfg, opt.path, value.clone())?;
    Ok(value)
}

/// Structured description of the pending prompts. Agents can present `options`
/// verbatim and then act on `set_command` / `ack_command`.
pub fn build_prompt_payload(unseen: &[&'static SchemaOption]) -> Value {
    let options: Vec<Value> = unseen
        .iter()
        .map(|opt| {
            json!({
                "id": opt.id,
                "path": opt.path,
                "label": opt.label,
                "description": opt.description,
                "kind": opt.kind,
                "choices": opt.choices,
                "default": opt.default_value,
                "introduced_in": opt.introduced_in,
                "set_command": format!("locaility setup --set {}=<value>", opt.id),
            })
        })
        .collect();
    json!({
        "schema": PAYLOAD_SCHEMA,
        "action_required": !options.is_empty(),
        "instructions": "Ask the user about each option below, then run its \
                         set_command with the chosen value. Options the user \
                         does not care about can be dismissed in bulk with \
                         'locaility setup --ack-options'.",
        "ack_command": "locaility setup --ack-options",
        "options": options,
    })
}

/// Ask one question through the installer's prompt helper. An empty answer falls
/// back to `default`.
fn ask(prompt: &str, default: &str) -> String {
    let answer = crate::cli_install::prompt_line(prompt, default);
    let trimmed = answer.trim().to_string();
    if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed
    }
}

/// Show options the user has not seen yet, either by walking them through
/// prompts or by printing a payload an agent can relay.
///
/// Non-interactive runs deliberately leave the options unseen so
/// `locaility setup --pending-options --json` keeps reporting them until the
/// user or an agent applies or acknowledges them.
pub fn run_post_update_option_prompts(
    state_dir: &Path,
    cfg: &mut Value,
    interactive: bool,
    dry_run: bool,
) -> Result<Value, String> {
    let unseen = unseen_options(state_dir, cfg);
    let mut payload = build_prompt_payload(&unseen);
    payload["dry_run"] = json!(dry_run);
    if unseen.is_empty() {
        return Ok(payload);
    }

    if !interactive {
        println!("\n== New configuration options");
        println!(
            "{} option(s) arrived without a value in config.json:",
            unseen.len()
        );
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        return Ok(payload);
    }

    let mut applied = Vec::new();
    for opt in &unseen {
        println!();
        println!("{} (new in {})", opt.label, opt.introduced_in);
        println!("  {}", opt.description);
        println!("  config.json: {}", opt.path);
        let answer = ask(
            &format!("  value [{}]", opt.default_value),
            opt.default_value,
        );
        if answer.eq_ignore_ascii_case("skip") {
            println!(
                "  skipped; run 'locaility setup --set {}=<value>' later",
                opt.id
            );
            continue;
        }
        if dry_run {
            println!("  (dry run) would set {} = {answer}", opt.path);
            applied.push(json!({"id": opt.id, "value": answer, "applied": false}));
            continue;
        }
        match apply_option_setting(cfg, opt.id, &answer) {
            Ok(written) => {
                println!("  set {} = {written}", opt.path);
                applied.push(json!({"id": opt.id, "value": written, "applied": true}));
            }
            Err(e) => {
                println!("  not applied: {e}");
                applied.push(json!({"id": opt.id, "value": answer, "applied": false}));
            }
        }
    }

    if !dry_run {
        mark_all_seen(state_dir, cfg)?;
    }
    payload["applied"] = json!(applied);
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_state(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "locaility-options-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn sample_cfg() -> Value {
        json!({
            "gateway": {"secret_guard": "block"},
            "rules": {"max_send_backs": 5}
        })
    }

    #[test]
    fn seen_list_falls_back_to_config() {
        let dir = temp_state("fallback");
        let cfg = json!({"setup": {"seen_options": ["secret_guard"]}});
        let seen = load_seen_options(&dir, &cfg);
        assert!(seen.contains("secret_guard"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = temp_state("roundtrip");
        let mut seen = BTreeSet::new();
        seen.insert("ups_enabled".to_string());
        save_seen_options(&dir, &seen).expect("save");
        let loaded = load_seen_options(&dir, &json!({}));
        assert!(loaded.contains("ups_enabled"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unseen_skips_options_already_set_in_config() {
        let dir = temp_state("unseen");
        let unseen = unseen_options(&dir, &sample_cfg());
        let ids: Vec<&str> = unseen.iter().map(|o| o.id).collect();
        assert!(!ids.contains(&"secret_guard"));
        assert!(!ids.contains(&"max_send_backs"));
        assert!(ids.contains(&"idle_timeout_s"));
        assert!(ids.contains(&"prune_unused"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mark_all_seen_hides_everything() {
        let dir = temp_state("markall");
        let mut cfg = sample_cfg();
        mark_all_seen(&dir, &cfg).expect("mark");
        cfg["setup"] = json!({"seen_options": ["idle_timeout_s"]});
        assert!(unseen_options(&dir, &cfg).is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn apply_writes_nested_paths() {
        let mut cfg = json!({});
        let got = apply_option_setting(&mut cfg, "ups_enabled", "true").expect("apply");
        assert_eq!(got, json!(true));
        assert_eq!(cfg.pointer("/energy/ups/enabled"), Some(&json!(true)));

        let got = apply_option_setting(&mut cfg, "idle_timeout_s", "45").expect("apply");
        assert_eq!(got, json!(45));
        assert_eq!(cfg.pointer("/gateway/idle_timeout_s"), Some(&json!(45)));
    }

    #[test]
    fn apply_canonicalizes_enum_choices() {
        let mut cfg = json!({});
        let got = apply_option_setting(&mut cfg, "secret_guard", "BLOCK").expect("apply");
        assert_eq!(got, json!("block"));
    }

    #[test]
    fn apply_rejects_bad_values() {
        let mut cfg = json!({});
        assert!(apply_option_setting(&mut cfg, "secret_guard", "maybe").is_err());
        assert!(apply_option_setting(&mut cfg, "idle_timeout_s", "soon").is_err());
        assert!(apply_option_setting(&mut cfg, "idle_timeout_s", "-1").is_err());
        assert!(apply_option_setting(&mut cfg, "prune_unused", "perhaps").is_err());
        assert!(apply_option_setting(&mut cfg, "nope", "1").is_err());
    }

    #[test]
    fn empty_answer_uses_the_default() {
        let mut cfg = json!({});
        let got = apply_option_setting(&mut cfg, "max_send_backs", "  ").expect("apply");
        assert_eq!(got, json!(3));
    }

    #[test]
    fn payload_marks_action_required() {
        let dir = temp_state("payload");
        let unseen = unseen_options(&dir, &json!({}));
        let payload = build_prompt_payload(&unseen);
        assert_eq!(payload["schema"], json!(PAYLOAD_SCHEMA));
        assert_eq!(payload["action_required"], json!(true));
        let first = &payload["options"][0];
        assert_eq!(first["id"], json!("idle_timeout_s"));
        assert_eq!(first["default"], json!("900"));
        assert_eq!(
            first["set_command"],
            json!("locaility setup --set idle_timeout_s=<value>")
        );
        assert_eq!(build_prompt_payload(&[])["action_required"], json!(false));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn non_interactive_run_leaves_options_unseen() {
        let dir = temp_state("noninteractive");
        let mut cfg = json!({});
        let payload = run_post_update_option_prompts(&dir, &mut cfg, false, false).expect("run");
        assert_eq!(payload["action_required"], json!(true));
        assert!(!dir.join(STATE_FILE).exists());
        assert_eq!(unseen_options(&dir, &cfg).len(), SCHEMA_OPTIONS.len());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn dry_run_writes_nothing() {
        let dir = temp_state("dryrun");
        let mut cfg = json!({});
        let payload = run_post_update_option_prompts(&dir, &mut cfg, false, true).expect("run");
        assert_eq!(payload["dry_run"], json!(true));
        assert!(!dir.join(STATE_FILE).exists());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn router_v013_setup_options_apply_and_appear_in_prompt_payload() {
        let mut cfg = json!({});
        let enabled = apply_option_setting(&mut cfg, "router_enabled", "false").expect("enabled");
        assert_eq!(enabled, json!(false));
        assert_eq!(cfg.pointer("/router/enabled"), Some(&json!(false)));

        let profile =
            apply_option_setting(&mut cfg, "router_cost_profile", "CHEAPEST").expect("profile");
        assert_eq!(profile, json!("cheapest"));
        assert_eq!(
            cfg.pointer("/router/cost_profile"),
            Some(&json!("cheapest"))
        );

        let gguf = apply_option_setting(&mut cfg, "inspect_gguf_templates", "true").expect("gguf");
        assert_eq!(gguf, json!(true));
        assert_eq!(
            cfg.pointer("/router/discovery/inspect_gguf_templates"),
            Some(&json!(true))
        );
    }

    #[test]
    fn auto_trial_v028_setup_option_and_configure_pref_apply_cleanly() {
        let mut cfg = json!({});
        let val = apply_option_setting(&mut cfg, "auto_trial", "HARNESSES").expect("auto_trial");
        assert_eq!(val, json!("harnesses"));
        assert_eq!(
            cfg.pointer("/preferences/auto_trial"),
            Some(&json!("harnesses"))
        );
        assert!(apply_option_setting(&mut cfg, "auto_trial", "invalid").is_err());

        let pref = crate::setup::preferences::find_key("auto_trial").expect("pref auto_trial");
        assert_eq!(pref.default, "off");
        assert_eq!(
            crate::setup::preferences::validate(pref, "ALL").unwrap(),
            json!("all")
        );
    }

    #[test]
    fn subagent_policy_setup_option_and_configure_pref_apply_cleanly() {
        let mut cfg = json!({});
        let val =
            apply_option_setting(&mut cfg, "subagent_policy", "REWRITE").expect("subagent_policy");
        assert_eq!(val, json!("rewrite"));
        assert_eq!(
            cfg.pointer("/preferences/subagent_policy"),
            Some(&json!("rewrite"))
        );
        assert!(apply_option_setting(&mut cfg, "subagent_policy", "invalid").is_err());

        let pref =
            crate::setup::preferences::find_key("subagent_policy").expect("pref subagent_policy");
        assert_eq!(pref.default, "deny-incapable");
        assert_eq!(
            crate::setup::preferences::validate(pref, "STRICT-ASK").unwrap(),
            json!("strict-ask")
        );
    }
}
