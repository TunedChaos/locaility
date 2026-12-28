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
use crate::cli_kit::take_opt_val;
use crate::clock;
use crate::hardware;
use crate::kit;
use crate::model_display::sanitize_source_str;
use crate::profiles::contribute::classify_hardware_bracket;

pub const DEFAULT_BENCHMARKS_REPO: &str = "TunedChaos/locaility-benchmarks";
pub const CANONICAL_AB_TASKS_SHA256: &str =
    "7c137ebd0a95e339dcc0757461de4683777b26acd12c8e69229c97760f3612c8";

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

fn slugify(raw: &str, max_len: usize) -> String {
    let cleaned = sanitize_source_str(raw).unwrap_or_else(|| raw.to_string());
    let mut out = String::new();
    for ch in cleaned.to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            if !(ch == '.' && out.ends_with('.')) {
                out.push(ch);
            }
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out
        .trim_matches(|c| matches!(c, '-' | '.' | '_'))
        .to_string();
    if trimmed.len() >= 2 {
        trimmed
    } else {
        "model-run".to_string()
    }
}

fn round1(v: f64) -> f64 {
    if v.is_finite() {
        (v * 10.0).round() / 10.0
    } else {
        0.0
    }
}

fn round6(v: f64) -> f64 {
    if v.is_finite() {
        (v * 1_000_000.0).round() / 1_000_000.0
    } else {
        0.0
    }
}

fn u64_field(v: &Value, key: &str) -> u64 {
    v.get(key)
        .and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_f64().map(|f| f.max(0.0).round() as u64))
        })
        .unwrap_or(0)
}

fn f64_field(v: &Value, key: &str) -> f64 {
    v.get(key)
        .and_then(Value::as_f64)
        .filter(|f| f.is_finite() && *f >= 0.0)
        .unwrap_or(0.0)
}

/// Scrub a raw benchmark report (either a single model entry or a multi-model
/// `cloud-comparison-*.json` report) into a strict numbers-only v1 run document.
pub fn build_scrubbed_run(
    raw: &Value,
    model_filter: Option<&str>,
    suite_version: &str,
    quant_override: Option<&str>,
    posture: &str,
    hardware_bracket: &str,
) -> Result<(String, Value), String> {
    if !matches!(posture, "off" | "eco" | "balanced" | "quality") {
        return Err(format!(
            "invalid posture '{posture}' (expected off|eco|balanced|quality)"
        ));
    }

    let entry = if let Some(models) = raw.get("models").and_then(Value::as_array) {
        if models.is_empty() {
            return Err("report has an empty models array".to_string());
        }
        if let Some(wanted) = model_filter {
            models
                .iter()
                .find(|m| {
                    m.get("model")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case(wanted))
                })
                .ok_or_else(|| format!("model '{wanted}' not found in report"))?
        } else if models.len() == 1 {
            &models[0]
        } else {
            return Err(format!(
                "report contains {} models; pass --model <NAME> to select one",
                models.len()
            ));
        }
    } else {
        raw
    };

    let raw_model = entry
        .get("model")
        .or_else(|| entry.get("model_id"))
        .and_then(Value::as_str)
        .ok_or_else(|| "missing model name in benchmark report".to_string())?;
    let sanitized_model = sanitize_source_str(raw_model)
        .unwrap_or_else(|| raw_model.to_string())
        .to_ascii_lowercase();
    let model_slug = slugify(&sanitized_model, 48);

    let kind = entry
        .get("arm")
        .or_else(|| entry.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("local")
        .to_ascii_lowercase();
    if !matches!(kind.as_str(), "local" | "cloud" | "hybrid") {
        return Err(format!("unsupported benchmark kind '{kind}'"));
    }

    let provider = entry
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or(if kind == "cloud" {
            "openrouter"
        } else {
            "local"
        })
        .to_ascii_lowercase();

    let measured_date = raw
        .get("measured_date")
        .or_else(|| entry.get("measured_date"))
        .and_then(Value::as_str)
        .filter(|s| s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-')
        .map(str::to_string)
        .unwrap_or_else(clock::utc_today_iso);

    let locaility_version = raw
        .get("locaility_version")
        .or_else(|| entry.get("locaility_version"))
        .and_then(Value::as_str)
        .unwrap_or(kit::VERSION);

    let tasks_sha256 = raw
        .get("tasks_sha256")
        .or_else(|| entry.get("tasks_sha256"))
        .and_then(Value::as_str)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| CANONICAL_AB_TASKS_SHA256.to_string());

    let raw_tasks = entry
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing tasks array in benchmark report".to_string())?;
    if raw_tasks.is_empty() {
        return Err("benchmark report has zero tasks".to_string());
    }

    let mut tasks = Vec::with_capacity(raw_tasks.len());
    let mut routine_passed: u64 = 0;
    let mut routine_total: u64 = 0;
    let mut hard_passed: u64 = 0;
    let mut hard_total: u64 = 0;
    let mut first_pass_passed: u64 = 0;
    let mut escalated_count: u64 = 0;

    for t in raw_tasks {
        let id = t
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "task entry missing id".to_string())?;
        let tier = t.get("tier").and_then(Value::as_str).unwrap_or("routine");
        let passed = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let fp = t
            .get("passed_first_pass")
            .and_then(Value::as_bool)
            .unwrap_or(passed);
        let esc = t.get("escalated").and_then(Value::as_bool).unwrap_or(false);
        let rounds = u64_field(t, "rounds").clamp(1, 10);
        let ttft_ms = round1(f64_field(t, "ttft_ms"));
        let wall_ms = u64_field(t, "wall_ms");
        let tokens_out = t
            .get("tokens_out")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                u64_field(t, "local_fp_out")
                    + u64_field(t, "local_retry_out")
                    + u64_field(t, "cloud_out")
            });
        let tokens_thinking = t
            .get("tokens_thinking")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                u64_field(t, "local_fp_thinking")
                    + u64_field(t, "local_retry_thinking")
                    + u64_field(t, "cloud_thinking")
            });
        let cost_usd = if kind == "local" {
            0.0
        } else {
            round6(f64_field(t, "cost_usd"))
        };

        if tier == "hard" {
            hard_total += 1;
            if passed {
                hard_passed += 1;
            }
        } else {
            routine_total += 1;
            if passed {
                routine_passed += 1;
            }
        }
        if fp {
            first_pass_passed += 1;
        }
        if esc {
            escalated_count += 1;
        }

        tasks.push(json!({
            "id": id,
            "tier": if tier == "hard" { "hard" } else { "routine" },
            "passed": passed,
            "passed_first_pass": fp,
            "escalated": esc,
            "rounds": rounds,
            "ttft_ms": ttft_ms,
            "wall_ms": wall_ms,
            "tokens_out": tokens_out,
            "tokens_thinking": tokens_thinking,
            "cost_usd": cost_usd,
        }));
    }

    let s = entry.get("summary").unwrap_or(&Value::Null);
    let tokens_in = u64_field(s, "tokens_in");
    let tokens_visible = u64_field(s, "tokens_visible");
    let tokens_thinking = u64_field(s, "tokens_thinking");
    let tokens_out_total = u64_field(s, "tokens_out_total").max(tokens_visible + tokens_thinking);
    let total_cost_usd = if kind == "local" {
        0.0
    } else {
        round6(f64_field(s, "total_cost_usd"))
    };

    let eff_bracket = if kind == "cloud" {
        "cloud"
    } else {
        hardware_bracket
    };
    let quant = quant_override.map(str::to_string).unwrap_or_else(|| {
        if kind == "cloud" {
            "cloud".to_string()
        } else {
            "Q4_K_M".to_string()
        }
    });
    let run_id = slugify(&format!("{measured_date}-{model_slug}-{eff_bracket}"), 72);

    let effort_raw = entry
        .get("effort_effective")
        .or_else(|| entry.get("reasoning_effort"))
        .and_then(Value::as_str)
        .unwrap_or(if kind == "local" { "local" } else { "medium" });
    let reasoning_effort = match effort_raw {
        "none" | "minimal" | "low" | "medium" | "high" | "local" | "default" => effort_raw,
        _ => "medium",
    };

    let mut doc = json!({
        "schema_version": 1,
        "run_id": run_id,
        "suite_version": suite_version,
        "tasks_sha256": tasks_sha256,
        "measured_date": measured_date,
        "locaility_version": locaility_version,
        "kind": kind,
        "model_id": sanitized_model,
        "quantization": quant,
        "provider": provider,
        "posture": posture,
        "reasoning_effort": reasoning_effort,
        "max_tokens": u64_field(entry, "max_tokens").clamp(64, 131_072).max(4096),
        "max_rounds": u64_field(entry, "max_rounds").clamp(1, 10),
        "thinking_model": tokens_thinking > 0,
        "hardware_bracket": eff_bracket,
        "backend": if kind == "cloud" { "cloud" } else { "vulkan" },
        "runtime": if kind == "cloud" { "cloud" } else { "llamacpp" },
        "verified_maintainer": false,
        "summary": {
            "routine_passed": routine_passed,
            "routine_total": routine_total,
            "hard_passed": hard_passed,
            "hard_total": hard_total,
            "first_pass_passed": first_pass_passed,
            "escalated_count": escalated_count,
            "median_ttft_ms": round1(f64_field(s, "median_ttft_ms")),
            "median_ttft_visible_ms": round1(f64_field(s, "median_ttft_visible_ms")),
            "median_eff_tok_per_sec": round1(f64_field(s, "median_eff_tok_per_sec")),
            "median_overall_tok_per_sec": round1(f64_field(s, "median_overall_tok_per_sec")),
            "total_wall_ms": u64_field(s, "total_wall_ms"),
            "tokens_in": tokens_in,
            "tokens_out_total": tokens_out_total,
            "tokens_visible": tokens_visible,
            "tokens_thinking": tokens_thinking,
            "total_cost_usd": total_cost_usd,
        },
        "tasks": tasks,
    });

    if let (Some(obj), Some(ep)) = (
        doc.as_object_mut(),
        entry.get("escalate_provider").and_then(Value::as_str),
    ) {
        obj.insert(
            "escalate_provider".to_string(),
            json!(ep.to_ascii_lowercase()),
        );
    }
    if let (Some(obj), Some(em)) = (
        doc.as_object_mut(),
        entry.get("escalate_model").and_then(Value::as_str),
    ) {
        let clean_em = sanitize_source_str(em)
            .unwrap_or_else(|| em.to_string())
            .to_ascii_lowercase();
        obj.insert("escalate_model_id".to_string(), json!(clean_em));
    }

    let rel_path = format!("runs/{suite_version}/{kind}/{model_slug}/{run_id}.json");
    Ok((rel_path, doc))
}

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
