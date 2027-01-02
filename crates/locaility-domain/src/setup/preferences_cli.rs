// crates/locaility-domain/src/setup/preferences_cli.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Interactive prompts and the locaility configure command for preferences.

use std::io::{self, IsTerminal, Write};
use std::path::Path;

use serde_json::{json, Value};

use super::preferences::*;
use crate::cli_kit::load_config_json;

fn print_status(state_dir: &Path, cfg: &Value, platform: Option<&str>) {
    let a = load_answers(state_dir);
    println!("LocAIlity preferences (config.json \"preferences\"):");
    for k in PREF_KEYS.iter().filter(|k| applies(k, platform)) {
        let v = effective_value(cfg, k);
        let vs = v
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| v.to_string());
        println!("  {:<26} {:<14} {}", k.id, vs, key_status(&a, k.id));
    }
}

// ---------- interactive ----------

fn read_line() -> Option<String> {
    let mut line = String::new();
    match io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_string()),
    }
}

fn prompt(text: &str) -> Option<String> {
    print!("{text}");
    let _ = io::stdout().flush();
    read_line()
}

/// Walk the user through every unanswered applicable key. Option 1 is always
/// "Keep defaults". Returns Ok(()).
pub fn interactive_prompt(
    state_dir: &Path,
    cfg: &mut Value,
    platform: Option<&str>,
    dry_run: bool,
) -> Result<(), String> {
    let pending = pending_keys(state_dir, platform);
    if pending.is_empty() {
        return Ok(());
    }
    println!("\n== Settings you have not chosen yet");
    println!(
        "{} setting(s) have never been answered. Pick 1 to keep the defaults.",
        pending.len()
    );
    println!("  1) Keep defaults for all of these settings");
    println!("  2) Review them one at a time");
    let top = prompt("  choice [1]: ");
    match top.as_deref() {
        None => {
            apply_defaults_noninteractive(state_dir, cfg, dry_run)?;
            return Ok(());
        }
        Some("2") | Some("review") => {}
        Some(_) => {
            let kept = keep_defaults(state_dir, cfg, platform, dry_run)?;
            println!("  kept defaults for {} setting(s)", kept.len());
            return Ok(());
        }
    }
    for key in &pending {
        println!();
        println!("{}", question_text(key));
        println!("  {}", key.description);
        println!("  1) Keep default ({})", key.default);
        if key.kind == "enum" {
            for (n, c) in key.choices.iter().enumerate() {
                println!("  {}) {}", n + 2, option_text(key, c));
            }
        } else {
            println!("  or type a value");
        }
        let mut decided = false;
        for _ in 0..3 {
            let Some(ans) = prompt("  choice [1]: ") else {
                apply_defaults_noninteractive(state_dir, cfg, dry_run)?;
                return Ok(());
            };
            let keep_this = ans.is_empty()
                || ans.eq_ignore_ascii_case("keep defaults")
                || (key.kind == "enum" && ans == "1");
            if keep_this {
                let v = effective_value(cfg, key);
                let raw = v
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string());
                set_pref(state_dir, cfg, key.id, &raw, dry_run)?;
                println!("  kept {} = {raw}", key.id);
                decided = true;
                break;
            }
            let chosen = if key.kind == "enum" {
                ans.parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(2))
                    .and_then(|i| key.choices.get(i))
                    .map(|c| (*c).to_string())
                    .unwrap_or_else(|| ans.clone())
            } else {
                ans.clone()
            };
            match set_pref(state_dir, cfg, key.id, &chosen, dry_run) {
                Ok(v) => {
                    println!("  set {} = {v}", key.id);
                    decided = true;
                    break;
                }
                Err(e) => println!("  {e}"),
            }
        }
        if !decided {
            println!("  keeping the default for {} (still unanswered)", key.id);
        }
    }
    Ok(())
}

// ---------- install / update hook ----------

/// Called by "locaility install" and "locaility update". The caller writes
/// config.json afterwards, so this only changes cfg in memory and writes
/// setup-state.json.
pub fn after_install(
    state_dir: &Path,
    cfg: &mut Value,
    interactive: bool,
    dry_run: bool,
) -> Result<(), String> {
    if dry_run {
        let n = pending_keys(state_dir, None).len();
        if n > 0 {
            println!("\n== Preferences: {n} setting(s) not answered yet (dry run: unchanged)");
        }
        return Ok(());
    }
    if interactive && io::stdin().is_terminal() {
        interactive_prompt(state_dir, cfg, None, false)?;
    } else {
        let waiting = apply_defaults_noninteractive(state_dir, cfg, false)?;
        if !waiting.is_empty() {
            println!(
                "\n== Preferences: applied defaults for {} unanswered setting(s); \
                 run 'locaility configure' to review them",
                waiting.len()
            );
        }
    }
    Ok(())
}

// ---------- command ----------

const USAGE: &str = "usage: locaility configure [options]

  (no options)          ask about every setting never answered (interactive), or
                        apply defaults and mark them defaulted (non-interactive)
  --show                print every preference with its value and answer status
  --json | --pending    print unanswered settings as a JSON prompt payload (read-only)
  --set KEY=VALUE       set a preference and mark it answered; repeatable
  --keep-defaults       accept current values for unanswered settings and mark them answered
  --defaults            reset every preference to its default and mark it answered
  --platform ID         tailor scope questions to a platform or topology
                        (agents, grokbot, openclaw, letta, hermes; hybrid,
                        antigravity, factory, goose; or codex, claude, grok)
  --non-interactive     never prompt
  --dry-run             show what would happen; write nothing
  -h | --help | help    show this help

Keys: scope_agents (alias: scope_grokbot), scope_projects, cloud_fallback,
model_downloads, model_download_limit_gib, heavy_gpu, quiet_hours,
networked_nodes, updates, usage_log, profile_posture, profile_sync.";

pub fn cmd_configure(argv: &[String], state_dir: &Path) -> i32 {
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{USAGE}");
        return 0;
    }
    let mut show = false;
    let mut as_json = false;
    let mut keep = false;
    let mut defaults = false;
    let mut dry_run = false;
    let mut non_interactive = false;
    let mut platform: Option<String> = None;
    let mut sets: Vec<String> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        let mut take = |name: &str| -> Result<String, String> {
            if let Some(v) = inline {
                return Ok(v.to_string());
            }
            i += 1;
            argv.get(i)
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        let res: Result<(), String> = match k {
            "--show" => {
                show = true;
                Ok(())
            }
            "--json" | "--pending" => {
                as_json = true;
                Ok(())
            }
            "--keep-defaults" => {
                keep = true;
                Ok(())
            }
            "--defaults" => {
                defaults = true;
                Ok(())
            }
            "--dry-run" => {
                dry_run = true;
                Ok(())
            }
            "--non-interactive" => {
                non_interactive = true;
                Ok(())
            }
            "--platform" => take("--platform").map(|v| platform = Some(v)),
            "--set" => take("--set").map(|v| sets.push(v)),
            other => Err(format!("unknown option {other}")),
        };
        if let Err(e) = res {
            eprintln!("locaility: {e}");
            return 2;
        }
        i += 1;
    }
    let platform_norm = match normalize_platform(platform.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let plat = platform_norm.as_deref();
    let mut cfg = load_config_json(state_dir);
    let before = cfg.clone();

    if show {
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&status_json(state_dir, &cfg, plat))
                    .unwrap_or_default()
            );
        } else {
            print_status(state_dir, &cfg, plat);
        }
        return 0;
    }
    if as_json && sets.is_empty() && !keep && !defaults {
        println!(
            "{}",
            serde_json::to_string_pretty(&prompt_payload(state_dir, &cfg, plat))
                .unwrap_or_default()
        );
        return 0;
    }

    let mut acted = false;
    for s in &sets {
        let Some((id, val)) = s.split_once('=') else {
            eprintln!("locaility: --set expects KEY=VALUE, got '{s}'");
            return 2;
        };
        match set_pref(state_dir, &mut cfg, id.trim(), val, dry_run) {
            Ok(v) => println!("set {id} = {v}"),
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
        acted = true;
    }
    if defaults {
        if let Err(e) = reset_defaults(state_dir, &mut cfg, dry_run) {
            eprintln!("locaility: {e}");
            return 2;
        }
        println!("reset every preference to its default");
        acted = true;
    }
    if keep {
        match keep_defaults(state_dir, &mut cfg, plat, dry_run) {
            Ok(k) => println!("kept defaults for {} setting(s)", k.len()),
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
        acted = true;
    }

    if !acted {
        let interactive = !non_interactive && io::stdin().is_terminal();
        if interactive {
            if pending_keys(state_dir, plat).is_empty() {
                println!("All preferences have been answered.");
                print_status(state_dir, &cfg, plat);
                return 0;
            }
            if let Err(e) = interactive_prompt(state_dir, &mut cfg, plat, dry_run) {
                eprintln!("locaility: {e}");
                return 2;
            }
        } else {
            if let Err(e) = apply_defaults_noninteractive(state_dir, &mut cfg, dry_run) {
                eprintln!("locaility: {e}");
                return 2;
            }
            let payload = prompt_payload(state_dir, &cfg, plat);
            if payload["action_required"] == json!(true) {
                println!(
                    "Defaults are in place for settings the user has not answered. \
                     Ask the user next time they are present:"
                );
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                );
            } else {
                println!("All preferences have been answered.");
            }
        }
    }

    if cfg != before {
        if dry_run {
            println!("(dry run: config.json not written)");
        } else if let Err(e) = write_config(state_dir, &cfg) {
            eprintln!("locaility: {e}");
            return 2;
        }
    }
    if dry_run && !acted {
        println!("(dry run)");
    }
    0
}

#[cfg(test)]
#[path = "preferences_tests.rs"]
mod tests;
