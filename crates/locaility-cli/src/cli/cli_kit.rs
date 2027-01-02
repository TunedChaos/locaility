// crates/locaility-cli/src/cli/cli_kit.rs
//! Native Rust `locaility` installer & management CLI (detect, plan, rules,
//! version, update-check, install, update).

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::hardware::{self, GIB};
use crate::planner::{self, DEFAULT_CONTEXT};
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

pub(crate) use locaility_domain::platforms::{
    drift_check, is_detected, load_config_json, load_platforms, platform_role, render_rules_for,
    rule_target, rules_text_for_platform, saved_rules_choice, select_platforms, take_opt_val,
    PlatformEntry,
};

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
