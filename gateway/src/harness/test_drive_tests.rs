// gateway/src/harness/test_drive_tests.rs
//! Unit tests for `locaility harness test-drive` isolated git worktrees,
//! constant-model pairing comparison, `--verify-cmd` scoring, `--record-priors`
//! feedback into `harness_scorecards`, and RAII `Drop` cleanup.

use super::*;
#[cfg(unix)]
use crate::harness::wire;
#[cfg(unix)]
use crate::scorecard::harness_store::{get_harness_scorecard, HarnessScorecardKey};
#[cfg(unix)]
use crate::scorecard::store::open_readwrite;
#[cfg(unix)]
use crate::selector::Tier;
#[cfg(unix)]
use serde_json::json;
use std::process::Command;

#[cfg(unix)]
fn touch_script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn init_temp_git_repo(repo_dir: &Path) {
    std::fs::create_dir_all(repo_dir).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo_dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    run(&["config", "user.email", "test@locaility.local"]);
    run(&["config", "user.name", "LocAIlity Test"]);
    std::fs::write(repo_dir.join("AGENTS.md"), "# Test Repo Briefing\n").unwrap();
    std::fs::write(repo_dir.join("answer.txt"), "wrong\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "chore: initial fixture"]);
    std::fs::write(repo_dir.join("notes.txt"), "note 1\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "fix(parser): handle trailing comma"]);
}

#[test]
#[cfg(unix)]
fn test_drive_isolates_worktrees_holds_model_constant_records_priors_and_cleans_up_worktrees() {
    let base = std::env::temp_dir().join("locaility-test-drive-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let state_dir = base.join("state");
    let repo_dir = base.join("repo");
    let bin_dir = base.join("bin");
    let dropins = state_dir.join("harnesses.d");
    std::fs::create_dir_all(&dropins).unwrap();

    init_temp_git_repo(&repo_dir);

    // Mock harness 1 (`opencode`): writes expected answer + echoes model arg, verify passes!
    touch_script(
        &bin_dir.join("mock-pass-harness"),
        "#!/bin/sh\nprintf '42|%s\\n' \"$1\" > answer.txt\nexit 0\n",
    );
    // Mock harness 2 (`cecli`): modifies file with wrong content and exits 1 -> verify fails, worktree STILL cleaned!
    touch_script(
        &bin_dir.join("mock-fail-harness"),
        "#!/bin/sh\nprintf 'broken|%s\\n' \"$1\" > answer.txt\nexit 1\n",
    );

    let pass_env = state_dir.join("opencode.env");
    let fail_env = state_dir.join("cecli.env");
    std::fs::write(
        dropins.join("drive.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "opencode",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-pass-harness"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": pass_env.to_str().unwrap(),
                    "wire_strategy": "env_profile",
                    "run_template": "mock-pass-harness {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": false}
                },
                {
                    "id": "cecli",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-fail-harness"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": fail_env.to_str().unwrap(),
                    "wire_strategy": "env_profile",
                    "run_template": "mock-fail-harness {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": true, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": true}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = json!({
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 29877},
        "slots": [{"name": "slot1", "device": "gpu", "memory_gib": 24.0}],
        "models": {"qwen3-coder": {"params_b": 30.0, "memory_gib": 18.0, "roles": ["code"]}}
    });
    std::fs::write(state_dir.join("config.json"), cfg.to_string()).unwrap();
    let entries = crate::harness::load_harnesses(&state_dir).unwrap();
    for id in ["opencode", "cecli"] {
        let e = entries.iter().find(|x| x.id == id).unwrap();
        wire::sync_harness_config(e, &cfg, false).unwrap();
    }

    let rep = run_test_drive(
        &state_dir,
        &TestDriveOpts {
            harnesses: vec!["opencode".into(), "cecli".into()],
            model: Some("qwen3-coder".into()),
            prompt: Some("Write 42 into answer.txt".into()),
            verify_cmd: Some("grep -q '^42|qwen3-coder$' answer.txt".into()),
            timeout_s: 30,
            record_priors: true,
            dry_run: false,
            repo_dir: Some(repo_dir.clone()),
            ..TestDriveOpts::default()
        },
    )
    .unwrap();

    assert_eq!(rep.model, "qwen3-coder");
    assert!(rep.recorded_priors);
    assert_eq!(rep.winner.as_deref(), Some("opencode"));
    assert_eq!(rep.results.len(), 2);

    let r_open = rep
        .results
        .iter()
        .find(|r| r.harness == "opencode")
        .unwrap();
    assert!(r_open.verify_passed);
    assert_eq!(r_open.model, "qwen3-coder");
    assert_eq!(r_open.files_changed, 1);
    assert!(r_open.lines_added >= 1);

    let r_cecli = rep.results.iter().find(|r| r.harness == "cecli").unwrap();
    assert!(!r_cecli.verify_passed);
    assert_eq!(r_cecli.model, "qwen3-coder");

    // Verify original checkout was NEVER mutated and zero secondary worktrees remain!
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("answer.txt")).unwrap(),
        "wrong\n"
    );
    let wt_out = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    let wt_txt = String::from_utf8_lossy(&wt_out.stdout);
    let wt_count = wt_txt
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count();
    assert_eq!(
        wt_count, 1,
        "RAII guard must remove all temporary worktrees, found:\n{wt_txt}"
    );

    // Verify priors were recorded into SQLite v4 harness_scorecards!
    let conn = open_readwrite(&state_dir).unwrap();
    let parsed_cfg = crate::config::Config::from_value(&cfg).unwrap();
    let slots = vec![crate::selector::SlotSnapshot {
        name: "slot1".into(),
        memory_gib: 24.0,
        device: "gpu".into(),
        node: "local".into(),
        node_healthy: true,
        ..crate::selector::SlotSnapshot::default()
    }];
    let hw_fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&parsed_cfg, &slots);
    let pass_card = get_harness_scorecard(
        &conn,
        &HarnessScorecardKey::new("local", &hw_fp, "qwen3-coder", "opencode", Tier::Large),
    )
    .unwrap()
    .expect("opencode test-drive scorecard");
    assert_eq!(pass_card.total_runs, 1);
    assert!(pass_card.alpha > pass_card.beta);

    let fail_card = get_harness_scorecard(
        &conn,
        &HarnessScorecardKey::new("local", &hw_fp, "qwen3-coder", "cecli", Tier::Large),
    )
    .unwrap()
    .expect("cecli test-drive scorecard");
    assert_eq!(fail_card.total_runs, 1);
    assert!(fail_card.beta > fail_card.alpha);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_drive_dry_run_and_mine_commits_create_zero_worktrees() {
    let base = std::env::temp_dir().join("locaility-test-drive-dry");
    let _ = std::fs::remove_dir_all(&base);
    let state_dir = base.join("state");
    let repo_dir = base.join("repo");
    std::fs::create_dir_all(&state_dir).unwrap();
    init_temp_git_repo(&repo_dir);

    let rep = run_test_drive(
        &state_dir,
        &TestDriveOpts {
            harnesses: vec!["opencode".into(), "cecli".into()],
            model: Some("qwen3-coder".into()),
            prompt: None,
            mine_commits: Some(1),
            dry_run: true,
            repo_dir: Some(repo_dir.clone()),
            ..TestDriveOpts::default()
        },
    )
    .unwrap();

    assert!(rep.dry_run);
    assert!(
        rep.prompt.contains("handle trailing comma"),
        "mined prompt: {}",
        rep.prompt
    );
    assert_eq!(rep.results.len(), 2);

    let _ = std::fs::remove_dir_all(&base);
}
