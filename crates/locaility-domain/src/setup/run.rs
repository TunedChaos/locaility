// crates/locaility-domain/src/setup/run.rs
//! The progressive setup walk: interactive prompts when a terminal is
//! available, gap reporting otherwise. Never installs services or
//! third-party binaries without asking.

use std::io::IsTerminal;
use std::path::Path;

use serde_json::{json, Value};

use super::{harness_selected, mark_status, ProgressiveOpts, SetupItem};
use crate::cli_install::prompt_line;
use crate::harness;
use crate::service;

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Wire a harness through install_step and mark the setup status. Marks
/// "configured" only when a harness id actually ended up in the config.
fn wire_harness(
    state_dir: &Path,
    cfg: &mut Value,
    profile: &str,
    opts: &ProgressiveOpts<'_>,
    id: Option<&str>,
    yes: bool,
) -> Result<(), String> {
    harness::install_step_with_prereqs(
        state_dir,
        cfg,
        profile,
        id,
        opts.install_harness,
        opts.install_prereqs,
        yes,
        opts.dry_run,
    )?;
    if harness_selected(cfg).is_some() {
        mark_status(cfg, "harness", "configured")?;
    }
    Ok(())
}

/// Configure unconfigured (or, with `reconfigure`, every) feature. Marks each
/// feature it configures in `cfg` so the installer's later config write
/// persists the statuses. Under `--yes`, `--dry-run`, or without a terminal it
/// never prompts and never installs services or third-party binaries.
pub fn run_progressive(
    state_dir: &Path,
    cfg: &mut Value,
    profile: &str,
    opts: &ProgressiveOpts<'_>,
) -> Result<(), String> {
    if let Some(id) = opts.harness_arg {
        wire_harness(state_dir, cfg, profile, opts, Some(id), opts.yes)?;
    }

    if !opts.yes && !opts.dry_run && std::io::stdin().is_terminal() {
        println!(
            "\n== {}",
            if opts.reconfigure {
                "Reconfigure features"
            } else {
                "Unconfigured features available"
            }
        );
        for item in super::inspect(state_dir, cfg) {
            if opts.reconfigure || item.status == "unconfigured" {
                configure_interactive(state_dir, cfg, profile, opts, &item)?;
            }
        }
        return Ok(());
    }

    // Non-interactive: under --yes, wire an already installed harness only
    // (install_step never installs under --yes), keeping `install --yes`
    // parity with the pre-setup installer. Then report the remaining gaps.
    if opts.yes
        && opts.harness_arg.is_none()
        && super::inspect(state_dir, cfg)
            .iter()
            .any(|it| it.id == "harness" && it.status == "unconfigured")
    {
        wire_harness(state_dir, cfg, profile, opts, None, true)?;
    }
    let all = super::inspect(state_dir, cfg);
    let remaining: Vec<&SetupItem> = all
        .iter()
        .filter(|it| it.status == "unconfigured")
        .collect();
    if !remaining.is_empty() {
        println!("\n== Unconfigured features");
        for it in remaining {
            println!("  {:<16} {} - {}", it.id, it.label, it.command);
        }
        println!("Run \"locaility setup\" (or \"locaility setup --json\") to configure them.");
    }
    Ok(())
}

fn configure_interactive(
    state_dir: &Path,
    cfg: &mut Value,
    profile: &str,
    opts: &ProgressiveOpts<'_>,
    item: &SetupItem,
) -> Result<(), String> {
    println!("\n-- {} ({})", item.label, item.id);
    println!("   {}", item.summary);
    match item.id {
        "idle_timeout" => {
            let answer = prompt_line(
                "Idle auto-unload timeout in seconds (0=disable, skip)",
                "900",
            );
            match answer.parse::<u64>() {
                Ok(secs) => {
                    let gw = cfg
                        .as_object_mut()
                        .and_then(|o| {
                            o.entry("gateway")
                                .or_insert_with(|| json!({}))
                                .as_object_mut()
                        })
                        .ok_or_else(|| "config gateway section is not an object".to_string())?;
                    gw.insert("idle_timeout_s".into(), json!(secs));
                    mark_status(cfg, "idle_timeout", "configured")?;
                    println!("   set gateway.idle_timeout_s = {secs}");
                }
                Err(_) => {
                    mark_status(cfg, "idle_timeout", "skipped")?;
                    println!("   not a number; skipped");
                }
            }
        }
        "secret_guard" => {
            let answer = prompt_line("Secret guard mode (redact/block/off, skip)", "redact");
            match answer.trim().to_ascii_lowercase().as_str() {
                "" | "skip" => {
                    mark_status(cfg, "secret_guard", "skipped")?;
                    println!("   skipped");
                }
                mode @ ("redact" | "block" | "off") => {
                    let gw = cfg
                        .as_object_mut()
                        .and_then(|o| {
                            o.entry("gateway")
                                .or_insert_with(|| json!({}))
                                .as_object_mut()
                        })
                        .ok_or_else(|| "config gateway section is not an object".to_string())?;
                    gw.insert("secret_guard".into(), json!(mode));
                    mark_status(cfg, "secret_guard", "configured")?;
                    println!("   set gateway.secret_guard = {mode}");
                }
                other => {
                    mark_status(cfg, "secret_guard", "skipped")?;
                    println!("   unknown mode '{other}'; skipped");
                }
            }
        }
        "cloud_send_backs" => {
            if !item.applicable {
                println!("   not applicable in local-only mode; skipped");
                mark_status(cfg, "cloud_send_backs", "skipped")?;
                return Ok(());
            }
            let answer = prompt_line(
                "Max cloud-to-local send-backs per prompt (0=disable, skip)",
                "3",
            );
            match answer.parse::<u64>() {
                Ok(n) => {
                    let rules = cfg
                        .as_object_mut()
                        .and_then(|o| {
                            o.entry("rules")
                                .or_insert_with(|| json!({}))
                                .as_object_mut()
                        })
                        .ok_or_else(|| "config rules section is not an object".to_string())?;
                    rules.insert("max_send_backs".into(), json!(n));
                    mark_status(cfg, "cloud_send_backs", "configured")?;
                    println!("   set rules.max_send_backs = {n}");
                }
                Err(_) => {
                    mark_status(cfg, "cloud_send_backs", "skipped")?;
                    println!("   skipped");
                }
            }
        }
        "service" => {
            if !is_yes(&prompt_line(
                "Install background gateway user service? (y/N/skip)",
                "skip",
            )) {
                mark_status(cfg, "service", "skipped")?;
                println!("   skipped");
                return Ok(());
            }
            let mut argv = vec!["install".to_string()];
            if opts.dry_run {
                argv.push("--dry-run".to_string());
            }
            if service::cmd_service(&argv, state_dir) == 0 && !opts.dry_run {
                mark_status(cfg, "service", "configured")?;
            }
        }
        "harness" => {
            wire_harness(state_dir, cfg, profile, opts, None, false)?;
            if harness_selected(cfg).is_none() {
                mark_status(cfg, "harness", "skipped")?;
            }
        }
        "harness_migrate" => {
            if !item.applicable {
                println!("   not applicable yet; skipped");
                mark_status(cfg, "harness_migrate", "skipped")?;
                return Ok(());
            }
            let answer = prompt_line(
                "Migrate rules/skills/MCP/agents into the harness? (y/N/skip)",
                "skip",
            );
            if !is_yes(&answer) {
                mark_status(cfg, "harness_migrate", "skipped")?;
                println!("   skipped");
                return Ok(());
            }
            let target = harness_selected(cfg).unwrap_or_default().to_string();
            let entries = harness::load_harnesses(state_dir)?;
            let mut argv = vec!["--to".to_string(), target];
            argv.push(if opts.dry_run {
                "--dry-run".to_string()
            } else {
                "--yes".to_string()
            });
            if harness::cmd_migrate(&argv, &entries, state_dir) == 0 && !opts.dry_run {
                mark_status(cfg, "harness_migrate", "configured")?;
            }
        }
        "models_cleanup" => {
            let answer = prompt_line(
                "Enable unused-model pruning recommendations? (true/false, skip)",
                "true",
            );
            if answer.trim().eq_ignore_ascii_case("skip") {
                mark_status(cfg, "models_cleanup", "skipped")?;
                println!("   skipped");
                return Ok(());
            }
            match super::options::apply_option_setting(cfg, "prune_unused", &answer) {
                Ok(v) => {
                    mark_status(cfg, "models_cleanup", "configured")?;
                    if !opts.dry_run {
                        let _ = super::options::mark_option_seen(state_dir, cfg, "prune_unused");
                    }
                    println!("   set models_cleanup.prune_unused = {v}");
                }
                Err(e) => {
                    mark_status(cfg, "models_cleanup", "skipped")?;
                    println!("   {e}; skipped");
                }
            }
        }
        "energy_ups" => {
            let answer = prompt_line(
                "Enable UPS wall-power telemetry and on-battery model unload? (true/false, skip)",
                "false",
            );
            if answer.trim().eq_ignore_ascii_case("skip") {
                mark_status(cfg, "energy_ups", "skipped")?;
                println!("   skipped");
                return Ok(());
            }
            match super::options::apply_option_setting(cfg, "ups_enabled", &answer) {
                Ok(v) => {
                    mark_status(cfg, "energy_ups", "configured")?;
                    if !opts.dry_run {
                        let _ = super::options::mark_option_seen(state_dir, cfg, "ups_enabled");
                    }
                    println!("   set energy.ups.enabled = {v}");
                }
                Err(e) => {
                    mark_status(cfg, "energy_ups", "skipped")?;
                    println!("   {e}; skipped");
                }
            }
        }
        _ => {}
    }
    Ok(())
}
