// gateway/src/harness/cli_ext.rs
//! Extended `locaility harness` CLI subcommands: `recommend`, `compare`,
//! `prereqs`, `run`, `test-drive`, `audit`, `skills`, and `intel`.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::cli_kit::{load_config_json, take_opt_val};
use crate::profiles::model_intel::{load_verified_model_intel, read_model_intel_meta};
use crate::runtime;

use super::cli::confirm;
use super::intel_sync::{
    load_verified_harness_intel, read_harness_intel_meta, sync_weekly_intel_live,
};
use super::portability::{
    audit_project_portability, install_external_skills_from_source, remove_external_skills,
    EXTERNAL_MIT_SKILLS, UPSTREAM_SKILLS_LICENSE, UPSTREAM_SKILLS_REPO,
};
use super::prereqs::{check_prereqs, ensure_prereqs_cli};
use super::recommend::{compare_harnesses, recommend_harness, RecommendReq};
use super::runner::{run_harness, RunHarnessOpts};
use super::test_drive::{run_test_drive, TestDriveOpts};
use super::{find_entry, AutonomyTier, HarnessEntry};

pub(super) fn cmd_recommend(argv: &[String], state_dir: &Path) -> i32 {
    let mut req = RecommendReq::default();
    let mut as_json = false;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--need" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => req.need = Some(v),
                Err(e) => {
                    eprintln!("locaility harness recommend: {e}");
                    return 2;
                }
            },
            "--model" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => req.model_hint = Some(v),
                Err(e) => {
                    eprintln!("locaility harness recommend: {e}");
                    return 2;
                }
            },
            "--autonomy" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => {
                    req.min_autonomy = match v.trim().to_ascii_lowercase().as_str() {
                        "headless" | "unattended" => Some(AutonomyTier::Headless),
                        "bounded" => Some(AutonomyTier::Bounded),
                        "checkpoint" | "checkpoint_gated" => Some(AutonomyTier::CheckpointGated),
                        "step" | "step_gated" => Some(AutonomyTier::StepGated),
                        other => {
                            eprintln!("locaility harness recommend: invalid --autonomy '{other}'");
                            return 2;
                        }
                    };
                }
                Err(e) => {
                    eprintln!("locaility harness recommend: {e}");
                    return 2;
                }
            },
            "--open-source-only" => req.open_source_only = true,
            "--require-hooks" => req.require_full_hooks = true,
            "--low-ram" => {
                req.profile_hint = Some("cpu".to_string());
                req.max_vram_gib = Some(0.0);
            }
            "--json" => as_json = true,
            other => {
                eprintln!("locaility harness recommend: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }

    let cfg = load_config_json(state_dir);
    let rep = recommend_harness(state_dir, &cfg, &req);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
        return 0;
    }
    println!("== Harness Recommendation ({})", rep.hardware_summary);
    if let Some(top) = &rep.recommendation {
        println!(
            "  Top Pick:    {} ({}) | score {:.1} | walk-away {}/100 | {}",
            top.id,
            if top.installed {
                "installed"
            } else {
                "not installed"
            },
            top.score,
            top.walk_away_score,
            top.rationale
        );
    } else {
        println!("  No harness matched all requested constraints.");
    }
    for alt in &rep.alternatives {
        println!(
            "  Alternative: {} ({}) | score {:.1} | walk-away {}/100 | {}",
            alt.id,
            if alt.installed {
                "installed"
            } else {
                "not installed"
            },
            alt.score,
            alt.walk_away_score,
            alt.rationale
        );
    }
    if let Some(pair) = &rep.complementary_auto_pair {
        println!(
            "  Auto Pair:   {} (tool-loop) + {} (edit-diff) -> {}",
            pair.tool_loop_id, pair.edit_diff_id, pair.rationale
        );
    }
    if !rep.avoid.is_empty() {
        println!("  Graveyard / Avoid:");
        for g in &rep.avoid {
            println!("    - {} ({}): {}", g.id, g.status, g.reason);
        }
    }
    0
}

pub(super) fn cmd_compare(argv: &[String], state_dir: &Path) -> i32 {
    let mut ids = Vec::new();
    let mut as_json = false;
    let mut model_hint: Option<String> = None;
    let mut i = 1;
    while i < argv.len() {
        let a = &argv[i];
        if a == "--json" {
            as_json = true;
        } else if a == "--model" {
            i += 1;
            model_hint = argv.get(i).cloned();
        } else if let Some(rest) = a.strip_prefix("--model=") {
            model_hint = Some(rest.to_string());
        } else if a.starts_with('-') {
            eprintln!("locaility harness compare: unknown option {a}");
            return 2;
        } else {
            for tok in a.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                ids.push(tok.to_string());
            }
        }
        i += 1;
    }
    if ids.len() < 2 {
        eprintln!("usage: locaility harness compare <id1> <id2> [id3] [id4] [--model M] [--json]");
        return 2;
    }
    let rep = compare_harnesses(state_dir, &ids, model_hint.as_deref());
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
        return 0;
    }
    println!("== Harness Comparison");
    for row in &rep.rows {
        println!(
            "  {:<14} tier={:?} proto={} edit={} walk_away={}/100 installed={} prereqs_ok={}",
            row.id,
            row.tier,
            row.protocol,
            row.edit_format,
            row.walk_away_score,
            row.installed,
            row.prereqs_satisfied
        );
    }
    if !rep.axis_leaders.is_empty() {
        println!("  Leaders: {:?}", rep.axis_leaders);
    }
    for g in &rep.graveyard_warnings {
        println!(
            "  WARNING [graveyard:{}]: {} - {} (replacement: {})",
            g.status,
            g.id,
            g.reason,
            g.replacement_id.as_deref().unwrap_or("opencode")
        );
    }
    0
}

pub(super) fn cmd_prereqs(argv: &[String], entries: &[HarnessEntry], _state_dir: &Path) -> i32 {
    let mut target_id: Option<String> = None;
    let mut install_flag = false;
    let mut dry_run = false;
    let mut as_json = false;
    for a in argv.iter().skip(1) {
        match a.as_str() {
            "--install" | "--install-prereqs" => install_flag = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            s if s.starts_with('-') => {
                eprintln!("locaility harness prereqs: unknown option {s}");
                return 2;
            }
            s => target_id = Some(s.to_string()),
        }
    }

    let (label, reqs): (Option<&str>, Vec<String>) = if let Some(ref id) = target_id {
        match find_entry(entries, id) {
            Ok(e) => (Some(e.id.as_str()), e.prereqs.clone()),
            Err(e) => {
                eprintln!("locaility: {e}");
                return 2;
            }
        }
    } else {
        (
            None,
            vec![
                "curl".into(),
                "git".into(),
                "uv".into(),
                "node".into(),
                "python3".into(),
                "pipx".into(),
                "go".into(),
                "cargo".into(),
                "docker".into(),
            ],
        )
    };

    if install_flag {
        if let Err(e) = ensure_prereqs_cli(label, &reqs, true, dry_run) {
            eprintln!("locaility harness prereqs: {e}");
            return 2;
        }
    }
    let rep = check_prereqs(label, &reqs);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
        return 0;
    }
    println!(
        "== Prerequisites{}",
        label.map(|l| format!(" for '{l}'")).unwrap_or_default()
    );
    for st in &rep.statuses {
        println!(
            "  {:<10} {:<10} {}",
            st.id,
            if st.satisfied { "ok" } else { "missing" },
            st.binary_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not detected on PATH or user dirs".to_string())
        );
    }
    0
}

pub(super) fn cmd_run(argv: &[String], state_dir: &Path) -> i32 {
    let mut opts = RunHarnessOpts::default();
    let mut as_json = false;
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut after_sep = false;
    let mut i = 1;
    while i < argv.len() {
        if after_sep {
            prompt_parts.push(argv[i].clone());
            i += 1;
            continue;
        }
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--" => after_sep = true,
            "--harness" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.harness = Some(v),
                Err(e) => {
                    eprintln!("locaility harness run: {e}");
                    return 2;
                }
            },
            "--model" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.model = Some(v),
                Err(e) => {
                    eprintln!("locaility harness run: {e}");
                    return 2;
                }
            },
            "--cwd" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.cwd = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility harness run: {e}");
                    return 2;
                }
            },
            "--task-id" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.task_id = Some(v),
                Err(e) => {
                    eprintln!("locaility harness run: {e}");
                    return 2;
                }
            },
            "--read-only" => opts.read_only = true,
            "--dry-run" => opts.dry_run = true,
            "--json" => as_json = true,
            s if s.starts_with('-') => {
                eprintln!("locaility harness run: unknown option {s}");
                return 2;
            }
            s => prompt_parts.push(s.to_string()),
        }
        i += 1;
    }
    opts.prompt = prompt_parts.join(" ");
    match run_harness(state_dir, &opts) {
        Ok(rep) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            } else if rep.dry_run {
                println!(
                    "dry-run: harness={} ({}) model={} node={}\n  argv: {:?}",
                    rep.selected_harness,
                    rep.harness_mode,
                    rep.selected_model,
                    rep.selected_node,
                    rep.attempts.first().map(|a| &a.argv)
                );
            } else {
                if !rep.stdout.is_empty() {
                    print!("{}", rep.stdout);
                }
                if !rep.stderr.is_empty() {
                    eprint!("{}", rep.stderr);
                }
            }
            rep.final_exit_code
        }
        Err(e) => {
            eprintln!("locaility harness run: {e}");
            2
        }
    }
}

pub(super) fn cmd_test_drive(argv: &[String], state_dir: &Path) -> i32 {
    let mut opts = TestDriveOpts::default();
    let mut as_json = false;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--model" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.model = Some(v),
                Err(e) => {
                    eprintln!("locaility harness test-drive: {e}");
                    return 2;
                }
            },
            "--prompt" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.prompt = Some(v),
                Err(e) => {
                    eprintln!("locaility harness test-drive: {e}");
                    return 2;
                }
            },
            "--mine-commits" => match take_opt_val(argv, &mut i, inline, k).and_then(|v| {
                v.parse::<usize>()
                    .map_err(|_| "invalid --mine-commits".into())
            }) {
                Ok(n) => opts.mine_commits = Some(n),
                Err(e) => {
                    eprintln!("locaility harness test-drive: {e}");
                    return 2;
                }
            },
            "--verify-cmd" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.verify_cmd = Some(v),
                Err(e) => {
                    eprintln!("locaility harness test-drive: {e}");
                    return 2;
                }
            },
            "--timeout-s" => match take_opt_val(argv, &mut i, inline, k)
                .and_then(|v| v.parse::<u64>().map_err(|_| "invalid --timeout-s".into()))
            {
                Ok(n) => opts.timeout_s = n,
                Err(e) => {
                    eprintln!("locaility harness test-drive: {e}");
                    return 2;
                }
            },
            "--repo" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => opts.repo_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility harness test-drive: {e}");
                    return 2;
                }
            },
            "--record-priors" => opts.record_priors = true,
            "--dry-run" => opts.dry_run = true,
            "--json" => as_json = true,
            s if s.starts_with('-') => {
                eprintln!("locaility harness test-drive: unknown option {s}");
                return 2;
            }
            s => {
                for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                    opts.harnesses.push(tok.to_string());
                }
            }
        }
        i += 1;
    }
    match run_test_drive(state_dir, &opts) {
        Ok(rep) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            } else {
                println!(
                    "== Test-Drive (model: {}, dry_run: {}, winner: {})",
                    rep.model,
                    rep.dry_run,
                    rep.winner.as_deref().unwrap_or("none")
                );
                for r in &rep.results {
                    println!(
                        "  {:<14} pass={} exit={} time={}ms diff=({} files, +{}, -{}) walk_away={}/100",
                        r.harness,
                        r.verify_passed,
                        r.harness_exit_code,
                        r.duration_ms,
                        r.files_changed,
                        r.lines_added,
                        r.lines_deleted,
                        r.walk_away_score
                    );
                }
            }
            0
        }
        Err(e) => {
            eprintln!("locaility harness test-drive: {e}");
            2
        }
    }
}

pub(super) fn cmd_audit(argv: &[String], state_dir: &Path) -> i32 {
    let mut project_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut init_bridges = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project_dir = PathBuf::from(v),
                Err(e) => {
                    eprintln!("locaility harness audit: {e}");
                    return 2;
                }
            },
            "--init-bridges" => init_bridges = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            other => {
                eprintln!("locaility harness audit: unknown option {other}");
                return 2;
            }
        }
        i += 1;
    }
    match audit_project_portability(state_dir, &project_dir, init_bridges, dry_run) {
        Ok(rep) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            } else {
                println!(
                    "== Walk-Away Portability Audit ({}) -> {}/100",
                    rep.project_dir, rep.portability_score
                );
                for f in &rep.instruction_files {
                    if f.exists {
                        println!("  file {:<18} {} bytes", f.rel_path, f.bytes);
                    }
                }
                for w in &rep.truncation_warnings {
                    println!("  WARNING: {w}");
                }
                for b in &rep.bridge_actions {
                    println!("  bridge {:<14} {}", b.action, b.path);
                }
            }
            0
        }
        Err(e) => {
            eprintln!("locaility harness audit: {e}");
            2
        }
    }
}

pub(super) fn cmd_skills(argv: &[String]) -> i32 {
    let Some(action) = argv.get(1).map(String::as_str) else {
        eprintln!("usage: locaility harness skills <list|install|remove> [NAMES|--all] [--target DIR] [--install-prereqs] [--yes] [--dry-run] [--json]");
        return 2;
    };
    let mut names = Vec::new();
    let mut all = false;
    let mut target = runtime::expand_home("~/.agents/skills");
    let mut install_prereqs = false;
    let mut yes = false;
    let mut dry_run = false;
    let mut as_json = false;
    let mut i = 2;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--all" => all = true,
            "--target" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => target = runtime::expand_home(&v),
                Err(e) => {
                    eprintln!("locaility harness skills: {e}");
                    return 2;
                }
            },
            "--install-prereqs" => install_prereqs = true,
            "--yes" => yes = true,
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            s if s.starts_with('-') => {
                eprintln!("locaility harness skills: unknown option {s}");
                return 2;
            }
            s => {
                for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                    names.push(tok.to_string());
                }
            }
        }
        i += 1;
    }
    if all {
        names = EXTERNAL_MIT_SKILLS
            .iter()
            .map(|s| s.name.to_string())
            .collect();
    }

    match action {
        "list" => {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "source_repo": UPSTREAM_SKILLS_REPO,
                        "license": UPSTREAM_SKILLS_LICENSE,
                        "skills": EXTERNAL_MIT_SKILLS,
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!("== External MIT Skills ({UPSTREAM_SKILLS_REPO})");
                for s in EXTERNAL_MIT_SKILLS {
                    println!("  {:<22} {}", s.name, s.summary);
                }
            }
            0
        }
        "install" => {
            if let Err(e) = ensure_prereqs_cli(
                Some("external-mit-skills"),
                &["python3".into(), "curl".into()],
                install_prereqs,
                dry_run,
            ) {
                eprintln!("locaility harness skills: {e}");
                return 2;
            }
            let approved = dry_run
                || yes
                || confirm(&format!(
                    "Install {} MIT skill(s) from {UPSTREAM_SKILLS_REPO} into {}?",
                    names.len(),
                    target.display()
                ));
            match install_external_skills_from_source(&names, &target, None, approved, dry_run) {
                Ok(res) => {
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                    } else {
                        for r in &res {
                            println!("  {:<14} {:<22} {}", r.action, r.name, r.path);
                        }
                    }
                    0
                }
                Err(e) => {
                    eprintln!("locaility harness skills: {e}");
                    2
                }
            }
        }
        "remove" => match remove_external_skills(&names, &target, dry_run) {
            Ok(res) => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                } else {
                    for r in &res {
                        println!("  {:<14} {:<22} {}", r.action, r.name, r.path);
                    }
                }
                0
            }
            Err(e) => {
                eprintln!("locaility harness skills: {e}");
                2
            }
        },
        other => {
            eprintln!("locaility harness skills: expected list | install | remove (got '{other}')");
            2
        }
    }
}

pub(super) fn cmd_intel(argv: &[String], state_dir: &Path) -> i32 {
    let action = argv.get(1).map(String::as_str).unwrap_or("status");
    let as_json = argv.iter().any(|a| a == "--json");
    let offline = argv.iter().any(|a| a == "--offline");
    let allow_unattested = argv
        .iter()
        .any(|a| a == "--allow-unattested" || a == "--allow-unattested-intel");

    match action {
        "sync" => match sync_weekly_intel_live(state_dir, true, offline, allow_unattested) {
            Ok(outcome) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&outcome).unwrap_or_default()
                    );
                } else {
                    println!(
                        "intel sync: synced={} reason={} harnesses={} models={}",
                        outcome.synced,
                        outcome.skipped_reason.as_deref().unwrap_or("ok"),
                        outcome.harness_entries,
                        outcome.model_entries
                    );
                }
                if outcome.synced || offline {
                    0
                } else {
                    1
                }
            }
            Err(e) => {
                eprintln!("locaility harness intel sync: {e}");
                2
            }
        },
        "whats-new" | "status" => {
            let h_meta = read_harness_intel_meta(state_dir);
            let m_meta = read_model_intel_meta(state_dir);
            let h_bundle = load_verified_harness_intel(state_dir);
            let m_bundle = load_verified_model_intel(state_dir);
            let payload = json!({
                "harness_intel_meta": h_meta,
                "model_intel_meta": m_meta,
                "recent_changes": h_bundle.as_ref().map(|b| &b.recent_changes),
                "newly_graveyard_installed": h_bundle.as_ref().map(|b| &b.newly_graveyard_installed),
                "top_uninstalled_upgrade": h_bundle.as_ref().and_then(|b| b.top_uninstalled_upgrade.as_ref()),
                "top_model_challenger": m_bundle.as_ref().and_then(|b| b.top_model_challenger.as_ref()),
                "weekly_verify": super::verify_install::load_weekly_verify_report(state_dir),
                "attribution": h_bundle.as_ref().map(|b| &b.attribution),
            });
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_default()
                );
            } else {
                println!(
                    "== Remote Intelligence Status\n  harness_intel: {}\n  model_intel:   {}",
                    if h_meta.is_some() {
                        "cached & verified"
                    } else {
                        "not synced yet"
                    },
                    if m_meta.is_some() {
                        "cached & verified"
                    } else {
                        "not synced yet"
                    }
                );
                if let Some(b) = &h_bundle {
                    for ch in &b.recent_changes {
                        println!("  change: {ch}");
                    }
                    if let Some(up) = &b.top_uninstalled_upgrade {
                        println!(
                            "  upgrade radar: {} (score {:.1}) -> {}",
                            up.id, up.score, up.preview_cmd
                        );
                    }
                }
                if let Some(c) = m_bundle
                    .as_ref()
                    .and_then(|b| b.top_model_challenger.as_ref())
                {
                    println!(
                        "  model radar:   {} ({}, score {:.1}) -> {}",
                        c.candidate_id, c.role, c.candidate_score, c.dry_run_cmd
                    );
                }
                super::verify_install::print_weekly_verify_summary(state_dir);
            }
            0
        }
        other => {
            eprintln!(
                "locaility harness intel: expected sync | whats-new | status (got '{other}')"
            );
            2
        }
    }
}
