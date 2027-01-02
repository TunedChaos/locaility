// crates/locaility-domain/src/profiles/cli.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native CLI for per-model parameter profiles (`locaility profile ...`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::cli_kit::take_opt_val;
use crate::clock;
use crate::config::Config;
use crate::kit;

use super::calibrate;
use super::catalog::Catalog;
use super::resolve::resolve_for_config;
use super::{ProfilePolicy, ProfilePosture};

pub const USAGE: &str =
    "locaility profile: inspect, override, sync, calibrate, and contribute model profiles.

  locaility profile list [--kind local|cloud|all] [--posture eco|balanced|quality] [--json]
  locaility profile show MODEL [--task TASK] [--posture P] [--json]
  locaility profile set MODEL [--policy fill_missing|clamp|enforce]
                              [--max-tokens N] [--temperature F] [--top-p F]
                              [--reasoning-effort E] [--max-rounds N]
                              [--task TASK] [--input-usd F] [--output-usd F]
  locaility profile unset MODEL [--task TASK]
  locaility profile calibrate [MODEL] [--apply] [--dry-run] [--json]
  locaility profile sync [--force] [--offline] [--require-attestation] [--json]
  locaility profile contribute MODEL [--family SLUG] [--out PATH] [--dry-run] [--no-pr] [--force] [--json]";

pub fn cmd_profile(argv: Vec<String>, state_dir: PathBuf) -> i32 {
    let Some(sub) = argv.first().map(String::as_str) else {
        println!("{USAGE}");
        return 0;
    };
    match sub {
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            0
        }
        "list" => cmd_list(&argv[1..], &state_dir),
        "show" => cmd_show(&argv[1..], &state_dir),
        "set" => cmd_set(&argv[1..], &state_dir),
        "unset" => cmd_unset(&argv[1..], &state_dir),
        "calibrate" => cmd_calibrate(&argv[1..], &state_dir),
        "sync" => super::sync::cmd_sync(&argv[1..], &state_dir),
        "contribute" => super::contribute::cmd_contribute(&argv[1..], &state_dir),
        other => {
            eprintln!("locaility profile: unknown subcommand '{other}'\n\n{USAGE}");
            2
        }
    }
}

fn load_cfg_or_default(state_dir: &Path) -> Config {
    Config::load(&state_dir.join("config.json")).unwrap_or_default()
}

fn cmd_list(argv: &[String], state_dir: &Path) -> i32 {
    let mut kind_filter = "all".to_string();
    let mut posture_override: Option<ProfilePosture> = None;
    let mut json_out = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--kind" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => kind_filter = v.to_ascii_lowercase(),
                Err(e) => {
                    eprintln!("locaility profile list: {e}");
                    return 2;
                }
            },
            "--posture" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match ProfilePosture::parse(&v) {
                    Some(p) => posture_override = Some(p),
                    None => {
                        eprintln!("locaility profile list: invalid posture '{v}'");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility profile list: {e}");
                    return 2;
                }
            },
            "--json" => json_out = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("locaility profile list: unknown option '{other}'");
                return 2;
            }
        }
        i += 1;
    }

    let cfg = load_cfg_or_default(state_dir);
    let catalog = Catalog::load(Some(state_dir));
    let mut names: BTreeSet<String> = cfg.models.keys().cloned().collect();
    for pat in catalog.entries().keys() {
        names.insert(pat.clone());
    }
    for pat in cfg.model_profiles.keys() {
        names.insert(pat.clone());
    }

    let mut rows = Vec::new();
    for name in names {
        let probe = name.trim_end_matches('*');
        let resolved =
            resolve_for_config(&cfg, Some(state_dir), probe, None, posture_override, None);
        let kind = resolved
            .kind
            .as_deref()
            .unwrap_or(if cfg.models.contains_key(&name) {
                "local"
            } else {
                "cloud"
            });
        if kind_filter != "all" && kind != kind_filter {
            continue;
        }
        rows.push(json!({
            "name": name,
            "configured": cfg.models.contains_key(&name),
            "kind": kind,
            "provider": resolved.provider,
            "posture": resolved.posture.as_str(),
            "policy": resolved.policy.as_str(),
            "thinking_model": resolved.thinking_model,
            "max_tokens": resolved.params.max_tokens,
            "temperature": resolved.params.temperature,
            "reasoning_effort": resolved.params.reasoning_effort,
            "max_rounds": resolved.effective_max_rounds(cfg.gateway.task_fix_round_cap),
            "pricing": resolved.pricing,
            "avoid_tasks": resolved.avoid_tasks,
            "notes": resolved.notes,
        }));
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "profiles": rows })).unwrap_or_default()
        );
        return 0;
    }

    println!(
        "{:<30} {:<6} {:<12} {:>6} {:<8} {:>6}",
        "MODEL / PATTERN", "KIND", "POLICY", "MAXTOK", "EFFORT", "ROUNDS"
    );
    for r in rows {
        let max_tok = r["max_tokens"]
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".to_string());
        let effort = r["reasoning_effort"].as_str().unwrap_or("-");
        println!(
            "{:<30} {:<6} {:<12} {:>6} {:<8} {:>6}",
            r["name"].as_str().unwrap_or(""),
            r["kind"].as_str().unwrap_or(""),
            r["policy"].as_str().unwrap_or(""),
            max_tok,
            effort,
            r["max_rounds"].as_i64().unwrap_or(5),
        );
    }
    0
}

fn cmd_show(argv: &[String], state_dir: &Path) -> i32 {
    let mut model: Option<String> = None;
    let mut task: Option<String> = None;
    let mut posture: Option<ProfilePosture> = None;
    let mut json_out = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--task" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => task = Some(v),
                Err(e) => {
                    eprintln!("locaility profile show: {e}");
                    return 2;
                }
            },
            "--posture" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match ProfilePosture::parse(&v) {
                    Some(p) => posture = Some(p),
                    None => {
                        eprintln!("locaility profile show: invalid posture '{v}'");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility profile show: {e}");
                    return 2;
                }
            },
            "--json" => json_out = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other if other.starts_with('-') => {
                eprintln!("locaility profile show: unknown option '{other}'");
                return 2;
            }
            _ => model = Some(argv[i].clone()),
        }
        i += 1;
    }
    let Some(model) = model else {
        eprintln!("locaility profile show: MODEL is required");
        return 2;
    };

    let cfg = load_cfg_or_default(state_dir);
    let resolved = resolve_for_config(
        &cfg,
        Some(state_dir),
        &model,
        task.as_deref(),
        posture,
        None,
    );
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&resolved).unwrap_or_default()
        );
        return 0;
    }
    println!("model:           {}", resolved.model);
    println!(
        "matched:         {} ({})",
        resolved.matched_pattern.as_deref().unwrap_or("(none)"),
        resolved.match_kind.as_deref().unwrap_or("unmatched")
    );
    println!("posture:         {}", resolved.posture.as_str());
    println!("policy:          {}", resolved.policy.as_str());
    println!("thinking_model:  {}", resolved.thinking_model);
    if let Some(ref t) = resolved.task {
        println!("task:            {t}");
    }
    println!(
        "max_rounds:      {}",
        resolved.effective_max_rounds(cfg.gateway.task_fix_round_cap)
    );
    if let Some(v) = resolved.params.max_tokens {
        println!("max_tokens:      {v}");
    }
    if let Some(v) = resolved.params.temperature {
        println!("temperature:     {v}");
    }
    if let Some(v) = resolved.params.top_p {
        println!("top_p:           {v}");
    }
    if let Some(ref v) = resolved.params.reasoning_effort {
        println!("reasoning_effort: {v}");
    }
    if resolved.pricing.input_usd_per_1m.is_some() || resolved.pricing.output_usd_per_1m.is_some() {
        let (in_r, out_r, cached_r) = resolved.pricing.resolved_rates(
            cfg.gateway.cloud_input_usd_per_1m,
            cfg.gateway.cloud_output_usd_per_1m,
        );
        println!("pricing (1M):    in=${in_r:.4}  out=${out_r:.4}  cached=${cached_r:.4}");
    }
    if !resolved.avoid_tasks.is_empty() {
        println!("avoid_tasks:     {}", resolved.avoid_tasks.join(", "));
    }
    if let Some(ref note) = resolved.notes {
        println!("notes:           {note}");
    }
    if !resolved.sources.is_empty() {
        println!("provenance:");
        for (k, src) in &resolved.sources {
            println!("  {k:<18} <- {src}");
        }
    }
    0
}

fn cmd_set(argv: &[String], state_dir: &Path) -> i32 {
    let mut model: Option<String> = None;
    let mut task: Option<String> = None;
    let mut policy: Option<ProfilePolicy> = None;
    let mut max_tokens: Option<u32> = None;
    let mut temperature: Option<f64> = None;
    let mut top_p: Option<f64> = None;
    let mut effort: Option<String> = None;
    let mut max_rounds: Option<i64> = None;
    let mut in_usd: Option<f64> = None;
    let mut out_usd: Option<f64> = None;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let next_str = |idx: &mut usize| take_opt_val(argv, idx, inline, k);
        match k {
            "--task" => match next_str(&mut i) {
                Ok(v) => task = Some(v),
                Err(e) => return err2(&e),
            },
            "--policy" => match next_str(&mut i) {
                Ok(v) => match ProfilePolicy::parse(&v) {
                    Some(p) => policy = Some(p),
                    None => return err2(&format!("invalid policy '{v}'")),
                },
                Err(e) => return err2(&e),
            },
            "--max-tokens" => match next_str(&mut i).and_then(|v| {
                v.parse::<u32>()
                    .map_err(|_| format!("invalid --max-tokens '{v}'"))
            }) {
                Ok(n) => max_tokens = Some(n),
                Err(e) => return err2(&e),
            },
            "--temperature" => match next_str(&mut i).and_then(|v| {
                v.parse::<f64>()
                    .map_err(|_| format!("invalid --temperature '{v}'"))
            }) {
                Ok(n) => temperature = Some(n),
                Err(e) => return err2(&e),
            },
            "--top-p" => match next_str(&mut i).and_then(|v| {
                v.parse::<f64>()
                    .map_err(|_| format!("invalid --top-p '{v}'"))
            }) {
                Ok(n) => top_p = Some(n),
                Err(e) => return err2(&e),
            },
            "--reasoning-effort" => match next_str(&mut i) {
                Ok(v) => effort = Some(v),
                Err(e) => return err2(&e),
            },
            "--max-rounds" => match next_str(&mut i).and_then(|v| {
                v.parse::<i64>()
                    .map_err(|_| format!("invalid --max-rounds '{v}'"))
            }) {
                Ok(n) if n > 0 => max_rounds = Some(n),
                Ok(_) => return err2("--max-rounds must be >= 1"),
                Err(e) => return err2(&e),
            },
            "--input-usd" => match next_str(&mut i).and_then(|v| {
                v.parse::<f64>()
                    .map_err(|_| format!("invalid --input-usd '{v}'"))
            }) {
                Ok(n) if n >= 0.0 => in_usd = Some(n),
                Ok(_) => return err2("--input-usd must be >= 0"),
                Err(e) => return err2(&e),
            },
            "--output-usd" => match next_str(&mut i).and_then(|v| {
                v.parse::<f64>()
                    .map_err(|_| format!("invalid --output-usd '{v}'"))
            }) {
                Ok(n) if n >= 0.0 => out_usd = Some(n),
                Ok(_) => return err2("--output-usd must be >= 0"),
                Err(e) => return err2(&e),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other if other.starts_with('-') => return err2(&format!("unknown option '{other}'")),
            _ => model = Some(argv[i].clone()),
        }
        i += 1;
    }

    let Some(model) = model else {
        return err2("MODEL is required");
    };
    let mut patch = Map::new();
    if let Some(n) = max_tokens {
        patch.insert("max_tokens".to_string(), json!(n));
    }
    if let Some(f) = temperature {
        patch.insert("temperature".to_string(), json!(f));
    }
    if let Some(f) = top_p {
        patch.insert("top_p".to_string(), json!(f));
    }
    if let Some(ref e) = effort {
        patch.insert("reasoning_effort".to_string(), json!(e));
    }
    if let Some(n) = max_rounds {
        patch.insert("max_rounds".to_string(), json!(n));
    }
    if patch.is_empty() && policy.is_none() && in_usd.is_none() && out_usd.is_none() {
        return err2("specify at least one parameter flag to set");
    }

    match write_user_profile_override(
        state_dir,
        &model,
        task.as_deref(),
        policy,
        &patch,
        in_usd,
        out_usd,
    ) {
        Ok(reloaded) => {
            println!(
                "updated profile override for '{model}' in {}{}",
                state_dir.join("config.json").display(),
                if reloaded { " (gateway reloaded)" } else { "" }
            );
            0
        }
        Err(e) => {
            eprintln!("locaility profile set: {e}");
            1
        }
    }
}

pub fn write_user_profile_override(
    state_dir: &Path,
    model: &str,
    task: Option<&str>,
    policy: Option<ProfilePolicy>,
    param_patch: &Map<String, Value>,
    in_usd: Option<f64>,
    out_usd: Option<f64>,
) -> Result<bool, String> {
    let cfg_path = state_dir.join("config.json");
    let mut doc: Value = if cfg_path.exists() {
        let raw = fs::read_to_string(&cfg_path)
            .map_err(|e| format!("cannot read {}: {e}", cfg_path.display()))?;
        serde_json::from_str(&raw)
            .map_err(|e| format!("invalid JSON in {}: {e}", cfg_path.display()))?
    } else {
        json!({"schema_version": crate::schema::CONFIG_SCHEMA_VERSION})
    };
    let Some(root) = doc.as_object_mut() else {
        return Err("config.json root must be an object".to_string());
    };
    let profiles_obj = root
        .entry("model_profiles".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(profiles_map) = profiles_obj.as_object_mut() else {
        return Err("config.json model_profiles must be an object".to_string());
    };
    let entry = profiles_map
        .entry(model.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(entry_map) = entry.as_object_mut() else {
        return Err(format!(
            "config.json model_profiles.{model} must be an object"
        ));
    };

    if let Some(pol) = policy {
        entry_map.insert("policy".to_string(), json!(pol.as_str()));
    }
    if let Some(task_name) = task {
        let by_task = entry_map
            .entry("by_task".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(tmap) = by_task.as_object_mut() {
            let slot = tmap
                .entry(task_name.to_string())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(smap) = slot.as_object_mut() {
                for (k, v) in param_patch {
                    smap.insert(k.clone(), v.clone());
                }
            }
        }
    } else if !param_patch.is_empty() {
        let defaults = entry_map
            .entry("defaults".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(dmap) = defaults.as_object_mut() {
            for (k, v) in param_patch {
                dmap.insert(k.clone(), v.clone());
            }
        }
    }
    if in_usd.is_some() || out_usd.is_some() {
        let pricing = entry_map
            .entry("pricing".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(pmap) = pricing.as_object_mut() {
            if let Some(v) = in_usd {
                pmap.insert("input_usd_per_1m".to_string(), json!(v));
            }
            if let Some(v) = out_usd {
                pmap.insert("output_usd_per_1m".to_string(), json!(v));
            }
        }
    }

    if cfg_path.exists() {
        let stamp = clock::utc_now_iso().replace([':', '-'], "");
        let _ = kit::backup_file(&cfg_path, Some(&state_dir.join("backups")), &stamp);
    }
    let formatted = serde_json::to_string_pretty(&doc)
        .map_err(|e| format!("serialize config.json: {e}"))?
        + "\n";
    kit::atomic_write(
        &cfg_path,
        formatted.as_bytes(),
        cfg_path.exists().then_some(cfg_path.as_path()),
    )?;
    let cfg = load_cfg_or_default(state_dir);
    Ok(calibrate::reload_gateway_best_effort(&cfg))
}

fn cmd_unset(argv: &[String], state_dir: &Path) -> i32 {
    let mut model: Option<String> = None;
    let mut task: Option<String> = None;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--task" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => task = Some(v),
                Err(e) => return err2(&e),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other if other.starts_with('-') => return err2(&format!("unknown option '{other}'")),
            _ => model = Some(argv[i].clone()),
        }
        i += 1;
    }
    let Some(model) = model else {
        return err2("MODEL is required");
    };
    let cfg_path = state_dir.join("config.json");
    let Ok(raw) = fs::read_to_string(&cfg_path) else {
        eprintln!("locaility profile unset: {} not found", cfg_path.display());
        return 1;
    };
    let Ok(mut doc) = serde_json::from_str::<Value>(&raw) else {
        eprintln!(
            "locaility profile unset: invalid JSON in {}",
            cfg_path.display()
        );
        return 1;
    };
    let removed = if let Some(t) = task.as_deref() {
        doc.pointer_mut(&format!("/model_profiles/{model}/by_task"))
            .and_then(Value::as_object_mut)
            .and_then(|m| m.remove(t))
            .is_some()
    } else {
        let a = doc
            .get_mut("model_profiles")
            .and_then(Value::as_object_mut)
            .and_then(|m| m.remove(&model))
            .is_some();
        let b = doc
            .pointer_mut(&format!("/models/{model}"))
            .and_then(Value::as_object_mut)
            .and_then(|m| m.remove("profile"))
            .is_some();
        a || b
    };
    if !removed {
        println!("no user profile override found for '{model}'");
        return 0;
    }
    let stamp = clock::utc_now_iso().replace([':', '-'], "");
    let _ = kit::backup_file(&cfg_path, Some(&state_dir.join("backups")), &stamp);
    let formatted = serde_json::to_string_pretty(&doc).unwrap_or_default() + "\n";
    if let Err(e) = kit::atomic_write(&cfg_path, formatted.as_bytes(), Some(&cfg_path)) {
        eprintln!("locaility profile unset: {e}");
        return 1;
    }
    let cfg = load_cfg_or_default(state_dir);
    let reloaded = calibrate::reload_gateway_best_effort(&cfg);
    println!(
        "removed profile override for '{model}'{}",
        if reloaded { " (gateway reloaded)" } else { "" }
    );
    0
}

fn cmd_calibrate(argv: &[String], state_dir: &Path) -> i32 {
    let mut target: Option<String> = None;
    let mut apply = false;
    let mut json_out = false;
    for arg in argv {
        match arg.as_str() {
            "--apply" => apply = true,
            "--dry-run" => apply = false,
            "--json" => json_out = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other if other.starts_with('-') => return err2(&format!("unknown option '{other}'")),
            _ => target = Some(arg.clone()),
        }
    }
    let cfg = load_cfg_or_default(state_dir);
    let proposals = calibrate::build_proposals(&cfg, state_dir, target.as_deref());
    let (applied, reloaded) = if apply {
        match calibrate::apply_proposals(state_dir, &cfg, &proposals) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("locaility profile calibrate: {e}");
                return 1;
            }
        }
    } else {
        (0, false)
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&calibrate::proposals_json(&proposals, applied, reloaded))
                .unwrap_or_default()
        );
        return 0;
    }
    if proposals.is_empty() {
        println!(
            "no local models configured in {}",
            state_dir.join("config.json").display()
        );
        return 0;
    }
    for p in &proposals {
        let status = if p.changed {
            if apply {
                "APPLIED"
            } else {
                "PROPOSED"
            }
        } else {
            "OK"
        };
        println!(
            "[{status}] {}  rounds: {} -> {}  policy: {} -> {}  max_tokens: {:?} -> {:?}",
            p.model,
            p.current_max_rounds,
            p.recommended_max_rounds,
            p.current_policy,
            p.recommended_policy,
            p.current_max_tokens,
            p.recommended_max_tokens,
        );
        for line in &p.rationale {
            println!("  - {line}");
        }
    }
    if !apply && proposals.iter().any(|p| p.changed) {
        println!("Dry run only. Re-run with --apply to write overrides to user config.json.");
    } else if reloaded {
        println!("Gateway reloaded with updated profile overrides.");
    }
    0
}

fn err2(msg: &str) -> i32 {
    eprintln!("locaility profile: {msg}");
    2
}
