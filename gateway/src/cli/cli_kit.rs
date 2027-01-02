// gateway/src/cli/cli_kit.rs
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
  locaility install [--bin-only] [options]       detect, plan, write config, link binaries, write rules
  locaility update [options]                     update an existing install, keeping saved choices
  locaility version [--json] [--licenses]        repository and installed versions
  locaility credits [--json|--disclaimer|--third-party]
                                                attributions, active model/harness licenses, and disclaimers
  locaility update-check [--json] [--force]      daily update check
  locaility rules list | check | audit | install | remove
  locaility hook <event>                         native agent lifecycle hook handler (stdin -> stdout JSON)
  locaility hooks install | check | remove       wire native lifecycle hooks into agent platforms
  locaility harness list | select | sync-models | migrate   local agent harness catalog
  locaility secret list | set | delete | backends  OS-keyring-first write-only blind secrets store
  locaility coordinator status | identity | advertise
                                                coordinator identity and opt-in LAN mDNS advertisement
  locaility node list | status | add | edit | remove | rotate-token | update | service
                                                manage and provision distributed worker nodes
  locaility service install | remove | restart | status  run the gateway or node as a service
  locaility doctor [--json]                      deterministic health checks for this install
  locaility db status|backup|compact|reset       inspect, back up, compact, or reset SQLite databases
  locaility setup [--status|--json] [--reconfigure] [--dry-run] [--mark ID=STATUS]
                                                configure unconfigured features, one at a time
  locaility configure [--show|--json] [--set KEY=VALUE] [--keep-defaults]
                                                scope and preference prompts for settings never answered
  locaility bench INCUMBENT CHALLENGER --role ROLE [--suite PATH] [--promote] [--json]
                                                hardware challenger benchmark for one role
  locaility bench ab | cloud | charts | speed | calibrate | challenge | radar | trial | sync-priors
                                                deterministic A/B, multi-provider SSE, SVG/PNG chart, and fleet benchmarks
  locaility bench submit <REPORT_JSON> [--model MODEL] [--dry-run] [--no-pr]
                                                scrub and submit a community benchmark run
  locaility profile list|show|set|unset|calibrate|sync|contribute
                                                inspect, override, calibrate, sync, and contribute model profiles
  locaility review-packet [--base REF] [--out PATH] [--audit auto|always|off] [--no-audit] [--author-model MODEL] [--risk]
                                                compact markdown review packet for the cloud pass
  locaility monitor around|events|status       crash forensics: samples and OOM events
  locaility energy [status|history] [--range R] [--json]
                                                power draw, generation, and surplus hints
  locaility tui [--once] [--interval N] [--tab slots|models|harnesses]
                                                interactive terminal UI (alias: locaility top)
  locaility completions <bash|zsh|fish|powershell>
                                                generate shell completion script
  locaility release-notes --repo OWNER/REPO --tag TAG [--prev-tag PREV] [--out PATH]
                                                generate changelog markdown for a release";

#[derive(Debug, Deserialize)]
pub(crate) struct PlatformEntry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) target: Option<String>,
    #[serde(default)]
    pub(crate) project_target: Option<String>,
    #[serde(default = "default_fmt")]
    pub(crate) format: String,
    #[serde(default)]
    pub(crate) detect: Vec<String>,
    pub(crate) notes: Option<String>,
    #[serde(default)]
    pub(crate) auto_load_dir: bool,
    #[serde(default)]
    pub(crate) worker_capable: bool,
    #[serde(default)]
    pub(crate) truncation_bytes: Option<usize>,
    #[serde(default)]
    pub(crate) default_role: Option<String>,
    #[serde(default)]
    pub(crate) harness_id: Option<String>,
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

pub(crate) fn is_detected(p: &PlatformEntry) -> bool {
    p.detect.is_empty() || p.detect.iter().any(|d| runtime::expand_home(d).exists())
}

/// Resolve a platform's configured rule role (`orchestrator`, `worker`, or `skip`).
pub(crate) fn platform_role(
    p: &PlatformEntry,
    cfg: &Value,
    cli_workers: &[String],
    cli_excludes: &[String],
) -> &'static str {
    if cli_excludes.iter().any(|id| id == &p.id) {
        return "skip";
    }
    if cli_workers.iter().any(|id| id == &p.id) {
        return "worker";
    }
    if let Some(role) = cfg
        .pointer(&format!("/rules/platform_roles/{}", p.id))
        .and_then(Value::as_str)
    {
        return match role.trim().to_ascii_lowercase().as_str() {
            "worker" => "worker",
            "skip" | "exclude" | "none" => "skip",
            _ => "orchestrator",
        };
    }
    if cfg
        .pointer("/rules/exclude_platforms")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().filter_map(Value::as_str).any(|id| id == p.id))
    {
        return "skip";
    }
    if cfg
        .pointer("/rules/worker_platforms")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().filter_map(Value::as_str).any(|id| id == p.id))
    {
        return "worker";
    }
    match p.default_role.as_deref() {
        Some("worker") => "worker",
        Some("skip") => "skip",
        _ => "orchestrator",
    }
}

pub(crate) fn rules_text_for_platform<'a>(
    p: &PlatformEntry,
    orchestrator_text: &'a str,
    cfg: &Value,
    cli_workers: &[String],
    cli_excludes: &[String],
) -> Option<(&'static str, &'a str)> {
    let role = platform_role(p, cfg, cli_workers, cli_excludes);
    match role {
        "skip" => None,
        "worker" => {
            let mode = cfg
                .pointer("/rules/worker_mode")
                .and_then(Value::as_str)
                .unwrap_or("minimal");
            if mode.eq_ignore_ascii_case("skip") || mode.eq_ignore_ascii_case("none") {
                None
            } else {
                Some(("worker", rules::WORKER_RULES_TEXT))
            }
        }
        _ => Some(("orchestrator", orchestrator_text)),
    }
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

pub(crate) fn rule_target(p: &PlatformEntry, project: Option<&Path>) -> Option<(PathBuf, String)> {
    if let Some(proj) = project {
        let rel = p.project_target.as_deref().unwrap_or(if p.id == "cursor" {
            ".cursor/rules/local-first.mdc"
        } else {
            "AGENTS.md"
        });
        let fmt = if rel.ends_with(".mdc") {
            "mdc"
        } else if p.format == "agy-md" && rel.contains(".agents/rules/") {
            "agy-md"
        } else {
            "md"
        };
        return Some((proj.join(rel), fmt.to_string()));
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
    let mut text = rules::render_level(&tpl, level, max_rounds, max_send_backs)?;
    text.push_str(&crate::setup::enforce::rules_preferences_section(state_dir));
    Ok(text)
}

/// Doctor's rule_drift check: compare the rendered rules against every
/// detected platform's rule target file (dry run, nothing is written).
/// Returns (checked, stale platform ids).
pub(crate) fn drift_check(state_dir: &Path) -> Result<(usize, Vec<String>), String> {
    let plats = load_platforms(state_dir)?;
    let cfg = load_config_json(state_dir);
    let (level, rounds, send_backs) = saved_rules_choice(state_dir);
    let text = render_rules_for(state_dir, level, rounds, send_backs)?;
    let mut checked = 0;
    let mut stale = Vec::new();
    for p in plats.iter().filter(|p| is_detected(p)) {
        let Some((target, fmt)) = rule_target(p, None) else {
            continue;
        };
        let Some((_, expected_text)) = rules_text_for_platform(p, &text, &cfg, &[], &[]) else {
            continue;
        };
        checked += 1;
        let action = rules::write_target(&target, expected_text, &fmt, true)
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

fn cmd_plan(argv: &[String], state_dir: &Path) -> i32 {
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
    let reserves = crate::resources::load(state_dir);
    let mut options =
        planner::plan_layouts_with_reserves(&info, Some(&effective), context, &reserves);
    crate::planner_sharded::append_sharded_layout(
        &mut options,
        &info,
        state_dir,
        context,
        &reserves,
    );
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

pub fn run(argv: Vec<String>, state_dir: PathBuf) -> i32 {
    if argv.is_empty() || matches!(argv[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    match argv[0].as_str() {
        "--version" | "version" => {
            if argv.iter().any(|a| a == "--licenses") {
                let mut fwd = Vec::new();
                if argv.iter().any(|a| a == "--json") {
                    fwd.push("--json".to_string());
                }
                return crate::admin_licenses::cmd_credits(&fwd, &state_dir);
            }
            if argv.iter().any(|a| a == "--json") {
                let kit_ver = version::kit_version(&state_dir);
                println!(
                    "{}",
                    json!({
                        "kit": kit_ver,
                        "installed": version::installed_version(&state_dir),
                        "interfaces": crate::schema::interface_versions_json(&kit_ver),
                    })
                );
            } else {
                println!("{}", version::version_text(&state_dir));
            }
            0
        }
        "credits" => crate::admin_licenses::cmd_credits(&argv[1..], &state_dir),
        "update-check" => {
            let force = argv.iter().any(|a| a == "--force");
            let as_json = argv.iter().any(|a| a == "--json");
            let mut res = version::update_check_with_hook(
                &state_dir,
                None,
                force,
                Some(crate::harness::intel_sync::maybe_trigger_weekly_intel_background),
            );
            crate::setup::enforce::annotate_update_check(&state_dir, &mut res);
            if as_json {
                println!("{res}");
            } else if let Some(m) = res.get("message").and_then(Value::as_str) {
                println!("{m}");
            }
            0
        }
        "detect" => cmd_detect(&argv[1..]),
        "plan" => cmd_plan(&argv[1..], &state_dir),
        "rules" => crate::cli_rules::cmd_rules(&argv[1..], &state_dir),
        "hook" => crate::hooks::cmd_hook(&argv[1..], &state_dir),
        "hooks" => crate::hooks::cmd_hooks(&argv[1..], &state_dir),
        "harness" => crate::harness::cmd_harness(&argv[1..], &state_dir),
        "secret" => crate::secrets_store::cli::cmd_secret(&argv[1..], &state_dir),
        "coordinator" => crate::lan::cli::cmd_coordinator(&argv[1..], &state_dir),
        "install" => crate::cli_install::cmd_install(&argv[1..], &state_dir, false),
        "update" => crate::cli_install::cmd_install(&argv[1..], &state_dir, true),
        "node" => crate::cli_node::cmd_node(&argv[1..], &state_dir),
        "service" => crate::service::cmd_service(&argv[1..], &state_dir),
        "doctor" => crate::doctor::run(&argv[1..], &state_dir),
        "db" => crate::cli_db::cmd_db(&argv[1..], &state_dir),
        "configure" => crate::setup::cmd_configure(&argv[1..], &state_dir),
        "setup" => crate::setup::cmd_setup(&argv[1..], &state_dir),
        "bench" => crate::bench::cmd_bench(argv[1..].to_vec(), state_dir.clone()),
        "profile" => crate::profiles::cli::cmd_profile(argv[1..].to_vec(), state_dir.clone()),
        "review-packet" => crate::cli_review::cmd_review_packet(&argv[1..], &state_dir),
        "monitor" => crate::monitor::cmd_monitor(&argv[1..], &state_dir),
        "energy" => crate::energy::cmd_energy(&argv[1..], &state_dir),
        "tui" | "top" => crate::tui::cmd_tui_sync(&argv[1..], &state_dir),
        "completions" => crate::cli_completions::cmd_completions(&argv[1..]),
        "release-notes" => crate::release_notes::cmd_release_notes(&argv[1..]),
        other => {
            eprintln!("locaility: unknown command '{other}'\n{USAGE}");
            2
        }
    }
}
