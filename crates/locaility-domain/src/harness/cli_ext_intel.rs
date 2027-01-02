// crates/locaility-domain/src/harness/cli_ext_intel.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility harness intel` CLI subcommand (`sync`, `whats-new`, `status`).

use std::path::Path;

use serde_json::json;

use crate::harness::intel_sync::{
    load_verified_harness_intel, read_harness_intel_meta, sync_weekly_intel_live,
};
use crate::harness::verify_install;
use crate::profiles::model_intel::{load_verified_model_intel, read_model_intel_meta};

pub(in crate::harness) fn cmd_intel(argv: &[String], state_dir: &Path) -> i32 {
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
                "weekly_verify": verify_install::load_weekly_verify_report(state_dir),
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
                verify_install::print_weekly_verify_summary(state_dir);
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
