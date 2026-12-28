// gateway/src/bench/submit.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zero-telemetry, opt-in community benchmark submission workflow
//! (`locaility bench submit <REPORT_JSON>`).
//!
//! Security & privacy invariants:
//! - Never runs automatically or sends background telemetry.
//! - Emits numbers-only benchmark run JSON matching
//!   `TunedChaos/locaility-benchmarks/schema/benchmark-run.v1.schema.json`.
//! - Strips all free-text fields (`error`, prompts, outputs, notes, paths).
//! - Always sets `verified_maintainer: false` for community submissions.
//! - Anonymizes local hardware to a coarse VRAM/RAM bracket (`gpu-24g`, etc.).
//! - Runs fail-closed PII (`speed_export::verify_scrubbed`) checks before
//!   displaying the verbatim JSON and requiring explicit `[y/N]` confirmation.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use crate::bench::speed_export;
use crate::bench::submit_scrub::build_scrubbed_run;
use crate::cli_kit::take_opt_val;
use crate::hardware;
use crate::kit;
use crate::profiles::contribute::classify_hardware_bracket;

pub const DEFAULT_BENCHMARKS_REPO: &str = "TunedChaos/locaility-benchmarks";
static SUBMIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const SUBMIT_USAGE: &str =
    "locaility bench submit: prepare and optionally submit a scrubbed benchmark run.

Usage:
  locaility bench submit <REPORT_JSON> [OPTIONS]

Options:
  --model MODEL        select one model entry from a multi-model benchmark report
  --suite SUITE        suite version (default: ab-v0.11)
  --quant QUANT        quantization label for local/hybrid runs (e.g. Q4_K_M)
  --posture POSTURE    off | eco | balanced | quality (default: balanced)
  --repo OWNER/REPO    target GitHub repository (default: TunedChaos/locaility-benchmarks)
  --out PATH           write scrubbed run JSON to PATH without opening a PR
  --dry-run            validate and print scrubbed JSON without writing or submitting
  --no-pr              save scrubbed JSON under <state-dir>/exports without opening a PR
  --yes                skip interactive [y/N] prompt (for scripted opt-in runs)
  --json               emit structured JSON status output
  -h, --help           show this help

Never runs automatically. Always strips free-text, anonymizes hardware to a coarse
VRAM/RAM bracket, sets verified_maintainer=false, and prints the exact JSON before
asking for confirmation.";

fn gh_authenticated() -> bool {
    Command::new("gh")
        .args(["auth", "status"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn submit_via_gh_pr(
    repo: &str,
    rel_path: &str,
    run_id: &str,
    content: &str,
) -> Result<String, String> {
    let seq = SUBMIT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!(
        "locaility-bench-submit-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp);
    let clone = Command::new("gh")
        .args([
            "repo",
            "clone",
            repo,
            &tmp.to_string_lossy(),
            "--",
            "--depth=1",
        ])
        .output()
        .map_err(|e| format!("failed to run gh repo clone: {e}"))?;
    if !clone.status.success() {
        let _ = fs::remove_dir_all(&tmp);
        return Err(String::from_utf8_lossy(&clone.stderr).trim().to_string());
    }

    let branch = format!("bench/{run_id}");
    let dest = tmp.join(rel_path);
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let result = (|| -> Result<String, String> {
        run_git(&tmp, &["checkout", "-b", &branch])?;
        kit::atomic_write(&dest, content.as_bytes(), None)?;
        run_git(&tmp, &["add", rel_path])?;
        run_git(
            &tmp,
            &[
                "commit",
                "-m",
                &format!("bench: add community run {run_id}"),
            ],
        )?;
        let pr = Command::new("gh")
            .current_dir(&tmp)
            .args([
                "pr",
                "create",
                "--draft",
                "--title",
                &format!("bench: add {run_id}"),
                "--body",
                "Community benchmark run generated via `locaility bench submit` (numbers-only, scrubbed, verified_maintainer=false).",
            ])
            .output()
            .map_err(|e| format!("failed to run gh pr create: {e}"))?;
        if !pr.status.success() {
            return Err(String::from_utf8_lossy(&pr.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&pr.stdout).trim().to_string())
    })();
    let _ = fs::remove_dir_all(&tmp);
    result
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .map_err(|e| format!("git {:?} failed: {e}", args))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

/// Entry point for `locaility bench submit ...`.
pub fn cmd_bench_submit(argv: &[String], state_dir: PathBuf) -> i32 {
    if argv.is_empty()
        || argv
            .iter()
            .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!("{SUBMIT_USAGE}");
        return 0;
    }

    let mut report_path: Option<PathBuf> = None;
    let mut model_filter: Option<String> = None;
    let mut suite_version = "ab-v0.11".to_string();
    let mut quant_override: Option<String> = None;
    let mut posture = "balanced".to_string();
    let mut repo = DEFAULT_BENCHMARKS_REPO.to_string();
    let mut out_path: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut no_pr = false;
    let mut yes = false;
    let mut json_out = false;

    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--model" => match take_opt_val(argv, &mut i, None, "--model") {
                Ok(v) => model_filter = Some(v),
                Err(e) => {
                    eprintln!("locaility bench submit: {e}");
                    return 2;
                }
            },
            "--suite" => match take_opt_val(argv, &mut i, None, "--suite") {
                Ok(v) => suite_version = v,
                Err(e) => {
                    eprintln!("locaility bench submit: {e}");
                    return 2;
                }
            },
            "--quant" => match take_opt_val(argv, &mut i, None, "--quant") {
                Ok(v) => quant_override = Some(v),
                Err(e) => {
                    eprintln!("locaility bench submit: {e}");
                    return 2;
                }
            },
            "--posture" => match take_opt_val(argv, &mut i, None, "--posture") {
                Ok(v) => posture = v,
                Err(e) => {
                    eprintln!("locaility bench submit: {e}");
                    return 2;
                }
            },
            "--repo" => match take_opt_val(argv, &mut i, None, "--repo") {
                Ok(v) => repo = v,
                Err(e) => {
                    eprintln!("locaility bench submit: {e}");
                    return 2;
                }
            },
            "--out" => match take_opt_val(argv, &mut i, None, "--out") {
                Ok(v) => out_path = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility bench submit: {e}");
                    return 2;
                }
            },
            "--dry-run" => dry_run = true,
            "--no-pr" => no_pr = true,
            "--yes" => yes = true,
            "--json" => json_out = true,
            other if other.starts_with('-') => {
                eprintln!("locaility bench submit: unknown option '{other}'");
                return 2;
            }
            pos => {
                if report_path.is_none() {
                    report_path = Some(PathBuf::from(pos));
                } else {
                    eprintln!("locaility bench submit: unexpected positional argument '{pos}'");
                    return 2;
                }
            }
        }
        i += 1;
    }

    let Some(report_file) = report_path else {
        eprintln!("locaility bench submit: missing <REPORT_JSON>");
        return 2;
    };
    let text = match fs::read_to_string(&report_file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!(
                "locaility bench submit: failed to read {}: {e}",
                report_file.display()
            );
            return 1;
        }
    };
    let raw: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "locaility bench submit: invalid JSON in {}: {e}",
                report_file.display()
            );
            return 1;
        }
    };

    let hw = hardware::detect(None);
    let bracket = classify_hardware_bracket(&hw);
    let (rel_path, doc) = match build_scrubbed_run(
        &raw,
        model_filter.as_deref(),
        &suite_version,
        quant_override.as_deref(),
        &posture,
        bracket,
    ) {
        Ok(res) => res,
        Err(e) => {
            eprintln!("locaility bench submit: {e}");
            return 2;
        }
    };

    let formatted = serde_json::to_string_pretty(&doc).unwrap_or_default() + "\n";
    let host = speed_export::local_hostname();
    let extra = speed_export::load_extra_patterns();
    if let Err(errs) = speed_export::verify_scrubbed(&formatted, host.as_deref(), &extra) {
        eprintln!(
            "locaility bench submit: refusing to emit unsafe payload: {}",
            errs.join("; ")
        );
        return 1;
    }

    let run_id = doc["run_id"].as_str().unwrap_or("run");
    let web_url = format!("https://github.com/{repo}/new/main?filename={rel_path}");

    if dry_run {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "dry_run": true,
                    "repo": repo,
                    "path": rel_path,
                    "payload": doc,
                }))
                .unwrap_or_default()
            );
        } else {
            println!("Destination: {repo} -> {rel_path}");
            println!("{formatted}");
            println!("Dry run only. Nothing written or submitted.");
        }
        return 0;
    }

    if !json_out {
        println!("Destination: {repo} -> {rel_path}");
        println!("{formatted}");
    }

    if let Some(target_file) = out_path {
        if let Err(e) = kit::atomic_write(&target_file, formatted.as_bytes(), None) {
            eprintln!("locaility bench submit: {e}");
            return 1;
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "written": target_file,
                    "web_url": web_url,
                }))
                .unwrap_or_default()
            );
        } else {
            println!("Wrote scrubbed benchmark run to {}", target_file.display());
            println!("Submit manually at: {web_url}");
        }
        return 0;
    }

    if no_pr {
        let export_path = state_dir
            .join("exports")
            .join(format!("bench-{run_id}.json"));
        if let Some(p) = export_path.parent() {
            let _ = fs::create_dir_all(p);
        }
        if let Err(e) = kit::atomic_write(&export_path, formatted.as_bytes(), None) {
            eprintln!("locaility bench submit: {e}");
            return 1;
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "written": export_path,
                    "web_url": web_url,
                }))
                .unwrap_or_default()
            );
        } else {
            println!("Wrote scrubbed benchmark run to {}", export_path.display());
            println!("Submit manually at: {web_url}");
        }
        return 0;
    }

    if !yes {
        if !io::stdin().is_terminal() {
            eprintln!(
                "locaility bench submit: non-interactive stdin requires --yes, --no-pr, or --dry-run"
            );
            return 2;
        }
        print!("Submit this exact scrubbed JSON as a GitHub draft PR? [y/N]: ");
        let _ = io::stdout().flush();
        let mut ans = String::new();
        let _ = io::stdin().read_line(&mut ans);
        if !matches!(ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Cancelled. Nothing sent.");
            return 0;
        }
    }

    if gh_authenticated() {
        match submit_via_gh_pr(&repo, &rel_path, run_id, &formatted) {
            Ok(pr_url) => {
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({"ok": true, "pr_url": pr_url}))
                            .unwrap_or_default()
                    );
                } else {
                    println!("Opened draft PR: {pr_url}");
                }
                return 0;
            }
            Err(e) => {
                eprintln!("locaility bench submit: gh PR failed ({e}); saving locally");
            }
        }
    }

    let export_path = state_dir
        .join("exports")
        .join(format!("bench-{run_id}.json"));
    if let Some(p) = export_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    if let Err(e) = kit::atomic_write(&export_path, formatted.as_bytes(), None) {
        eprintln!("locaility bench submit: {e}");
        return 1;
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "written": export_path,
                "web_url": web_url,
            }))
            .unwrap_or_default()
        );
    } else {
        println!("Saved scrubbed benchmark run to {}", export_path.display());
        println!("Open a PR in your browser: {web_url}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_scrubbed_run_strips_free_text_and_sets_unverified() {
        let fake_home = concat!("/", "home", "/alice");
        let raw = json!({
            "measured_date": "2026-12-28",
            "locaility_version": "0.11.4",
            "models": [{
                "arm": "local",
                "provider": "local",
                "model": format!("{fake_home}/models/Qwen3.5-27B-GGUF:Q4_K_M"),
                "effort_effective": "local",
                "max_tokens": 4096,
                "max_rounds": 5,
                "summary": {
                    "median_ttft_ms": 120.5,
                    "median_ttft_visible_ms": 400.2,
                    "median_eff_tok_per_sec": 62.4,
                    "median_overall_tok_per_sec": 55.1,
                    "total_wall_ms": 12000,
                    "tokens_in": 1000,
                    "tokens_out_total": 2000,
                    "tokens_visible": 1500,
                    "tokens_thinking": 500,
                    "total_cost_usd": 99.99
                },
                "tasks": [{
                    "id": "code-semver",
                    "tier": "routine",
                    "passed": true,
                    "passed_first_pass": true,
                    "escalated": false,
                    "rounds": 1,
                    "ttft_ms": 120.5,
                    "wall_ms": 5000,
                    "local_fp_out": 800,
                    "local_fp_thinking": 200,
                    "cost_usd": 1.23,
                    "error": format!("secret stack trace {fake_home}/secret")
                }]
            }]
        });

        let (rel, doc) = build_scrubbed_run(
            &raw,
            None,
            "ab-v0.11",
            Some("Q4_K_M"),
            "balanced",
            "gpu-24g",
        )
        .expect("scrub succeeds");
        assert!(rel.starts_with("runs/ab-v0.11/local/"));
        assert_eq!(doc["verified_maintainer"], false);
        assert_eq!(doc["model_id"], "qwen3.5-27b-gguf:q4_k_m");
        assert_eq!(doc["summary"]["total_cost_usd"], 0.0);
        assert!(doc["tasks"][0].get("error").is_none());
        let text = serde_json::to_string_pretty(&doc).unwrap();
        assert!(!text.contains(fake_home));
        assert!(!text.contains("secret stack trace"));
        assert!(speed_export::verify_scrubbed(&text, None, &[]).is_ok());
    }

    #[test]
    fn cmd_bench_submit_dry_run_succeeds_and_requires_report() {
        let dir = crate::kit::test_env::unique_temp_dir("locaility-bench-submit");
        assert_eq!(cmd_bench_submit(&["--help".to_string()], dir.clone()), 0);
        assert_eq!(cmd_bench_submit(&["--dry-run".to_string()], dir.clone()), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
