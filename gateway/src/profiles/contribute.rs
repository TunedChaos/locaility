// gateway/src/profiles/contribute.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zero-telemetry, opt-in local model benchmark contribution workflow
//! (`locaility profile contribute <MODEL>`).
//!
//! Security & privacy invariants:
//! - Never runs automatically or sends background telemetry.
//! - Skips cleanly if the model family is already covered in the built-in
//!   catalog or verified remote cache (unless `--force` is passed).
//! - Anonymizes local hardware to a coarse VRAM/RAM bracket only (`gpu-24g`,
//!   `gpu-16g`, `gpu-8g`, `unified-32g`, `cpu-only`).
//! - Runs fail-closed PII (`speed_export::verify_scrubbed`) and anti-poisoning
//!   (`sanitize::validate_family_submission`) gates before displaying the exact
//!   verbatim JSON payload and requiring explicit `[y/N]` user confirmation.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Map, Value};

use crate::bench::speed_export;
use crate::cli_kit::take_opt_val;
use crate::cli_use;
use crate::clock;
use crate::config::Config;
use crate::hardware::{self, HardwareInfo};
use crate::http_client;
use crate::kit;

use super::calibrate::{read_model_telemetry, recommended_max_rounds_for_speed};
use super::catalog::Catalog;
use super::sanitize::{validate_family_slug, validate_family_submission, validate_glob_pattern};
use super::sync::DEFAULT_PROFILES_REPO;

static PR_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default)]
pub struct LocalProbeResult {
    pub probed: bool,
    pub thinking_detected: bool,
    pub truncated_at_4k: bool,
    pub measured_tg_tok_s: Option<f64>,
    pub sample_count: u32,
}

/// Map local hardware to a coarse anonymous bracket string (`gpu-24g`,
/// `unified-32g`, `cpu-only`, etc.) without leaking GPU names, serials, or hosts.
pub fn classify_hardware_bracket(info: &HardwareInfo) -> &'static str {
    let max_vram_mib = info
        .gpus
        .iter()
        .map(|g| g.vram_total_mib)
        .max()
        .unwrap_or(0);
    let unified = info.gpus.iter().any(|g| g.unified == Some(true));
    if unified {
        let ram_gib = info.ram_total_bytes / hardware::GIB;
        if ram_gib >= 60 {
            "unified-64g+"
        } else if ram_gib >= 28 {
            "unified-32g"
        } else if ram_gib >= 14 {
            "unified-16g"
        } else {
            "cpu-only"
        }
    } else if max_vram_mib >= 46_000 {
        "gpu-48g+"
    } else if max_vram_mib >= 22_000 {
        "gpu-24g"
    } else if max_vram_mib >= 15_000 {
        "gpu-16g"
    } else if max_vram_mib >= 11_000 {
        "gpu-12g"
    } else if max_vram_mib >= 7_000 {
        "gpu-8g"
    } else {
        "cpu-only"
    }
}

/// Derive a safe family slug (`^[a-z0-9][a-z0-9._-]{2,63}$`) from a local model
/// name or HuggingFace repo basename.
pub fn derive_family_slug(model: &str, source: Option<&str>) -> String {
    let raw = source
        .map(|s| s.split(':').next().unwrap_or(s))
        .and_then(|s| s.rsplit(['/', '\\']).next())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(model);
    let lower = raw
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches(".gguf")
        .trim_end_matches("-gguf")
        .trim_end_matches("-instruct")
        .trim_end_matches("-chat")
        .to_string();
    let mut slug = String::new();
    for ch in lower.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            if !(ch == '.' && slug.ends_with('.')) {
                slug.push(ch);
            }
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let trimmed = slug
        .trim_matches(|c| matches!(c, '-' | '.' | '_'))
        .to_string();
    if validate_family_slug(&trimmed).is_ok() {
        trimmed
    } else {
        format!(
            "local-{}",
            trimmed
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(40)
                .collect::<String>()
        )
        .trim_end_matches('-')
        .to_string()
    }
}

/// Post-download status helper called by `finder/get.rs` after a GGUF model is
/// registered. Returns `(matched_family, optional_contribute_hint)` with zero
/// unsolicited benchmarks or network uploads.
pub fn post_download_profile_status(
    state_dir: &Path,
    model_name: &str,
    repo: &str,
) -> (Option<String>, Option<String>) {
    let catalog = Catalog::load(Some(state_dir));
    if let Some(fam) = catalog.has_non_wildcard_family(model_name, None, Some(repo)) {
        return (Some(fam), None);
    }
    let hint = format!(
        "No community profile found for '{model_name}'. Optional: run \
         'locaility profile contribute {model_name}' to benchmark locally and preview \
         a scrubbed GitHub PR (nothing is sent automatically)."
    );
    (None, Some(hint))
}

fn probe_local_gateway_best_effort(cfg: &Config, model: &str) -> LocalProbeResult {
    let mut out = LocalProbeResult::default();
    let lower = model.to_ascii_lowercase();
    if lower.contains("r1") || lower.contains("think") || lower.contains("qwq") {
        out.thinking_detected = true;
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        return out;
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return out;
    };
    rt.block_on(async {
        if !cli_use::gateway_is_up(cfg).await {
            return;
        }
        let url = format!("{}/v1/chat/completions", cli_use::gateway_url(cfg));
        let headers = vec![("X-LOCAILITY-Profile", "off".to_string())];
        let payload = json!({
            "model": model,
            "temperature": 0.0,
            "max_tokens": 4096,
            "messages": [{
                "role": "user",
                "content": "Write a tiny Rust function `fn add(a: i32, b: i32) -> i32` and a unit test."
            }]
        });
        if let Ok((200..=299, body)) = http_client::post_json(&url, &headers, &payload, 120.0).await
        {
            out.probed = true;
            let choice = body.pointer("/choices/0");
            let reasoning = choice
                .and_then(|c| c.pointer("/message/reasoning_content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let content = choice
                .and_then(|c| c.pointer("/message/content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !reasoning.trim().is_empty() || content.contains("<think>") {
                out.thinking_detected = true;
            }
            if choice.and_then(|c| c.get("finish_reason")).and_then(Value::as_str) == Some("length")
            {
                out.truncated_at_4k = true;
            }
        }
    });
    out
}

/// Build a schema-valid, sanitized per-family JSON payload ready for fail-closed
/// validation and verbatim user review.
pub fn synthesize_family_doc(
    family: &str,
    match_patterns: Vec<String>,
    probe: &LocalProbeResult,
    hardware_bracket: &str,
    measured_date: &str,
) -> Value {
    let thinking = probe.thinking_detected;
    let max_tokens = if thinking { 8192 } else { 4096 };
    let max_rounds = probe
        .measured_tg_tok_s
        .map(|tg| recommended_max_rounds_for_speed(tg, thinking))
        .unwrap_or(4)
        .clamp(1, 10);

    let mut defaults = Map::new();
    defaults.insert("max_tokens".to_string(), json!(max_tokens));
    defaults.insert(
        "temperature".to_string(),
        json!(if thinking { 0.2 } else { 0.15 }),
    );
    defaults.insert("top_p".to_string(), json!(0.95));
    defaults.insert("max_rounds".to_string(), json!(max_rounds));

    let mut doc = Map::new();
    doc.insert("schema_version".to_string(), json!(1));
    doc.insert("family".to_string(), json!(family));
    doc.insert("kind".to_string(), json!("local"));
    doc.insert("match_patterns".to_string(), json!(match_patterns));
    doc.insert("thinking_model".to_string(), json!(thinking));
    doc.insert("policy".to_string(), json!("fill_missing"));
    doc.insert("defaults".to_string(), Value::Object(defaults));

    if thinking {
        doc.insert(
            "bounds".to_string(),
            json!({
                "max_tokens_min": 8192,
                "max_tokens_floor_above": 256
            }),
        );
    }

    doc.insert(
        "by_task".to_string(),
        json!({
            "triage": { "max_tokens": if thinking { 2048 } else { 1024 }, "temperature": 0.1 },
            "extract": { "max_tokens": if thinking { 2048 } else { 1536 }, "temperature": 0.0 },
            "code": { "max_tokens": if thinking { 8192 } else { 6144 }, "temperature": 0.15 }
        }),
    );
    doc.insert(
        "by_posture".to_string(),
        json!({
            "eco": { "max_tokens": if thinking { 6144 } else { 3072 }, "max_rounds": (max_rounds - 1).max(2) },
            "quality": { "max_tokens": if thinking { 16384 } else { 8192 }, "max_rounds": (max_rounds + 1).min(5) }
        }),
    );

    let mut quirks: Vec<&str> = Vec::new();
    if probe.truncated_at_4k {
        quirks.push("truncates_at_4k_thinking");
    }
    if !quirks.is_empty() {
        doc.insert("quirks".to_string(), json!(quirks));
    }

    if let Some(tg) = probe
        .measured_tg_tok_s
        .filter(|v| v.is_finite() && *v >= 0.1)
    {
        let rounded = (tg * 10.0).round() / 10.0;
        let mut brackets = Map::new();
        brackets.insert(
            hardware_bracket.to_string(),
            json!({
                "median_tg_tok_s": rounded,
                "recommended_max_rounds": max_rounds,
                "samples": probe.sample_count.max(1)
            }),
        );
        doc.insert("hardware_brackets".to_string(), Value::Object(brackets));
    }

    doc.insert(
        "evidence".to_string(),
        json!({
            "suite_version": "local-probe-v1",
            "truncated_at_4k": probe.truncated_at_4k,
            "measured_date": measured_date
        }),
    );
    let builtin_cat = super::Catalog::from_json_str(kit::EMBEDDED_MODEL_PROFILES_JSON);
    let lic_val = if let Some(existing) = builtin_cat
        .lookup(family, None, None)
        .and_then(|(_, s, k)| (k != super::catalog::MatchKind::Wildcard).then_some(s))
        .and_then(|s| s.licensing.as_ref())
    {
        serde_json::to_value(existing).unwrap_or_else(|_| {
            json!({
                "license_id": "custom-review",
                "commercial_use": "custom_review",
                "redistribution": "restricted",
                "attribution_required": true
            })
        })
    } else {
        let inferred_id =
            crate::licensing::infer_family_license_from_text(family).unwrap_or("custom-review");
        let meta = crate::licensing::canonical_license_meta(inferred_id);
        json!({
            "license_id": meta.id,
            "commercial_use": meta.commercial_use,
            "redistribution": meta.redistribution,
            "attribution_required": meta.attribution_required
        })
    };
    doc.insert("licensing".to_string(), lic_val);
    Value::Object(doc)
}

fn gh_authenticated() -> bool {
    Command::new("gh")
        .args(["auth", "status"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn submit_via_gh_pr(family: &str, json_text: &str) -> Result<String, String> {
    let seq = PR_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp =
        std::env::temp_dir().join(format!("locaility-profile-pr-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("cannot create staging dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700));
    }
    let result = (|| -> Result<String, String> {
        let fork = Command::new("gh")
            .args(["repo", "fork", DEFAULT_PROFILES_REPO, "--clone=false"])
            .output()
            .map_err(|e| format!("gh fork failed: {e}"))?;
        if !fork.status.success() {
            let err = String::from_utf8_lossy(&fork.stderr);
            if !err.to_ascii_lowercase().contains("already exists") {
                return Err(format!("gh repo fork failed: {}", err.trim()));
            }
        }
        let me = Command::new("gh")
            .args(["api", "user", "--jq", ".login"])
            .output()
            .map_err(|e| format!("gh api user failed: {e}"))?;
        if !me.status.success() {
            return Err("cannot determine GitHub login via gh".to_string());
        }
        let login = String::from_utf8_lossy(&me.stdout).trim().to_string();
        let repo_dir = tmp.join("repo");
        let clone = Command::new("gh")
            .args([
                "repo",
                "clone",
                &format!("{login}/locaility-profiles"),
                repo_dir.to_str().unwrap_or("repo"),
                "--",
                "--depth=1",
            ])
            .output()
            .map_err(|e| format!("gh repo clone failed: {e}"))?;
        if !clone.status.success() {
            return Err(format!(
                "gh repo clone failed: {}",
                String::from_utf8_lossy(&clone.stderr).trim()
            ));
        }
        let branch = format!("profile/{family}");
        let rel_path = format!("families/local/{family}.json");
        let dest = repo_dir.join(&rel_path);
        fs::create_dir_all(dest.parent().unwrap_or(&repo_dir))
            .map_err(|e| format!("mkdir failed: {e}"))?;
        fs::write(&dest, json_text).map_err(|e| format!("write failed: {e}"))?;

        for args in [
            vec!["checkout", "-B", branch.as_str()],
            vec!["add", rel_path.as_str()],
            vec!["commit", "-m", "feat(profiles): add local family profile"],
            vec!["push", "-u", "origin", branch.as_str()],
        ] {
            let out = Command::new("git")
                .current_dir(&repo_dir)
                .args(&args)
                .output()
                .map_err(|e| format!("git {} failed: {e}", args[0]))?;
            if !out.status.success() {
                return Err(format!(
                    "git {} failed: {}",
                    args[0],
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        let pr = Command::new("gh")
            .current_dir(&repo_dir)
            .args([
                "pr",
                "create",
                "--repo",
                DEFAULT_PROFILES_REPO,
                "--head",
                &format!("{login}:{branch}"),
                "--draft",
                "--title",
                &format!("feat(profiles): add local family {family}"),
                "--body",
                "Opt-in scrubbed local model family profile generated by `locaility profile contribute`.",
            ])
            .output()
            .map_err(|e| format!("gh pr create failed: {e}"))?;
        if !pr.status.success() {
            return Err(format!(
                "gh pr create failed: {}",
                String::from_utf8_lossy(&pr.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&pr.stdout).trim().to_string())
    })();
    let _ = fs::remove_dir_all(&tmp);
    result
}

/// CLI entry point for `locaility profile contribute <MODEL> ...`.
pub fn cmd_contribute(argv: &[String], state_dir: &Path) -> i32 {
    let mut model: Option<String> = None;
    let mut family_arg: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut no_pr = false;
    let mut force = false;
    let mut yes = false;
    let mut json_out = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--family" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => family_arg = Some(v),
                Err(e) => {
                    eprintln!("locaility profile contribute: {e}");
                    return 2;
                }
            },
            "--out" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => out_path = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility profile contribute: {e}");
                    return 2;
                }
            },
            "--dry-run" => dry_run = true,
            "--no-pr" => no_pr = true,
            "--force" => force = true,
            "--yes" => yes = true,
            "--json" => json_out = true,
            "-h" | "--help" | "help" => {
                println!(
                    "usage: locaility profile contribute MODEL [--family SLUG] [--out PATH] [--dry-run] [--no-pr] [--force] [--yes] [--json]"
                );
                return 0;
            }
            other if other.starts_with('-') => {
                eprintln!("locaility profile contribute: unknown option '{other}'");
                return 2;
            }
            _ => model = Some(argv[i].clone()),
        }
        i += 1;
    }

    let Some(model) = model else {
        eprintln!("locaility profile contribute: MODEL is required");
        return 2;
    };

    let cfg = Config::load(&state_dir.join("config.json")).unwrap_or_default();
    let spec = cfg.models.get(&model);
    let api_model = spec.and_then(|s| s.api_model.as_deref());
    let source = spec.and_then(|s| s.source.as_deref());
    let catalog = Catalog::load(Some(state_dir));

    if !force {
        if let Some(existing) = catalog.has_non_wildcard_family(&model, api_model, source) {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "already_covered": true,
                        "family": existing,
                        "model": model,
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!(
                    "Model '{model}' is already covered by family '{existing}'. \
                     Use 'locaility profile calibrate {model}' for local hardware tuning."
                );
            }
            return 0;
        }
    }

    let family = family_arg
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| derive_family_slug(&model, source));
    if let Err(e) = validate_family_slug(&family) {
        eprintln!("locaility profile contribute: {e}");
        return 2;
    }
    let pattern = format!("{family}*");
    if let Err(e) = validate_glob_pattern(&pattern) {
        eprintln!("locaility profile contribute: {e}");
        return 2;
    }

    let mut probe = if dry_run {
        LocalProbeResult::default()
    } else {
        probe_local_gateway_best_effort(&cfg, &model)
    };
    let telemetry = read_model_telemetry(&state_dir.join("locaility.db"), &model);
    if telemetry.tg_tok_s.is_some() {
        probe.measured_tg_tok_s = telemetry.tg_tok_s;
        probe.sample_count = u32::try_from(telemetry.sample_count.max(1)).unwrap_or(1);
    }

    let hw = hardware::detect(None);
    let bracket = classify_hardware_bracket(&hw);
    let date = clock::utc_today_iso();
    let doc = synthesize_family_doc(&family, vec![pattern], &probe, bracket, &date);

    let host = speed_export::local_hostname();
    let extra = speed_export::load_extra_patterns();
    if let Err(e) = validate_family_submission(&doc, host.as_deref(), &extra) {
        eprintln!("locaility profile contribute: refusing to emit unsafe payload: {e}");
        return 1;
    }

    let formatted = serde_json::to_string_pretty(&doc).unwrap_or_default() + "\n";
    let dest_rel = format!("families/local/{family}.json");
    let web_url =
        format!("https://github.com/{DEFAULT_PROFILES_REPO}/new/main?filename={dest_rel}");

    if dry_run {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "dry_run": true,
                    "repo": DEFAULT_PROFILES_REPO,
                    "path": dest_rel,
                    "hardware_bracket": bracket,
                    "payload": doc,
                }))
                .unwrap_or_default()
            );
        } else {
            println!("Destination: {DEFAULT_PROFILES_REPO} -> {dest_rel}");
            println!("{formatted}");
            println!("Dry run only. Nothing written or submitted.");
        }
        return 0;
    }

    if !json_out {
        println!("Destination: {DEFAULT_PROFILES_REPO} -> {dest_rel}");
        println!("{formatted}");
    }

    if let Some(target_file) = out_path {
        if let Err(e) = kit::atomic_write(&target_file, formatted.as_bytes(), None) {
            eprintln!("locaility profile contribute: {e}");
            return 1;
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "written": target_file,
                    "web_url": web_url,
                    "payload": doc,
                }))
                .unwrap_or_default()
            );
        } else {
            println!("Wrote scrubbed profile to {}", target_file.display());
            println!("Submit manually at: {web_url}");
        }
        return 0;
    }

    if no_pr {
        let export_path = state_dir
            .join("exports")
            .join(format!("profile-{family}.json"));
        if let Some(p) = export_path.parent() {
            let _ = fs::create_dir_all(p);
        }
        if let Err(e) = kit::atomic_write(&export_path, formatted.as_bytes(), None) {
            eprintln!("locaility profile contribute: {e}");
            return 1;
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "written": export_path,
                    "web_url": web_url,
                    "payload": doc,
                }))
                .unwrap_or_default()
            );
        } else {
            println!("Wrote scrubbed profile to {}", export_path.display());
            println!("Submit manually at: {web_url}");
        }
        return 0;
    }

    if !yes {
        if !io::stdin().is_terminal() {
            eprintln!(
                "locaility profile contribute: non-interactive stdin requires --yes, --no-pr, or --dry-run"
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
        match submit_via_gh_pr(&family, &formatted) {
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
                eprintln!("locaility profile contribute: gh PR failed ({e}); saving locally");
            }
        }
    }

    let export_path = state_dir
        .join("exports")
        .join(format!("profile-{family}.json"));
    if let Some(p) = export_path.parent() {
        let _ = fs::create_dir_all(p);
    }
    if let Err(e) = kit::atomic_write(&export_path, formatted.as_bytes(), None) {
        eprintln!("locaility profile contribute: {e}");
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
        println!("Saved scrubbed profile to {}", export_path.display());
        println!("Open a PR in your browser: {web_url}");
    }
    0
}
