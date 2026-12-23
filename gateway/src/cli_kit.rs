// gateway/src/cli_kit.rs
//! Native Rust `locaility` installer & management CLI (detect, plan, rules,
//! version, update-check, install, update).

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::hardware::{self, GIB};
use crate::kit;
use crate::planner::{self, DEFAULT_CONTEXT};
use crate::rules::{self, DEFAULT_LEVEL, DEFAULT_MAX_ROUNDS, DEFAULT_MAX_SEND_BACKS};
use crate::runtime;
use crate::version;

const USAGE: &str = "locaility: installer and helper commands for LocAIlity.

  locaility detect [--json]                      show detected hardware and profile
  locaility plan [--json] [--profile P] [--context N]
  locaility install [options]                    detect, plan, write config, build Rust, write rules
  locaility update [options]                     update an existing install, keeping saved choices
  locaility version [--json] | --version         repository and installed versions
  locaility update-check [--json] [--force]      daily update check
  locaility rules list | check | install | remove
  locaility harness list | select | sync-models | migrate   local agent harness catalog
  locaility service install | remove | status    run the gateway as a service
  locaility doctor [--json]                      deterministic health checks for this install
  locaility setup [--status|--json] [--reconfigure] [--dry-run] [--mark ID=STATUS]
                                                configure unconfigured features, one at a time
  locaility bench INCUMBENT CHALLENGER --role ROLE [--suite PATH] [--promote] [--json]
                                                hardware challenger benchmark for one role
  locaility review-packet [--base REF] [--out PATH] [--risk]
                                                compact markdown review packet for the cloud pass
  locaility monitor around|events|status       crash forensics: samples and OOM events
  locaility energy [status|history] [--range R] [--json]
                                                power draw, generation, and surplus hints
  locaility release-notes --repo OWNER/REPO --tag TAG [--prev-tag PREV] [--out PATH]
                                                generate changelog markdown for a release";

#[derive(Debug, Deserialize)]
pub(crate) struct PlatformEntry {
    id: String,
    name: String,
    target: Option<String>,
    #[serde(default = "default_fmt")]
    format: String,
    #[serde(default)]
    detect: Vec<String>,
    notes: Option<String>,
}

fn default_fmt() -> String {
    "md".to_string()
}

#[derive(Debug, Deserialize)]
struct PlatformsFile {
    platforms: Vec<PlatformEntry>,
}

pub(crate) fn load_platforms(state_dir: &Path) -> Result<Vec<PlatformEntry>, String> {
    let raw = kit::read_kit_text(
        state_dir,
        "rules/platforms.json",
        kit::EMBEDDED_PLATFORMS_JSON,
    );
    let parsed: PlatformsFile =
        serde_json::from_str(&raw).map_err(|e| format!("bad platforms.json: {e}"))?;
    Ok(parsed.platforms)
}

pub(crate) fn load_config_json(state_dir: &Path) -> Value {
    let p = state_dir.join("config.json");
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Value| v.is_object())
        .unwrap_or_else(|| json!({}))
}

pub(crate) fn saved_rules_choice(state_dir: &Path) -> (&'static str, usize, usize) {
    let cfg = load_config_json(state_dir);
    let rules_obj = cfg.get("rules").and_then(Value::as_object);
    let level = rules_obj
        .and_then(|r| r.get("iteration_level"))
        .and_then(Value::as_str)
        .and_then(|s| rules::normalize_level(s).ok())
        .unwrap_or(DEFAULT_LEVEL);
    let rounds = rules_obj
        .and_then(|r| r.get("max_rounds"))
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .filter(|&n| n >= 1)
        .unwrap_or(DEFAULT_MAX_ROUNDS);
    // 0 is a valid choice (disables cloud-to-local send-backs); only a
    // missing or malformed value falls back to the default.
    let send_backs = rules_obj
        .and_then(|r| r.get("max_send_backs"))
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_SEND_BACKS);
    (level, rounds, send_backs)
}

fn is_detected(p: &PlatformEntry) -> bool {
    p.detect.is_empty() || p.detect.iter().any(|d| runtime::expand_home(d).exists())
}

pub(crate) fn select_platforms(
    all_plats: Vec<PlatformEntry>,
    ids: &[String],
    all: bool,
) -> Result<Vec<PlatformEntry>, String> {
    if !ids.is_empty() {
        for id in ids {
            if !all_plats.iter().any(|p| &p.id == id) {
                return Err(format!(
                    "unknown platform '{id}' (see: locaility rules list)"
                ));
            }
        }
        return Ok(all_plats
            .into_iter()
            .filter(|p| ids.contains(&p.id))
            .collect());
    }
    if all {
        return Ok(all_plats);
    }
    Ok(all_plats.into_iter().filter(is_detected).collect())
}

fn rule_target(p: &PlatformEntry, project: Option<&Path>) -> Option<(PathBuf, String)> {
    if let Some(proj) = project {
        let (path, fmt) = if p.id == "cursor" {
            (
                proj.join(".cursor").join("rules").join("local-first.mdc"),
                "mdc",
            )
        } else {
            (proj.join("AGENTS.md"), "md")
        };
        return Some((path, fmt.to_string()));
    }
    let t = p.target.as_deref()?;
    Some((runtime::expand_home(t), p.format.clone()))
}

pub(crate) fn render_rules_for(
    state_dir: &Path,
    level: &str,
    max_rounds: usize,
    max_send_backs: usize,
) -> Result<String, String> {
    let tpl = kit::read_kit_text(state_dir, "rules/local-first.md", kit::EMBEDDED_RULES_MD);
    rules::render_level(&tpl, level, max_rounds, max_send_backs)
}

/// Doctor's rule_drift check: compare the rendered rules against every
/// detected platform's rule target file (dry run, nothing is written).
/// Returns (checked, stale platform ids).
pub(crate) fn drift_check(state_dir: &Path) -> Result<(usize, Vec<String>), String> {
    let plats = load_platforms(state_dir)?;
    let (level, rounds, send_backs) = saved_rules_choice(state_dir);
    let text = render_rules_for(state_dir, level, rounds, send_backs)?;
    let mut checked = 0;
    let mut stale = Vec::new();
    for p in plats.iter().filter(|p| is_detected(p)) {
        let Some((target, fmt)) = rule_target(p, None) else {
            continue;
        };
        checked += 1;
        let action = rules::write_target(&target, &text, &fmt, true)
            .map(|res| res.action)
            .unwrap_or_else(|_| "error".to_string());
        if action != "unchanged" {
            stale.push(p.id.clone());
        }
    }
    Ok((checked, stale))
}

pub(crate) fn take_opt_val(
    argv: &[String],
    i: &mut usize,
    inline: Option<&str>,
    flag: &str,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    *i += 1;
    argv.get(*i)
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value"))
}

fn cmd_detect(argv: &[String]) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let info = match hardware::detect_info() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).unwrap_or_default()
        );
        return 0;
    }
    println!(
        "os: {} {}   cpu: {} ({} threads)",
        info.os, info.arch, info.cpu, info.cpu_count
    );
    println!(
        "ram: {:.1} GiB   disk free for models: {:.1} GiB",
        info.ram_total_bytes as f64 / GIB as f64,
        info.disk_free_bytes as f64 / GIB as f64
    );
    for g in &info.gpus {
        println!(
            "gpu {}: {} {}, {:.1} GiB{}",
            g.index,
            g.vendor,
            g.name,
            g.vram_total_mib as f64 / 1024.0,
            if g.unified == Some(true) {
                " (unified)"
            } else {
                ""
            }
        );
    }
    if info.gpus.is_empty() {
        println!("gpu: none detected");
    }
    println!("profile: {}", info.profile);
    for r in &info.reasons {
        println!("  - {r}");
    }
    0
}

fn cmd_plan(argv: &[String]) -> i32 {
    let mut profile: Option<String> = None;
    let mut context = DEFAULT_CONTEXT;
    let mut as_json = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--json" => as_json = true,
            "--profile" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => profile = Some(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--context" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse().map_err(|_| "bad --context".into()))
            {
                Ok(n) => context = n,
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("locaility: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }
    let info = match hardware::detect_info() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let effective = profile.unwrap_or_else(|| info.profile.clone());
    let options = planner::plan_layouts(&info, Some(&effective), context);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&options).unwrap_or_default()
        );
    } else {
        println!("profile: {effective}\n");
        print!("{}", planner::format_options(&options));
    }
    0
}

fn cmd_rules(argv: &[String], state_dir: &Path) -> i32 {
    let Some(action) = argv.first().map(String::as_str) else {
        eprintln!("locaility rules: expected list | check | install | remove");
        return 2;
    };
    let mut platforms = Vec::new();
    let mut all = false;
    let mut project: Option<PathBuf> = None;
    let mut level_arg: Option<&'static str> = None;
    let mut rounds_arg: Option<usize> = None;
    let mut send_backs_arg: Option<usize> = None;
    let mut as_json = false;
    let mut dry_run = false;

    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--platform" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => platforms.push(v),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility: {e}");
                    return 2;
                }
            },
            "--iteration-level" => {
                let res =
                    take_opt_val(argv, &mut i, inline, k).and_then(|v| rules::normalize_level(&v));
                match res {
                    Ok(l) => level_arg = Some(l),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--max-rounds" => {
                let res = take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                    v.parse::<usize>()
                        .ok()
                        .filter(|&n| n >= 1)
                        .ok_or_else(|| format!("--max-rounds must be a positive integer, got {v}"))
                });
                match res {
                    Ok(n) => rounds_arg = Some(n),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--max-send-backs" => {
                let res = take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                    v.parse::<usize>()
                        .map_err(|_| format!("--max-send-backs must be >= 0, got {v}"))
                });
                match res {
                    Ok(n) => send_backs_arg = Some(n),
                    Err(e) => {
                        eprintln!("locaility: {e}");
                        return 2;
                    }
                }
            }
            "--all" => all = true,
            "--json" => as_json = true,
            "--dry-run" => dry_run = true,
            other => {
                eprintln!("locaility rules: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    let all_plats = match load_platforms(state_dir) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    if action == "list" {
        for p in &all_plats {
            println!(
                "{:<12} {:<9} {:<46} {}",
                p.id,
                if is_detected(p) { "detected" } else { "-" },
                p.target.as_deref().unwrap_or("(project only)"),
                p.name
            );
        }
        return 0;
    }
    let selected = match select_platforms(all_plats, &platforms, all) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };
    let (saved_level, saved_rounds, saved_send_backs) = saved_rules_choice(state_dir);
    let level = level_arg.unwrap_or(saved_level);
    let rounds = rounds_arg.unwrap_or(saved_rounds);
    let send_backs = send_backs_arg.unwrap_or(saved_send_backs);
    let text = match render_rules_for(state_dir, level, rounds, send_backs) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("locaility: {e}");
            return 2;
        }
    };

    match action {
        "check" => {
            let mut entries = Vec::new();
            let mut stale = Vec::new();
            for p in &selected {
                let Some((target, fmt)) = rule_target(p, project.as_deref()) else {
                    let note = p.notes.as_deref().unwrap_or("no global file");
                    entries.push(
                        json!({"id": p.id, "target": Value::Null, "status": "skip", "notes": note}),
                    );
                    if !as_json {
                        println!("  skip    {:<12} {note}", p.id);
                    }
                    continue;
                };
                let (status, err_msg) = match rules::write_target(&target, &text, &fmt, true) {
                    Ok(res) => match res.action.as_str() {
                        "unchanged" => ("ok", None),
                        "create" => ("missing", None),
                        "update" => ("stale", None),
                        _ => ("stale", None),
                    },
                    Err(e) => ("error", Some(e)),
                };
                let mut entry =
                    json!({"id": p.id, "target": target.display().to_string(), "status": status});
                if let Some(e) = &err_msg {
                    entry["error"] = Value::String(e.clone());
                }
                if status != "ok" {
                    stale.push(entry.clone());
                }
                entries.push(entry);
                if !as_json {
                    let extra = err_msg.map(|e| format!(" ({e})")).unwrap_or_default();
                    println!("  {status:<7} {:<12} {}{extra}", p.id, target.display());
                }
                if project.is_some() && p.id != "cursor" {
                    break;
                }
            }
            let ok = stale.is_empty();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": ok, "level": level, "max_rounds": rounds, "max_send_backs": send_backs,
                        "stale": stale, "results": entries
                    }))
                    .unwrap_or_default()
                );
            } else if ok {
                let checked = entries.iter().filter(|e| e["status"] != "skip").count();
                println!(
                    "all {checked} rule file(s) up to date (level: {level}, max_rounds: {rounds}, max_send_backs: {send_backs})"
                );
            } else {
                println!(
                    "{} rule file(s) need updating; run: locaility rules install",
                    stale.len()
                );
            }
            if ok {
                0
            } else {
                1
            }
        }
        "install" => {
            write_rules_list(&selected, &text, project.as_deref(), dry_run);
            if dry_run {
                println!("(dry run: nothing was written)");
            }
            0
        }
        "remove" => {
            for p in &selected {
                let Some((target, _)) = rule_target(p, project.as_deref()) else {
                    continue;
                };
                if !target.exists() {
                    continue;
                }
                match rules::remove_target(&target, dry_run) {
                    Ok(res) => {
                        let verb = if dry_run && res.action != "unchanged" {
                            format!("would {}", res.action)
                        } else {
                            res.action
                        };
                        println!("  {verb:<9} {:<12} {}", p.id, target.display());
                    }
                    Err(e) => eprintln!("  ERROR {:<12} {}: {e}", p.id, target.display()),
                }
            }
            if dry_run {
                println!("(dry run: nothing was written)");
            }
            0
        }
        other => {
            eprintln!("locaility rules: unknown action {other}");
            2
        }
    }
}

pub(crate) fn write_rules_list(
    plats: &[PlatformEntry],
    text: &str,
    project: Option<&Path>,
    dry_run: bool,
) {
    for p in plats {
        let Some((target, fmt)) = rule_target(p, project) else {
            println!(
                "  skip  {:<12} {}",
                p.id,
                p.notes.as_deref().unwrap_or("no global file")
            );
            continue;
        };
        match rules::write_target(&target, text, &fmt, dry_run) {
            Ok(res) => {
                let verb = if dry_run && res.action != "unchanged" {
                    format!("would {}", res.action)
                } else {
                    res.action
                };
                let bak = res
                    .backup
                    .map(|b| format!("  backup: {b}"))
                    .unwrap_or_default();
                println!("  {verb:<9} {:<12} {}{bak}", p.id, res.path);
                if p.id == "aider" {
                    if let Some(t) = p.target.as_deref() {
                        println!("            add to ~/.aider.conf.yml:  read: [{t}]");
                    }
                }
                if project.is_some() && p.id != "cursor" {
                    break;
                }
            }
            Err(e) => eprintln!("  ERROR {:<12} {}: {e}", p.id, target.display()),
        }
    }
}

pub fn run(argv: Vec<String>, state_dir: PathBuf) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    match argv[0].as_str() {
        "--version" | "version" => {
            if argv.iter().any(|a| a == "--json") {
                println!(
                    "{}",
                    json!({"kit": version::kit_version(&state_dir), "installed": version::installed_version(&state_dir)})
                );
            } else {
                println!("{}", version::version_text(&state_dir));
            }
            0
        }
        "update-check" => {
            let force = argv.iter().any(|a| a == "--force");
            let as_json = argv.iter().any(|a| a == "--json");
            let res = version::update_check(&state_dir, None, force);
            if as_json {
                println!("{res}");
            } else if let Some(m) = res.get("message").and_then(Value::as_str) {
                println!("{m}");
            }
            0
        }
        "detect" => cmd_detect(&argv[1..]),
        "plan" => cmd_plan(&argv[1..]),
        "rules" => cmd_rules(&argv[1..], &state_dir),
        "harness" => crate::harness::cmd_harness(&argv[1..], &state_dir),
        "install" => crate::cli_install::cmd_install(&argv[1..], &state_dir, false),
        "update" => crate::cli_install::cmd_install(&argv[1..], &state_dir, true),
        "service" => crate::service::cmd_service(&argv[1..], &state_dir),
        "doctor" => crate::doctor::run(&argv[1..], &state_dir),
        "setup" => crate::setup::cmd_setup(&argv[1..], &state_dir),
        "bench" => crate::bench::cmd_bench(argv[1..].to_vec(), state_dir.clone()),
        "review-packet" => crate::cli_review::cmd_review_packet(&argv[1..], &state_dir),
        "monitor" => crate::monitor::cmd_monitor(&argv[1..], &state_dir),
        "energy" => crate::energy::cmd_energy(&argv[1..], &state_dir),
        "release-notes" => crate::release_notes::cmd_release_notes(&argv[1..]),
        other => {
            eprintln!("locaility: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}
