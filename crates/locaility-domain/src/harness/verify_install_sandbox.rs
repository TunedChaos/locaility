// crates/locaility-domain/src/harness/verify_install_sandbox.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated RAII sandbox PTY installer trial (`verify_harness_sandbox_install`)
//! and `locaility harness verify` CLI driver.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::cli_kit::{load_config_json, take_opt_val};

use super::super::cli::confirm;
use super::super::install_timeout::effective_install_timeout;
use super::super::prereqs::{augmented_user_path, check_prereqs, current_home_dir};
use super::super::pty_session::{InstallSessionManager, SessionStatus, StartSessionOpts};
use super::super::{detect_all, wire, HarnessEntry, HarnessTier};
use super::{select_shard_indices, verify_installed_harness, HarnessVerifyRecord};

static SANDBOX_SEQ: AtomicU64 = AtomicU64::new(1);

const VERIFY_USAGE: &str = "usage: locaility harness verify [options]

Options:
  --harness ID[,ID2]     verify specific harness id(s)
  --tier TIER            filter by tier (recommended | verified | community)
  --shard K/N            verify 1-indexed shard K of N (e.g. 1/4..4/4 in CI)
  --sandbox-install      run full isolated temp-HOME PTY install + wire + smoke test
  --yes                  approve --sandbox-install downloads without interactive prompt
  --timeout SECS         per-harness timeout in seconds (default: 20s health, 900s install)
  --json                 emit machine-readable JSON report";

struct SandboxGuard(PathBuf);

impl SandboxGuard {
    fn new(harness_id: &str) -> Result<Self, String> {
        let seq = SANDBOX_SEQ.fetch_add(1, Ordering::Relaxed);
        let safe_id: String = harness_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let dir = env::temp_dir().join(format!(
            "locaility-sbx-verify-{safe_id}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| format!("create sandbox dir: {e}"))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for SandboxGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_dir_shallow(src: &Path, dst: &Path) {
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    let _ = fs::create_dir_all(dst);
    for ent in entries.flatten() {
        let p = ent.path();
        if p.is_file() {
            let _ = fs::copy(&p, dst.join(ent.file_name()));
        }
    }
}

fn build_masked_host_path(
    host_path: &OsString,
    mask_root: &Path,
    target_bins: &[String],
    sandbox_bins: &[PathBuf],
) -> OsString {
    let mut path_entries: Vec<PathBuf> = sandbox_bins.to_vec();
    for (idx, host_dir) in env::split_paths(host_path).enumerate() {
        if !host_dir.is_dir() {
            continue;
        }
        let has_target = target_bins.iter().any(|b| {
            host_dir.join(b).is_file()
                || (cfg!(windows) && host_dir.join(format!("{b}.exe")).is_file())
        });
        if !has_target {
            path_entries.push(host_dir);
            continue;
        }
        #[cfg(unix)]
        {
            let masked_dir = mask_root.join(format!("d{idx}"));
            if fs::create_dir_all(&masked_dir).is_ok() {
                if let Ok(rd) = fs::read_dir(&host_dir) {
                    for ent in rd.flatten() {
                        let name = ent.file_name();
                        let name_str = name.to_string_lossy();
                        if target_bins.iter().any(|b| b == name_str.as_ref()) {
                            continue;
                        }
                        let _ = std::os::unix::fs::symlink(ent.path(), masked_dir.join(&name));
                    }
                }
                path_entries.push(masked_dir);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (idx, mask_root);
            path_entries.push(host_dir);
        }
    }
    env::join_paths(path_entries).unwrap_or_else(|_| host_path.clone())
}

fn sandbox_bin_dirs(entry: &HarnessEntry, sandbox_home: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![
        sandbox_home.join(".local").join("bin"),
        sandbox_home.join(".npm-global").join("bin"),
        sandbox_home.join(".cargo").join("bin"),
        sandbox_home.join("go").join("bin"),
    ];
    for extra in &entry.extra_dirs {
        let expanded = wire::expand_home_with_override(extra, Some(sandbox_home));
        if !dirs.contains(&expanded) {
            dirs.push(expanded);
        }
    }
    dirs
}

fn find_sandbox_installed_binary(entry: &HarnessEntry, sandbox_home: &Path) -> Option<PathBuf> {
    let dirs = sandbox_bin_dirs(entry, sandbox_home);
    for bin in &entry.binaries {
        for dir in &dirs {
            let cand = dir.join(bin);
            if cand.is_file() {
                return Some(cand);
            }
            #[cfg(windows)]
            for ext in ["exe", "cmd", "bat"] {
                let win_cand = dir.join(format!("{bin}.{ext}"));
                if win_cand.is_file() {
                    return Some(win_cand);
                }
            }
        }
    }
    None
}

pub fn verify_harness_sandbox_install(
    state_dir: &Path,
    entry: &HarnessEntry,
    timeout: Duration,
) -> HarnessVerifyRecord {
    let started = Instant::now();
    let prereq_rep = check_prereqs(Some(&entry.id), &entry.prereqs);
    if !prereq_rep.missing.is_empty() {
        return HarnessVerifyRecord {
            id: entry.id.clone(),
            mode: "sandbox_install".to_string(),
            installed: false,
            wired: false,
            smoke_ok: false,
            flags_ok: false,
            pty_status: Some("skipped_prereqs".to_string()),
            auto_answered_prompts: 0,
            missing_flags: Vec::new(),
            error: Some(format!(
                "missing host prerequisite(s): {}",
                prereq_rep.missing.join(", ")
            )),
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    let guard = match SandboxGuard::new(&entry.id) {
        Ok(g) => g,
        Err(e) => {
            return HarnessVerifyRecord {
                id: entry.id.clone(),
                mode: "sandbox_install".to_string(),
                installed: false,
                wired: false,
                smoke_ok: false,
                flags_ok: false,
                pty_status: None,
                auto_answered_prompts: 0,
                missing_flags: Vec::new(),
                error: Some(e),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let sbx_home = guard.path().join("home");
    let sbx_state = guard.path().join("state");
    let mask_root = guard.path().join("masked-path");
    let sbx_bins = sandbox_bin_dirs(entry, &sbx_home);
    for d in &sbx_bins {
        let _ = fs::create_dir_all(d);
    }
    let _ = fs::create_dir_all(&sbx_state);
    let _ = fs::create_dir_all(&mask_root);

    if state_dir.join("config.json").is_file() {
        let _ = fs::copy(state_dir.join("config.json"), sbx_state.join("config.json"));
    } else {
        let _ = fs::write(
            sbx_state.join("config.json"),
            b"{\"gateway\":{\"host\":\"127.0.0.1\",\"port\":18765},\"models\":{\"local-default\":{}}}\n",
        );
    }
    if state_dir.join("kit-root").is_file() {
        let _ = fs::copy(state_dir.join("kit-root"), sbx_state.join("kit-root"));
    }
    if state_dir.join("harnesses.d").is_dir() {
        copy_dir_shallow(
            &state_dir.join("harnesses.d"),
            &sbx_state.join("harnesses.d"),
        );
    }

    let host_home = current_home_dir();
    let host_aug_path = augmented_user_path(host_home.as_deref());
    let masked_path =
        build_masked_host_path(&host_aug_path, &mask_root, &entry.binaries, &sbx_bins);

    let mut env_overrides: Vec<(String, OsString)> = vec![
        ("HOME".into(), sbx_home.as_os_str().to_os_string()),
        ("USERPROFILE".into(), sbx_home.as_os_str().to_os_string()),
        ("PATH".into(), masked_path),
        (
            "XDG_CONFIG_HOME".into(),
            sbx_home.join(".config").into_os_string(),
        ),
        (
            "XDG_DATA_HOME".into(),
            sbx_home.join(".local").join("share").into_os_string(),
        ),
        (
            "XDG_CACHE_HOME".into(),
            sbx_home.join(".cache").into_os_string(),
        ),
        (
            "NPM_CONFIG_PREFIX".into(),
            sbx_home.join(".npm-global").into_os_string(),
        ),
        (
            "UV_TOOL_DIR".into(),
            sbx_home.join(".uv").join("tools").into_os_string(),
        ),
        (
            "UV_TOOL_BIN_DIR".into(),
            sbx_home.join(".local").join("bin").into_os_string(),
        ),
        (
            "CARGO_INSTALL_ROOT".into(),
            sbx_home.join(".cargo").into_os_string(),
        ),
        (
            "GOBIN".into(),
            sbx_home.join("go").join("bin").into_os_string(),
        ),
        (
            "LOCAILITY_STATE_DIR".into(),
            sbx_state.as_os_str().to_os_string(),
        ),
    ];
    if let Some(ref hh) = host_home {
        let rustup = hh.join(".rustup");
        if rustup.is_dir() && env::var_os("RUSTUP_HOME").is_none() {
            env_overrides.push(("RUSTUP_HOME".into(), rustup.into_os_string()));
        }
        let cargo_home = hh.join(".cargo");
        if cargo_home.is_dir() && env::var_os("CARGO_HOME").is_none() {
            env_overrides.push(("CARGO_HOME".into(), cargo_home.into_os_string()));
        }
    }

    let mgr = InstallSessionManager::new();
    let snap = match mgr.start_session_with_env(
        &sbx_state,
        StartSessionOpts {
            harness_id: entry.id.clone(),
            install_prereqs: false,
            auto_answer_routine: true,
            accept_license: true,
        },
        timeout,
        &env_overrides,
    ) {
        Ok(s) => s,
        Err(e) => {
            return HarnessVerifyRecord {
                id: entry.id.clone(),
                mode: "sandbox_install".to_string(),
                installed: false,
                wired: false,
                smoke_ok: false,
                flags_ok: false,
                pty_status: Some("failed_to_start".to_string()),
                auto_answered_prompts: 0,
                missing_flags: Vec::new(),
                error: Some(e),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };

    let final_snap;
    let mut awaiting_ticks = 0u32;
    loop {
        match mgr.status(&snap.session_id, 0) {
            Ok(cur) => {
                if !cur.status.is_active() {
                    final_snap = cur;
                    break;
                }
                if cur.status == SessionStatus::AwaitingInput {
                    awaiting_ticks += 1;
                    if awaiting_ticks >= 40 {
                        let _ = mgr.cancel(&snap.session_id);
                        return HarnessVerifyRecord {
                            id: entry.id.clone(),
                            mode: "sandbox_install".to_string(),
                            installed: false,
                            wired: false,
                            smoke_ok: false,
                            flags_ok: false,
                            pty_status: Some("awaiting_unhandled_prompt".to_string()),
                            auto_answered_prompts: cur.auto_answers,
                            missing_flags: Vec::new(),
                            error: Some(format!(
                                "installer blocked awaiting interactive input: {:?}",
                                cur.prompt_state
                            )),
                            duration_ms: started.elapsed().as_millis() as u64,
                        };
                    }
                } else {
                    awaiting_ticks = 0;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                return HarnessVerifyRecord {
                    id: entry.id.clone(),
                    mode: "sandbox_install".to_string(),
                    installed: false,
                    wired: false,
                    smoke_ok: false,
                    flags_ok: false,
                    pty_status: Some("error".to_string()),
                    auto_answered_prompts: 0,
                    missing_flags: Vec::new(),
                    error: Some(e),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    let pty_label = match final_snap.status {
        SessionStatus::Succeeded => "succeeded",
        SessionStatus::Failed => "failed",
        SessionStatus::Cancelled => "cancelled",
        _ => "incomplete",
    }
    .to_string();

    if final_snap.status != SessionStatus::Succeeded {
        let tail: String = final_snap
            .chunks
            .iter()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|c| c.text.as_str())
            .collect::<String>()
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(180)
            .collect();
        let base_err = final_snap
            .error
            .unwrap_or_else(|| "sandbox PTY install failed".to_string());
        let err_msg = if tail.is_empty() {
            base_err
        } else {
            format!("{base_err} ({tail})")
        };
        return HarnessVerifyRecord {
            id: entry.id.clone(),
            mode: "sandbox_install".to_string(),
            installed: false,
            wired: false,
            smoke_ok: false,
            flags_ok: false,
            pty_status: Some(pty_label),
            auto_answered_prompts: final_snap.auto_answers,
            missing_flags: Vec::new(),
            error: Some(err_msg),
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    let Some(bin_path) = find_sandbox_installed_binary(entry, &sbx_home) else {
        return HarnessVerifyRecord {
            id: entry.id.clone(),
            mode: "sandbox_install".to_string(),
            installed: false,
            wired: false,
            smoke_ok: false,
            flags_ok: false,
            pty_status: Some(pty_label),
            auto_answered_prompts: final_snap.auto_answers,
            missing_flags: Vec::new(),
            error: Some(format!(
                "installer exited 0 but binary [{}] was not found in sandbox install dirs",
                entry.binaries.join(", ")
            )),
            duration_ms: started.elapsed().as_millis() as u64,
        };
    };

    let cfg = load_config_json(&sbx_state);
    let gw_base = wire::gateway_base_url(&cfg);
    let smoke_timeout = Duration::from_secs(30).min(timeout);
    let mut rec =
        verify_installed_harness(entry, &bin_path, &gw_base, &env_overrides, smoke_timeout);
    rec.mode = "sandbox_install".to_string();
    rec.pty_status = Some(pty_label);
    rec.auto_answered_prompts = final_snap.auto_answers;
    rec.duration_ms = started.elapsed().as_millis() as u64;
    if rec.error.is_none() {
        rec.error = final_snap.error;
    }
    rec
}

fn parse_tier(raw: &str) -> Option<HarnessTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "recommended" => Some(HarnessTier::Recommended),
        "verified" => Some(HarnessTier::Verified),
        "community" => Some(HarnessTier::Community),
        _ => None,
    }
}

pub fn cmd_verify(argv: &[String], entries: &[HarnessEntry], state_dir: &Path) -> i32 {
    let mut filter_ids: Vec<String> = Vec::new();
    let mut tier_filter: Option<HarnessTier> = None;
    let mut shard_spec: Option<String> = None;
    let mut sandbox_install = false;
    let mut yes = false;
    let mut timeout_secs: Option<u64> = None;
    let mut as_json = false;

    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "-h" | "--help" | "help" => {
                println!("{VERIFY_USAGE}");
                return 0;
            }
            "--harness" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => {
                    for id in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        filter_ids.push(id.to_string());
                    }
                }
                Err(e) => {
                    eprintln!("locaility harness verify: {e}");
                    return 2;
                }
            },
            "--tier" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match parse_tier(&v) {
                    Some(t) => tier_filter = Some(t),
                    None => {
                        eprintln!(
                            "locaility harness verify: invalid --tier '{v}' (expected recommended|verified|community)"
                        );
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility harness verify: {e}");
                    return 2;
                }
            },
            "--shard" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => shard_spec = Some(v),
                Err(e) => {
                    eprintln!("locaility harness verify: {e}");
                    return 2;
                }
            },
            "--timeout" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match v.parse::<u64>() {
                    Ok(s) if (5..=3600).contains(&s) => timeout_secs = Some(s),
                    _ => {
                        eprintln!("locaility harness verify: --timeout expects 5..=3600 seconds");
                        return 2;
                    }
                },
                Err(e) => {
                    eprintln!("locaility harness verify: {e}");
                    return 2;
                }
            },
            "--sandbox-install" => sandbox_install = true,
            "--yes" => yes = true,
            "--json" => as_json = true,
            other => {
                eprintln!("locaility harness verify: unknown option '{other}'\n{VERIFY_USAGE}");
                return 2;
            }
        }
        i += 1;
    }

    let mut targets: Vec<&HarnessEntry> = entries
        .iter()
        .filter(|e| {
            tier_filter.is_none_or(|t| e.tier == t)
                && (filter_ids.is_empty()
                    || filter_ids.iter().any(|id| id.eq_ignore_ascii_case(&e.id)))
        })
        .collect();

    if !filter_ids.is_empty() && targets.is_empty() {
        eprintln!(
            "locaility harness verify: unknown harness id(s): {}",
            filter_ids.join(", ")
        );
        return 2;
    }

    if let Some(ref spec) = shard_spec {
        match select_shard_indices(targets.len(), spec) {
            Ok(indices) => {
                targets = indices.into_iter().map(|idx| targets[idx]).collect();
            }
            Err(e) => {
                eprintln!("locaility harness verify: {e}");
                return 2;
            }
        }
    }

    if sandbox_install && !yes {
        let prompt = format!(
            "Run isolated temp-HOME sandbox install trials for {} harness(es)? (downloads upstream packages, cleans up temp dir)",
            targets.len()
        );
        if !confirm(&prompt) {
            eprintln!(
                "locaility harness verify: sandbox install declined; pass --yes to approve headlessly"
            );
            return 2;
        }
    }

    let cfg = load_config_json(state_dir);
    let gw_base = wire::gateway_base_url(&cfg);
    let detected = detect_all(state_dir);
    let per_timeout = timeout_secs.map(Duration::from_secs).unwrap_or_else(|| {
        if sandbox_install {
            effective_install_timeout()
        } else {
            Duration::from_secs(20)
        }
    });

    let mut records = Vec::new();
    for entry in &targets {
        if sandbox_install {
            records.push(verify_harness_sandbox_install(
                state_dir,
                entry,
                per_timeout,
            ));
        } else {
            let det = detected.iter().find(|d| d.id == entry.id);
            let Some(bin) = det.filter(|d| d.installed).and_then(|d| d.binary.as_ref()) else {
                if !filter_ids.is_empty() {
                    records.push(HarnessVerifyRecord {
                        id: entry.id.clone(),
                        mode: "installed_health".to_string(),
                        installed: false,
                        wired: false,
                        smoke_ok: false,
                        flags_ok: false,
                        pty_status: None,
                        auto_answered_prompts: 0,
                        missing_flags: Vec::new(),
                        error: Some("harness is not installed on host".to_string()),
                        duration_ms: 0,
                    });
                }
                continue;
            };
            records.push(verify_installed_harness(
                entry,
                bin,
                &gw_base,
                &[],
                per_timeout,
            ));
        }
    }

    let passed = records.iter().filter(|r| r.passed()).count();
    let failed: Vec<&str> = records
        .iter()
        .filter(|r| !r.passed())
        .map(|r| r.id.as_str())
        .collect();

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "mode": if sandbox_install { "sandbox_install" } else { "installed_health" },
                "shard": shard_spec,
                "checked": records.len(),
                "passed": passed,
                "failed": failed,
                "records": records,
            }))
            .unwrap_or_default()
        );
    } else if records.is_empty() {
        println!(
            "harness verify: 0 installed harnesses matched (pass --sandbox-install to test uninstalled installers)"
        );
    } else {
        println!("== Harness Verification ({}/{})", passed, records.len());
        for rec in &records {
            let status = if rec.passed() { "PASS" } else { "FAIL" };
            let detail = rec
                .error
                .as_deref()
                .unwrap_or("smoke + CLI flags + gateway wiring ok");
            println!(
                "  {:<18} {:<4} {:>5}ms  {}",
                rec.id, status, rec.duration_ms, detail
            );
        }
    }

    if failed.is_empty() {
        0
    } else {
        1
    }
}
