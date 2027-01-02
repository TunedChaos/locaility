// crates/locaility-domain/src/harness/verify_install.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local and CI harness health, CLI-template flag, and isolated sandbox-install
//! verification (`locaility harness verify`) plus `<state_dir>/weekly_verify.json`.

#[path = "verify_install_sandbox.rs"]
mod sandbox;
#[cfg(test)]
#[path = "verify_install_tests.rs"]
mod tests;

use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::cli_kit::load_config_json;
use crate::kit;

use super::install_timeout::{format_timeout_duration, kill_process_tree};
use super::{detect_all, load_harnesses, wire, HarnessEntry};

pub use sandbox::{cmd_verify, verify_harness_sandbox_install};

pub const WEEKLY_VERIFY_FILE: &str = "weekly_verify.json";

const CRASH_SIGNATURES: &[&str] = &[
    "Traceback (most recent",
    "ModuleNotFoundError:",
    "ImportError:",
    "AssertionError",
    "SyntaxError:",
    "ERR_MODULE_NOT_FOUND",
    "Cannot find module",
    "thread 'main' panicked",
    "panic:",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessVerifyRecord {
    pub id: String,
    pub mode: String,
    pub installed: bool,
    pub wired: bool,
    pub smoke_ok: bool,
    pub flags_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pty_status: Option<String>,
    pub auto_answered_prompts: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_flags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub duration_ms: u64,
}

impl HarnessVerifyRecord {
    pub fn passed(&self) -> bool {
        self.installed && self.wired && self.smoke_ok && self.flags_ok && self.error.is_none()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WeeklyVerifyReport {
    pub schema_version: u32,
    pub checked_at_epoch: u64,
    pub auto_trial_mode: String,
    pub harnesses_checked: usize,
    pub harnesses_passed: usize,
    pub harnesses_failed: Vec<String>,
    pub harness_records: Vec<HarnessVerifyRecord>,
    pub worthy_model_challengers: Vec<crate::finder::challengers::ChallengerCandidate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_model_trial: Option<crate::bench::verify::ModelTrialOutcome>,
}

pub fn has_runtime_crash_signature(output: &str) -> Option<String> {
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if CRASH_SIGNATURES.iter().any(|sig| trimmed.contains(sig)) {
            let capped: String = trimmed.chars().take(160).collect();
            return Some(capped);
        }
    }
    None
}

fn is_env_assignment_token(tok: &str) -> bool {
    let Some((key, _)) = tok.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && !key.starts_with('-')
        && key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn extract_template_cli_flags(template: &str) -> (String, Option<String>, Vec<String>) {
    let mut iter = template.split_whitespace().peekable();
    while let Some(&tok) = iter.peek() {
        if is_env_assignment_token(tok) {
            iter.next();
        } else {
            break;
        }
    }
    let Some(binary) = iter.next().map(str::to_string) else {
        return (String::new(), None, Vec::new());
    };
    let subcmd = match iter.peek().copied() {
        Some(next) if !next.starts_with('-') && !next.contains('{') => {
            iter.next();
            Some(next.to_string())
        }
        _ => None,
    };
    let mut flags: Vec<String> = Vec::new();
    for tok in iter {
        if tok == "--" {
            break;
        }
        if tok == "-" || !tok.starts_with('-') {
            continue;
        }
        let flag = tok.split_once('=').map_or(tok, |(f, _)| f);
        if flag.len() > 1 && !flags.iter().any(|existing| existing == flag) {
            flags.push(flag.to_string());
        }
    }
    (binary, subcmd, flags)
}

pub fn select_shard_indices(total: usize, shard_spec: &str) -> Result<Vec<usize>, String> {
    let Some((k_raw, n_raw)) = shard_spec.trim().split_once('/') else {
        return Err(format!("invalid --shard '{shard_spec}': expected K/N"));
    };
    let k: usize = k_raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid shard index in '{shard_spec}'"))?;
    let n: usize = n_raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid shard count in '{shard_spec}'"))?;
    if n == 0 || k == 0 || k > n {
        return Err(format!(
            "invalid --shard '{shard_spec}': require 1 <= K <= N"
        ));
    }
    Ok((0..total).filter(|idx| (idx % n) + 1 == k).collect())
}

fn contains_cli_flag(help_text: &str, flag: &str) -> bool {
    let is_prefix_boundary = |b: Option<char>| match b {
        None => true,
        Some(c) => c.is_whitespace() || matches!(c, '[' | '(' | '|' | ',' | '/' | '\'' | '"' | '`'),
    };
    let is_suffix_boundary = |b: Option<char>| match b {
        None => true,
        Some(c) => {
            c.is_whitespace()
                || matches!(
                    c,
                    ',' | '='
                        | '['
                        | '<'
                        | ')'
                        | ']'
                        | ':'
                        | ';'
                        | '.'
                        | '|'
                        | '/'
                        | '\''
                        | '"'
                        | '`'
                )
        }
    };
    for (idx, _) in help_text.match_indices(flag) {
        let prev = help_text[..idx].chars().next_back();
        let next = help_text[idx + flag.len()..].chars().next();
        if is_prefix_boundary(prev) && is_suffix_boundary(next) {
            return true;
        }
    }
    false
}

fn drain_reader<R: Read + Send + 'static>(mut reader: R) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut out = String::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.push_str(&String::from_utf8_lossy(&buf[..n])),
            }
        }
        let _ = tx.send(out);
    });
    rx
}

pub(super) fn run_binary_bounded(
    binary: &Path,
    args: &[&str],
    env_overrides: &[(String, OsString)],
    timeout: Duration,
) -> Result<(ExitStatus, String), String> {
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .env("NO_COLOR", "1")
        .env("CI", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env_overrides {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid isolates the child into its own process group before exec.
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setsid();
                Ok(())
            });
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", binary.display()))?;
    let out_rx = child
        .stdout
        .take()
        .ok_or_else(|| "missing stdout pipe".to_string())
        .map(drain_reader)?;
    let err_rx = child
        .stderr
        .take()
        .ok_or_else(|| "missing stderr pipe".to_string())
        .map(drain_reader)?;

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    kill_process_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "{} {} timed out after {}",
                        binary.display(),
                        args.join(" "),
                        format_timeout_duration(timeout)
                    ));
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(format!("wait error on {}: {e}", binary.display())),
        }
    };
    let stdout = out_rx
        .recv_timeout(Duration::from_millis(200))
        .unwrap_or_default();
    let stderr = err_rx
        .recv_timeout(Duration::from_millis(200))
        .unwrap_or_default();
    Ok((status, format!("{stdout}\n{stderr}")))
}

fn detect_click_default_subcommand(help_text: &str) -> Option<String> {
    for line in help_text.lines() {
        let Some(first) = line.split_whitespace().next() else {
            continue;
        };
        if let Some(cmd) = first.strip_suffix('*') {
            if !cmd.is_empty()
                && cmd
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Some(cmd.to_string());
            }
        }
    }
    None
}

pub fn verify_installed_harness(
    entry: &HarnessEntry,
    binary: &Path,
    gw_base: &str,
    env_overrides: &[(String, OsString)],
    timeout: Duration,
) -> HarnessVerifyRecord {
    let started = Instant::now();
    let home_override: Option<PathBuf> = env_overrides
        .iter()
        .find(|(k, _)| k == "HOME" || k == "USERPROFILE")
        .map(|(_, v)| PathBuf::from(v));

    if !binary.is_file() {
        return HarnessVerifyRecord {
            id: entry.id.clone(),
            mode: "installed_health".to_string(),
            installed: false,
            wired: false,
            smoke_ok: false,
            flags_ok: false,
            pty_status: None,
            auto_answered_prompts: 0,
            missing_flags: Vec::new(),
            error: Some(format!("binary not found: {}", binary.display())),
            duration_ms: started.elapsed().as_millis() as u64,
        };
    }

    let wired = wire::is_wired_with_home(entry, gw_base, home_override.as_deref());
    let mut error = (!wired).then(|| {
        format!(
            "config '{}' is not wired to gateway {gw_base}",
            entry.config_path
        )
    });

    let mut help_corpus = String::new();
    let smoke_ok = match run_binary_bounded(binary, &["--help"], env_overrides, timeout) {
        Ok((st, combined)) => {
            if let Some(crash) = has_runtime_crash_signature(&combined) {
                error = Some(format!("runtime crash on --help: {crash}"));
                false
            } else {
                let lower = combined.to_ascii_lowercase();
                let looks_like_help = lower.contains("usage")
                    || lower.contains("options")
                    || lower.contains("commands")
                    || combined.contains("--");
                help_corpus.push_str(&combined);
                if st.success() || looks_like_help {
                    true
                } else {
                    error = Some(format!("--help exited with {st}"));
                    false
                }
            }
        }
        Err(e) => {
            error = Some(e);
            false
        }
    };

    let (_bin_tok, subcmd, tpl_flags) = extract_template_cli_flags(&entry.run_template);
    let effective_subcmd = subcmd.or_else(|| detect_click_default_subcommand(&help_corpus));
    let mut subcmd_crash = false;
    if smoke_ok {
        if let Some(ref sub) = effective_subcmd {
            if let Ok((_st, sub_out)) =
                run_binary_bounded(binary, &[sub.as_str(), "--help"], env_overrides, timeout)
            {
                if let Some(crash) = has_runtime_crash_signature(&sub_out) {
                    error = Some(format!("runtime crash on '{sub} --help': {crash}"));
                    subcmd_crash = true;
                } else {
                    help_corpus.push('\n');
                    help_corpus.push_str(&sub_out);
                }
            }
        }
    }

    let mut missing_flags = Vec::new();
    if smoke_ok && !subcmd_crash {
        for flag in &tpl_flags {
            // Hierarchical pydantic/hydra dotted overrides (e.g. --agent.model.name) are dynamic.
            if flag.starts_with("--") && flag.contains('.') {
                continue;
            }
            if !contains_cli_flag(&help_corpus, flag) {
                missing_flags.push(flag.clone());
            }
        }
    }
    let flags_ok = smoke_ok && !subcmd_crash && missing_flags.is_empty();
    if !missing_flags.is_empty() && error.is_none() {
        error = Some(format!(
            "template flag(s) missing from --help: {}",
            missing_flags.join(", ")
        ));
    }

    HarnessVerifyRecord {
        id: entry.id.clone(),
        mode: "installed_health".to_string(),
        installed: true,
        wired,
        smoke_ok: smoke_ok && !subcmd_crash,
        flags_ok,
        pty_status: None,
        auto_answered_prompts: 0,
        missing_flags,
        error,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

pub fn load_weekly_verify_report(state_dir: &Path) -> Option<WeeklyVerifyReport> {
    let raw = fs::read_to_string(state_dir.join(WEEKLY_VERIFY_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn print_weekly_verify_summary(state_dir: &Path) {
    let Some(rep) = load_weekly_verify_report(state_dir) else {
        return;
    };
    println!(
        "  weekly_verify: {}/{} harnesses healthy (auto_trial={}, worthy_models={})",
        rep.harnesses_passed,
        rep.harnesses_checked,
        rep.auto_trial_mode,
        rep.worthy_model_challengers.len()
    );
    if !rep.harnesses_failed.is_empty() {
        println!("  drift alert:   {}", rep.harnesses_failed.join(", "));
    }
}

pub fn run_weekly_ecosystem_pass(state_dir: &Path) -> Result<WeeklyVerifyReport, String> {
    let raw_cfg = load_config_json(state_dir);
    let auto_trial_mode = raw_cfg
        .pointer("/preferences/auto_trial")
        .and_then(|v| v.as_str())
        .unwrap_or("off")
        .to_string();
    let entries = load_harnesses(state_dir)?;
    let detected = detect_all(state_dir);
    let gw_base = wire::gateway_base_url(&raw_cfg);

    let mut records = Vec::new();
    for det in &detected {
        if !det.installed {
            continue;
        }
        let Some(ref bin) = det.binary else {
            continue;
        };
        let Some(entry) = entries.iter().find(|e| e.id == det.id) else {
            continue;
        };
        records.push(verify_installed_harness(
            entry,
            bin,
            &gw_base,
            &[],
            Duration::from_secs(15),
        ));
    }

    let quiet_idle = !cfg!(test) && crate::bench::verify::is_quiet_hours_now(state_dir);
    if quiet_idle && matches!(auto_trial_mode.as_str(), "harnesses" | "all") {
        if let Some(candidate) = entries.iter().find(|e| {
            !detected.iter().any(|d| d.id == e.id && d.installed)
                && e.effective_install_cmd().is_some()
                && super::prereqs::check_prereqs(Some(&e.id), &e.prereqs)
                    .missing
                    .is_empty()
        }) {
            records.push(verify_harness_sandbox_install(
                state_dir,
                candidate,
                Duration::from_secs(300),
            ));
        }
    }

    let worthy_models = crate::bench::verify::discover_worthy_challengers_cached(state_dir);
    let last_model_trial = if quiet_idle && auto_trial_mode == "all" && !worthy_models.is_empty() {
        crate::bench::verify::invoke_auto_trial_if_registered(state_dir, &worthy_models[0])
    } else {
        load_weekly_verify_report(state_dir).and_then(|prev| prev.last_model_trial)
    };

    let harnesses_checked = records.len();
    let harnesses_passed = records.iter().filter(|r| r.passed()).count();
    let harnesses_failed: Vec<String> = records
        .iter()
        .filter(|r| !r.passed())
        .map(|r| r.id.clone())
        .collect();

    let checked_at_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let report = WeeklyVerifyReport {
        schema_version: 1,
        checked_at_epoch,
        auto_trial_mode,
        harnesses_checked,
        harnesses_passed,
        harnesses_failed,
        harness_records: records,
        worthy_model_challengers: worthy_models,
        last_model_trial,
    };
    fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
    let encoded = serde_json::to_vec_pretty(&report)
        .map_err(|e| format!("encode {WEEKLY_VERIFY_FILE}: {e}"))?;
    kit::atomic_write(&state_dir.join(WEEKLY_VERIFY_FILE), &encoded, None)?;
    Ok(report)
}
