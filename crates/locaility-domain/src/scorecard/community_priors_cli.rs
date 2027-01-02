// crates/locaility-domain/src/scorecard/community_priors_cli.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! CLI entry point (`locaility bench sync-priors`) for syncing and seeding
//! verified community benchmark priors.

use std::path::PathBuf;

use serde_json::json;

use super::{
    infer_hardware_bracket, seed_priors_from_cached_bundle, sync_community_leaderboard,
    SYNC_PRIORS_USAGE,
};
use crate::cli_kit::take_opt_val;
use crate::config::Config;

pub fn cmd_bench_sync_priors(argv: &[String], state_dir: PathBuf) -> i32 {
    let mut file_opt: Option<PathBuf> = None;
    let mut force = false;
    let mut dry_run = false;
    let mut json_out = false;
    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "-h" | "--help" | "help" => {
                println!("{SYNC_PRIORS_USAGE}");
                return 0;
            }
            "--file" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) if !v.trim().is_empty() => file_opt = Some(PathBuf::from(v)),
                _ => {
                    eprintln!("locaility: --file requires a non-empty path\n\n{SYNC_PRIORS_USAGE}");
                    return 2;
                }
            },
            "--force" => force = true,
            "--dry-run" => dry_run = true,
            "--json" => json_out = true,
            other => {
                eprintln!("locaility: unknown sync-priors option '{other}'\n\n{SYNC_PRIORS_USAGE}");
                return 2;
            }
        }
        i += 1;
    }

    let sync_res = match sync_community_leaderboard(&state_dir, file_opt.as_deref(), force) {
        Ok(o) => o,
        Err(e) => {
            if json_out {
                println!("{}", json!({"ok": false, "error": e}));
            } else {
                eprintln!("locaility: community prior sync failed: {e}");
            }
            return 1;
        }
    };

    let cfg_path = state_dir.join("config.json");
    let mut cfg = Config::load(&cfg_path).unwrap_or_default();
    cfg.source_path = Some(cfg_path);
    let priors = match seed_priors_from_cached_bundle(&state_dir, &cfg, dry_run) {
        Ok(p) => p,
        Err(e) => {
            if json_out {
                println!("{}", json!({"ok": false, "error": e}));
            } else {
                eprintln!("locaility: seeding community priors failed: {e}");
            }
            return 1;
        }
    };

    if json_out {
        println!(
            "{}",
            json!({
                "ok": true,
                "dry_run": dry_run,
                "hardware_bracket": infer_hardware_bracket(&cfg),
                "sync": sync_res,
                "priors": priors,
            })
        );
    } else {
        println!(
            "community priors: bundle={} entries={} bracket={} matched_models={} dry_run={}",
            sync_res.bundle_version.as_deref().unwrap_or("-"),
            sync_res.entry_count,
            infer_hardware_bracket(&cfg),
            priors.len(),
            dry_run
        );
        for p in &priors {
            println!(
                "  {:<18} tier={:<6} mean={:>5.1}% (a={:.2} b={:.2}) src={} applied={}",
                p.model_name,
                p.task_tier,
                p.mean_p_success * 100.0,
                p.alpha,
                p.beta,
                p.prior_source,
                p.applied
            );
        }
    }
    0
}
