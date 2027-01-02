// gateway/src/harness/test_drive.rs
//! Empirical local Model x Harness pairing benchmark (`locaility harness test-drive`)
//! running candidate harnesses against identical prompts and `AGENTS.md` inside
//! RAII-cleaned temporary `git worktree` checkouts.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli_kit::load_config_json;
use crate::clock::utc_compact_stamp;
use crate::config::Config;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::scorecard::harness_store::{record_harness_outcome, HarnessScorecardKey};
use crate::scorecard::store::open_readwrite;
use crate::selector::{self, BanditContext, PickRequest};

use super::bridge_verify::{
    run_closed_loop_if_applicable, snapshot_verifiable_files, BridgeVerifyMode,
    BridgeVerifyRoundReport,
};
use super::prereqs::{augmented_user_path, current_home_dir};
use super::recommend::walk_away_score;
use super::runner::{build_argv_and_env, static_slot_snapshots};
use super::{find_entry, load_catalog, load_harnesses, HarnessEntry};

#[cfg(test)]
#[path = "test_drive_tests.rs"]
mod tests;

#[derive(Debug, Clone)]
pub struct TestDriveOpts {
    pub harnesses: Vec<String>,
    pub model: Option<String>,
    pub prompt: Option<String>,
    pub mine_commits: Option<usize>,
    pub verify_cmd: Option<String>,
    pub timeout_s: u64,
    pub record_priors: bool,
    pub dry_run: bool,
    pub repo_dir: Option<PathBuf>,
    pub verify_bridge: BridgeVerifyMode,
    pub max_verify_rounds: Option<u32>,
}

impl Default for TestDriveOpts {
    fn default() -> Self {
        Self {
            harnesses: Vec::new(),
            model: None,
            prompt: None,
            mine_commits: None,
            verify_cmd: None,
            timeout_s: 300,
            record_priors: false,
            dry_run: false,
            repo_dir: None,
            verify_bridge: BridgeVerifyMode::Auto,
            max_verify_rounds: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessDriveResult {
    pub harness: String,
    pub model: String,
    pub harness_exit_code: i32,
    pub verify_passed: bool,
    pub duration_ms: u64,
    pub files_changed: usize,
    pub lines_added: usize,
    pub lines_deleted: usize,
    pub walk_away_score: u8,
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bridge_verification: Vec<BridgeVerifyRoundReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestDriveReport {
    pub model: String,
    pub prompt: String,
    pub repo_dir: String,
    pub dry_run: bool,
    pub recorded_priors: bool,
    pub winner: Option<String>,
    pub results: Vec<HarnessDriveResult>,
}

struct WorktreeGuard {
    repo_dir: PathBuf,
    root_dir: PathBuf,
    worktrees: Vec<PathBuf>,
}

impl WorktreeGuard {
    fn new(repo_dir: PathBuf) -> Result<Self, String> {
        let root_dir = std::env::temp_dir().join(format!(
            "locaility-test-drive-{}-{}",
            utc_compact_stamp(),
            std::process::id()
        ));
        fs::create_dir_all(&root_dir).map_err(|e| {
            format!(
                "cannot create temp worktree root {}: {e}",
                root_dir.display()
            )
        })?;
        Ok(Self {
            repo_dir,
            root_dir,
            worktrees: Vec::new(),
        })
    }

    fn create_for(&mut self, harness_id: &str) -> Result<PathBuf, String> {
        let safe_id: String = harness_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let wt_path = self.root_dir.join(safe_id);
        let out = Command::new("git")
            .args(["worktree", "add", "--detach"])
            .arg(&wt_path)
            .arg("HEAD")
            .current_dir(&self.repo_dir)
            .output()
            .map_err(|e| format!("cannot invoke git worktree add: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let src_agents = self.repo_dir.join("AGENTS.md");
        if src_agents.is_file() {
            let _ = fs::copy(&src_agents, wt_path.join("AGENTS.md"));
        }
        self.worktrees.push(wt_path.clone());
        Ok(wt_path)
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        for wt in self.worktrees.drain(..) {
            let _ = Command::new("git")
                .args(["worktree", "remove", "--force"])
                .arg(&wt)
                .current_dir(&self.repo_dir)
                .output();
            let _ = fs::remove_dir_all(&wt);
        }
        let _ = Command::new("git")
            .args(["worktree", "prune"])
            .current_dir(&self.repo_dir)
            .output();
        let _ = fs::remove_dir_all(&self.root_dir);
    }
}

fn wait_with_timeout(mut child: Child, timeout: Duration) -> Result<i32, String> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.code().unwrap_or(1)),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("timed out after {}s", timeout.as_secs()));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("wait error: {e}")),
        }
    }
}

fn resolve_prompt(repo_dir: &Path, opts: &TestDriveOpts) -> Result<String, String> {
    if let Some(p) = opts
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(p.to_string());
    }
    if let Some(n) = opts.mine_commits.filter(|&c| c > 0) {
        let out = Command::new("git")
            .args(["log", "-n", &n.to_string(), "--pretty=format:%s"])
            .current_dir(repo_dir)
            .output()
            .map_err(|e| format!("cannot run git log for --mine-commits: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git log failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let subjects: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !subjects.is_empty() {
            return Ok(format!(
                "Inspect and verify recent repository task(s): {}",
                subjects.join("; ")
            ));
        }
    }
    Err("test-drive requires --prompt <TEXT> or --mine-commits <N>".to_string())
}

fn resolve_constant_model(state_dir: &Path, raw_cfg: &Value, explicit: Option<&str>) -> String {
    if let Some(m) = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
    {
        return m.to_string();
    }
    let mut cfg = Config::from_value(raw_cfg).unwrap_or_default();
    cfg.source_path = Some(state_dir.join("config.json"));
    let slots = static_slot_snapshots(&cfg);
    let req = PickRequest {
        task: Some("code".to_string()),
        require_downloaded: false,
        ..PickRequest::default()
    };
    let bctx = BanditContext {
        state_dir: Some(state_dir.to_path_buf()),
        ..BanditContext::default()
    };
    selector::select_model_with_bandit(&cfg, &slots, &|_| true, &req, &bctx)
        .map(|p| p.model)
        .or_else(|_| cfg.default_model.ok_or(()))
        .unwrap_or_else(|_| "auto:code".to_string())
}

fn measure_diff_churn(wt_path: &Path) -> (usize, usize, usize) {
    let mut files = 0usize;
    let mut added = 0usize;
    let mut deleted = 0usize;
    if let Ok(out) = Command::new("git")
        .args(["diff", "--numstat", "HEAD"])
        .current_dir(wt_path)
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut parts = line.split_whitespace();
            let Some(a) = parts.next() else { continue };
            let Some(d) = parts.next() else { continue };
            if parts.next().is_some() {
                files += 1;
                added += a.parse::<usize>().unwrap_or(0);
                deleted += d.parse::<usize>().unwrap_or(0);
            }
        }
    }
    if let Ok(out) = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(wt_path)
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.starts_with("?? ") {
                files += 1;
            }
        }
    }
    (files, added, deleted)
}

fn run_verify_command(wt_path: &Path, verify_cmd: &str, timeout: Duration) -> bool {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", verify_cmd]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", verify_cmd]);
        c
    };
    cmd.current_dir(wt_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(child) => wait_with_timeout(child, timeout) == Ok(0),
        Err(_) => false,
    }
}

pub fn run_test_drive(state_dir: &Path, opts: &TestDriveOpts) -> Result<TestDriveReport, String> {
    if opts.harnesses.is_empty() || opts.harnesses.len() > 4 {
        return Err("test-drive requires 1 to 4 comma-separated harness IDs".to_string());
    }
    let repo_dir = match &opts.repo_dir {
        Some(p) => p.clone(),
        None => std::env::current_dir().map_err(|e| format!("cannot read cwd: {e}"))?,
    };
    let git_chk = Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(&repo_dir)
        .output()
        .map_err(|e| format!("cannot execute git: {e}"))?;
    if !git_chk.status.success() {
        return Err(format!("{} is not a git repository", repo_dir.display()));
    }

    let catalog = load_catalog(state_dir)?;
    let entries = load_harnesses(state_dir)?;
    let mut chosen_entries: Vec<HarnessEntry> = Vec::with_capacity(opts.harnesses.len());
    for raw_id in &opts.harnesses {
        let id = raw_id.trim();
        if let Some(g) = catalog.graveyard.iter().find(|g| g.matches_query(id)) {
            return Err(format!(
                "'{}' is in the harness graveyard ({}): {}",
                g.id, g.status, g.reason
            ));
        }
        let e = find_entry(&entries, id)?;
        chosen_entries.push(e.clone());
    }

    let prompt = resolve_prompt(&repo_dir, opts)?;
    let raw_cfg = load_config_json(state_dir);
    let model = resolve_constant_model(state_dir, &raw_cfg, opts.model.as_deref());

    if opts.dry_run {
        let mut results = Vec::with_capacity(chosen_entries.len());
        for entry in &chosen_entries {
            let (exe, args, _) = build_argv_and_env(entry, &model, &prompt, false, &raw_cfg, None)?;
            let mut argv = vec![exe.display().to_string()];
            argv.extend(args);
            results.push(HarnessDriveResult {
                harness: entry.id.clone(),
                model: model.clone(),
                harness_exit_code: 0,
                verify_passed: false,
                duration_ms: 0,
                files_changed: 0,
                lines_added: 0,
                lines_deleted: 0,
                walk_away_score: walk_away_score(entry),
                argv,
                bridge_verification: Vec::new(),
                error: None,
            });
        }
        return Ok(TestDriveReport {
            model,
            prompt,
            repo_dir: repo_dir.display().to_string(),
            dry_run: true,
            recorded_priors: false,
            winner: None,
            results,
        });
    }

    let mut guard = WorktreeGuard::new(repo_dir.clone())?;
    let aug_path = augmented_user_path(current_home_dir().as_deref());
    let timeout = Duration::from_secs(opts.timeout_s.max(1));
    let mut parsed_cfg = Config::from_value(&raw_cfg).unwrap_or_default();
    parsed_cfg.source_path = Some(state_dir.join("config.json"));
    let slots = static_slot_snapshots(&parsed_cfg);
    let hw_fp = local_hardware_fingerprint(&parsed_cfg, &slots);
    let (target_tier, _) = selector::task_target_tier("code");

    let mut results = Vec::with_capacity(chosen_entries.len());
    for entry in &chosen_entries {
        let wt_path = guard.create_for(&entry.id)?;
        let before_files = snapshot_verifiable_files(&wt_path);
        let (exe, args, env_map) =
            build_argv_and_env(entry, &model, &prompt, false, &raw_cfg, None)?;
        let mut argv = vec![exe.display().to_string()];
        argv.extend(args.clone());

        let mut cmd = Command::new(&exe);
        cmd.args(&args)
            .current_dir(&wt_path)
            .env("PATH", &aug_path)
            .envs(&env_map)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if entry.stdin_prompt {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let started = Instant::now();
        let (exit_code, run_err) = match cmd.spawn() {
            Ok(mut child) => {
                if entry.stdin_prompt {
                    if let Some(mut sin) = child.stdin.take() {
                        let _ = sin.write_all(prompt.as_bytes());
                    }
                }
                match wait_with_timeout(child, timeout) {
                    Ok(c) => (c, None),
                    Err(e) => (124, Some(e)),
                }
            }
            Err(e) => (127, Some(format!("spawn failed: {e}"))),
        };
        let mut bridge_verification = Vec::new();
        let verify_passed = match opts.verify_cmd.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(vcmd) => run_verify_command(&wt_path, vcmd, timeout),
            None if exit_code == 0 => {
                let verify_out = run_closed_loop_if_applicable(
                    state_dir,
                    &raw_cfg,
                    &parsed_cfg,
                    entry,
                    &model,
                    &prompt,
                    &wt_path,
                    &before_files,
                    true,
                    false,
                    opts.verify_bridge,
                    opts.max_verify_rounds.unwrap_or(3).clamp(1, 5),
                    None,
                );
                bridge_verification = verify_out.rounds;
                verify_out.final_passed
            }
            None => false,
        };
        let dur_ms = started.elapsed().as_millis() as u64;
        let (files_changed, lines_added, lines_deleted) = measure_diff_churn(&wt_path);

        if opts.record_priors {
            let fa = crate::facets::extract::extract_prompt_facets(&prompt, None, None);
            let used_bridge = bridge_verification
                .last()
                .map(|r| r.bridge_id.as_str())
                .or_else(|| fa.bridge_hints.first().map(String::as_str))
                .unwrap_or("");
            if let Ok(conn) = open_readwrite(state_dir) {
                let dev = slots
                    .iter()
                    .find(|s| s.norm_node() == "local")
                    .map_or("gpu", |s| s.device.as_str());
                let wh_opt = crate::bandit_rightsize::live_node_watts(Some(&conn), "local", dev)
                    .map(|w| (w * (dur_ms as f64 / 3_600_000.0)).max(0.0));
                let key = HarnessScorecardKey::new("local", &hw_fp, &model, &entry.id, target_tier);
                let _ = record_harness_outcome(
                    &conn,
                    &key,
                    verify_passed,
                    !verify_passed,
                    Some(dur_ms as f64),
                    None,
                    wh_opt,
                    parsed_cfg.router.ewma_alpha,
                );
                if fa.primary_facet.as_str() != "general" {
                    let _ = crate::scorecard::joint_arm_store::record_joint_arm_lineage_outcome(
                        &conn,
                        "local",
                        &hw_fp,
                        &model,
                        &entry.id,
                        used_bridge,
                        Some(fa.primary_facet.as_str()),
                        target_tier,
                        verify_passed,
                        !verify_passed,
                        Some(dur_ms as f64),
                        None,
                        wh_opt,
                        parsed_cfg.router.ewma_alpha,
                    );
                }
                crate::scorecard::cache::invalidate_state_dir(state_dir);
            }
        }

        results.push(HarnessDriveResult {
            harness: entry.id.clone(),
            model: model.clone(),
            harness_exit_code: exit_code,
            verify_passed,
            duration_ms: dur_ms,
            files_changed,
            lines_added,
            lines_deleted,
            walk_away_score: walk_away_score(entry),
            argv,
            bridge_verification,
            error: run_err,
        });
    }

    let winner = results
        .iter()
        .filter(|r| r.verify_passed)
        .min_by(|a, b| {
            a.duration_ms
                .cmp(&b.duration_ms)
                .then_with(|| b.walk_away_score.cmp(&a.walk_away_score))
        })
        .map(|r| r.harness.clone());

    Ok(TestDriveReport {
        model,
        prompt,
        repo_dir: repo_dir.display().to_string(),
        dry_run: false,
        recorded_priors: opts.record_priors,
        winner,
        results,
    })
}
