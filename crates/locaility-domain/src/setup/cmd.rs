// crates/locaility-domain/src/setup/cmd.rs
//! The `locaility setup` command: report (--status/--json), record
//! (--mark ID=STATUS), or walk through the unconfigured features.

use std::path::Path;

use serde_json::Value;

use super::{inspect, mark_status, options, run_progressive, ProgressiveOpts, MARK_STATUSES};
use crate::cli_kit::load_config_json;
use crate::kit;
use crate::version;

const USAGE: &str = "usage: locaility setup [options]

  --status | --json     report {version, items, unconfigured_count, reconfigure, pending_options}
  --pending-options     print unseen config options as a structured JSON prompt payload
  --set ID=VALUE        set a schema option in config.json and mark it seen; repeatable
  --ack-options         mark all current schema options as seen without changing config.json
  --reconfigure         walk through every feature again, including configured ones
  --dry-run             show what would happen; write nothing
  --mark ID=STATUS      record a status (configured or skipped); repeatable
  -h | --help | help    show this help

Features, in priority order: idle_timeout, secret_guard, cloud_send_backs,
service, harness, harness_migrate, models_cleanup, energy_ups.
Never installs services or third-party binaries without asking.";

fn report_json(state_dir: &Path, cfg: &Value, reconfigure: bool) -> Value {
    let items = inspect(state_dir, cfg);
    let unconfigured_count = items
        .iter()
        .filter(|it| it.status == "unconfigured")
        .count();
    let pending = options::build_prompt_payload(&options::unseen_options(state_dir, cfg));
    serde_json::json!({
        "version": version::kit_version(state_dir),
        "items": items,
        "unconfigured_count": unconfigured_count,
        "reconfigure": reconfigure,
        "pending_options": pending,
    })
}

fn feature_id_for_option(opt_id: &str) -> Option<&'static str> {
    match opt_id {
        "idle_timeout_s" => Some("idle_timeout"),
        "secret_guard" => Some("secret_guard"),
        "max_send_backs" => Some("cloud_send_backs"),
        "prune_unused" => Some("models_cleanup"),
        "ups_enabled" => Some("energy_ups"),
        _ => None,
    }
}

pub fn cmd_setup(argv: &[String], state_dir: &Path) -> i32 {
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{USAGE}");
        return 0;
    }
    let mut reconfigure = false;
    let mut dry_run = false;
    let mut pending_options = false;
    let mut ack_options = false;
    let mut marks: Vec<String> = Vec::new();
    let mut sets: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--reconfigure" => reconfigure = true,
            "--dry-run" => dry_run = true,
            "--pending-options" => pending_options = true,
            "--ack-options" => ack_options = true,
            "--mark" => {
                let res = match inline {
                    Some(v) => Ok(v.to_string()),
                    None => {
                        i += 1;
                        argv.get(i)
                            .cloned()
                            .ok_or_else(|| "--mark needs a value".to_string())
                    }
                };
                match res {
                    Ok(v) => marks.push(v),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--set" => {
                let res = match inline {
                    Some(v) => Ok(v.to_string()),
                    None => {
                        i += 1;
                        argv.get(i)
                            .cloned()
                            .ok_or_else(|| "--set needs a value (ID=VALUE)".to_string())
                    }
                };
                match res {
                    Ok(v) => sets.push(v),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--status" | "--json" => {}
            other => {
                eprintln!("locaility: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    let as_json = argv
        .iter()
        .any(|a| matches!(a.as_str(), "--status" | "--json"));
    let mut cfg = load_config_json(state_dir);

    if pending_options {
        let payload = options::build_prompt_payload(&options::unseen_options(state_dir, &cfg));
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
        return 0;
    }

    if !sets.is_empty() {
        let mut applied_labels = Vec::new();
        for s in &sets {
            let Some((id, val)) = s.split_once('=') else {
                eprintln!("locaility: --set expects ID=VALUE, got '{s}'");
                return 2;
            };
            let written = match options::apply_option_setting(&mut cfg, id, val) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            };
            if let Some(fid) = feature_id_for_option(id) {
                let _ = mark_status(&mut cfg, fid, "configured");
            }
            if !dry_run {
                if let Err(e) = options::mark_option_seen(state_dir, &cfg, id) {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            }
            applied_labels.push(format!("{id}={written}"));
        }
        if !dry_run {
            let _ = version::backup_config(state_dir);
            if let Err(e) = kit::atomic_write(
                &state_dir.join("config.json"),
                serde_json::to_string_pretty(&cfg)
                    .unwrap_or_default()
                    .as_bytes(),
                None,
            ) {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
        println!("set: {}", applied_labels.join(", "));
        if dry_run {
            println!("(dry run: nothing was written)");
        }
        return 0;
    }

    if ack_options {
        if !dry_run {
            if let Err(e) = options::mark_all_seen(state_dir, &cfg) {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
        println!(
            "acknowledged {} schema option(s){}",
            options::SCHEMA_OPTIONS.len(),
            if dry_run { " (dry run)" } else { "" }
        );
        return 0;
    }

    if !marks.is_empty() {
        for m in &marks {
            let Some((id, status)) = m.split_once('=') else {
                eprintln!("locaility: --mark expects ID=STATUS, got '{m}'");
                return 2;
            };
            if !MARK_STATUSES.contains(&status) {
                eprintln!(
                    "locaility: invalid status '{status}' (valid: {})",
                    MARK_STATUSES.join(", ")
                );
                return 2;
            }
            if let Err(e) = mark_status(&mut cfg, id, status) {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
        if !dry_run {
            let _ = version::backup_config(state_dir);
            if let Err(e) = kit::atomic_write(
                &state_dir.join("config.json"),
                serde_json::to_string_pretty(&cfg)
                    .unwrap_or_default()
                    .as_bytes(),
                None,
            ) {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
        println!("marked: {}", marks.join(", "));
        if dry_run {
            println!("(dry run: nothing was written)");
        }
        return 0;
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report_json(state_dir, &cfg, reconfigure))
                .unwrap_or_default()
        );
        return 0;
    }

    let original_cfg = cfg.clone();
    let profile = cfg
        .get("profile")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let opts = ProgressiveOpts {
        yes: false,
        dry_run,
        reconfigure,
        harness_arg: None,
        install_harness: false,
        install_prereqs: false,
    };
    if let Err(e) = run_progressive(state_dir, &mut cfg, &profile, &opts) {
        eprintln!("locaility: {e}");
        return 2;
    }
    if !dry_run && cfg != original_cfg {
        let _ = version::backup_config(state_dir);
        if let Err(e) = kit::atomic_write(
            &state_dir.join("config.json"),
            serde_json::to_string_pretty(&cfg)
                .unwrap_or_default()
                .as_bytes(),
            None,
        ) {
            eprintln!("locaility: {e}");
            return 2;
        }
    }
    0
}
