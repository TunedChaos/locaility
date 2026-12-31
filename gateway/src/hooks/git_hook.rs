// gateway/src/hooks/git_hook.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install, check, and remove the LocAIlity-managed POSIX Git `pre-push` hook
//! (`locaility hooks <install|check|remove> --platform git [--project DIR]`),
//! plus internal `locaility hook <drain-local|record-verify|pre-push-verify>`
//! execution helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::cli_kit::{load_config_json, take_opt_val};
use crate::kit;
use crate::setup::enforce::{bypass_hooks_env_active, resolve_hooks_policy, EnforcementLevel};
use crate::verify_receipt::{
    check_repo_verified_for_push, has_code_changes_against_base, record_explicit_receipt,
    resolve_git_toplevel, VerifyTier,
};

pub const MANAGED_MARKER: &str = "# locaility-managed-git-hook: pre-push";

const PRE_PUSH_SCRIPT: &str = r#"#!/bin/sh
# locaility-managed-git-hook: pre-push
# Verifies a matching passing local compile/test receipt for the current code
# tree (or runs the repository suite via llm-use run when missing or stale).

if [ "${LOCAILITY_BYPASS_HOOKS:-0}" = "1" ]; then
  exit 0
fi

saw_ref=0
has_non_delete=0
while read -r _local_ref local_sha _remote_ref _remote_sha; do
  [ -n "$local_sha" ] || continue
  saw_ref=1
  case "$local_sha" in
    0000000000000000000000000000000000000000*) ;;
    *) has_non_delete=1 ;;
  esac
done

if [ "$saw_ref" -eq 1 ] && [ "$has_non_delete" -eq 0 ]; then
  exit 0
fi

LOC_BIN=""
if command -v locaility >/dev/null 2>&1; then
  LOC_BIN="$(command -v locaility)"
elif [ -n "${HOME:-}" ] && [ -x "$HOME/.local/bin/locaility" ]; then
  LOC_BIN="$HOME/.local/bin/locaility"
fi

if [ -z "$LOC_BIN" ]; then
  echo "locaility pre-push: 'locaility' binary not found; skipping verification gate" >&2
  exit 0
fi

REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
exec "$LOC_BIN" hook pre-push-verify --project "$REPO_ROOT"
"#;

fn resolve_target_hook_path(
    project: Option<&Path>,
    out_path: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(out) = out_path {
        return Ok(out.to_path_buf());
    }
    let root = match project {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("cannot read current_dir: {e}"))?,
    };
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "'{}' is not a git repository (--platform git requires --project <git-repo> or running inside one)",
            root.display()
        ));
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let common = PathBuf::from(&raw);
    let git_dir = if common.is_absolute() {
        common
    } else {
        root.join(common)
    };
    Ok(git_dir.join("hooks").join("pre-push"))
}

fn is_managed_content(text: &str) -> bool {
    text.lines().any(|l| l.trim() == MANAGED_MARKER)
}

fn backup_hook(state_dir: &Path, hook_path: &Path) -> Result<PathBuf, String> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = state_dir.join("backups").join("hooks");
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let dest = dir.join(format!("git-pre-push.{ts}.bak"));
    fs::copy(hook_path, &dest)
        .map_err(|e| format!("cannot back up {}: {e}", hook_path.display()))?;
    Ok(dest)
}

#[cfg(unix)]
fn mark_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("cannot chmod 0755 {}: {e}", path.display()))
}

#[cfg(not(unix))]
fn mark_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

pub fn run_git_hook_action(
    project: Option<&Path>,
    out_path: Option<&Path>,
    state_dir: &Path,
    action: &str,
    dry_run: bool,
) -> Result<Value, String> {
    let target = resolve_target_hook_path(project, out_path)?;
    let existing = fs::read_to_string(&target).ok();
    let managed = existing.as_deref().is_some_and(is_managed_content);

    match action {
        "check" => {
            let status = if existing.as_deref() == Some(PRE_PUSH_SCRIPT) || managed {
                "ok"
            } else {
                "missing"
            };
            Ok(json!({
                "platform": "git",
                "path": target.display().to_string(),
                "status": status,
                "managed": managed,
            }))
        }
        "install" => {
            if existing.as_deref() == Some(PRE_PUSH_SCRIPT) {
                return Ok(json!({
                    "platform": "git",
                    "path": target.display().to_string(),
                    "action": "unchanged",
                    "dry_run": dry_run,
                }));
            }
            let verb = if existing.is_some() {
                "update"
            } else {
                "create"
            };
            let mut backup_str: Option<String> = None;
            if !dry_run {
                if existing.is_some() && !managed {
                    let bak = backup_hook(state_dir, &target)?;
                    backup_str = Some(bak.display().to_string());
                }
                kit::atomic_write(&target, PRE_PUSH_SCRIPT.as_bytes(), None)?;
                mark_executable(&target)?;
            }
            let mut out = json!({
                "platform": "git",
                "path": target.display().to_string(),
                "action": verb,
                "dry_run": dry_run,
            });
            if let Some(b) = backup_str {
                out["backup"] = json!(b);
            }
            Ok(out)
        }
        "remove" => {
            if existing.is_none() || !managed {
                return Ok(json!({
                    "platform": "git",
                    "path": target.display().to_string(),
                    "action": "unchanged",
                    "dry_run": dry_run,
                }));
            }
            if !dry_run {
                fs::remove_file(&target)
                    .map_err(|e| format!("cannot remove {}: {e}", target.display()))?;
            }
            Ok(json!({
                "platform": "git",
                "path": target.display().to_string(),
                "action": "remove",
                "dry_run": dry_run,
            }))
        }
        other => Err(format!("unknown action '{other}'")),
    }
}

pub fn append_git_cli_result(
    project: Option<&Path>,
    out_path: Option<&Path>,
    state_dir: &Path,
    action: &str,
    dry_run: bool,
    as_json: bool,
    results: &mut Vec<Value>,
) -> bool {
    match run_git_hook_action(project, out_path, state_dir, action, dry_run) {
        Ok(res) => {
            let ok = action != "check" || res["status"].as_str() == Some("ok");
            if !as_json {
                let verb = res
                    .get("status")
                    .or_else(|| res.get("action"))
                    .and_then(Value::as_str)
                    .unwrap_or("ok");
                let prefix = if dry_run && verb != "unchanged" && action != "check" {
                    format!("would {verb}")
                } else {
                    verb.to_string()
                };
                let pstr = res["path"].as_str().unwrap_or("");
                println!("  {prefix:<12} {:<12} {pstr}", "git");
            }
            results.push(res);
            ok
        }
        Err(e) => {
            if !as_json {
                eprintln!("  ERROR        {:<12} {e}", "git");
            }
            results.push(json!({"platform": "git", "status": "error", "error": e}));
            false
        }
    }
}

fn recommended_verify_argv(repo_root: &Path) -> Vec<String> {
    if repo_root.join("scripts/release-preflight.sh").is_file() {
        return vec![
            "bash".into(),
            "./scripts/release-preflight.sh".into(),
            "--base".into(),
            "origin/main".into(),
        ];
    }
    let pkg = repo_root.join("package.json");
    if pkg.is_file() {
        if let Ok(raw) = fs::read_to_string(&pkg) {
            if raw.contains("\"build:check\"") && raw.contains("\"validate\"") {
                return vec![
                    "sh".into(),
                    "-c".into(),
                    "npm run validate && npm test && npm run build:check".into(),
                ];
            }
        }
        return vec!["npm".into(), "test".into()];
    }
    if repo_root.join("gateway/Cargo.toml").is_file() {
        return vec![
            "cargo".into(),
            "test".into(),
            "--manifest-path".into(),
            "gateway/Cargo.toml".into(),
            "--locked".into(),
        ];
    }
    if repo_root.join("Cargo.toml").is_file() {
        return vec!["cargo".into(), "test".into(), "--locked".into()];
    }
    if repo_root.join("go.mod").is_file() {
        return vec!["go".into(), "test".into(), "./...".into()];
    }
    vec!["cargo".into(), "test".into()]
}

/// Dispatch helper events `drain-local`, `record-verify`, and `pre-push-verify`
/// invoked by `scripts/release-preflight.sh` and `.git/hooks/pre-push`.
pub fn try_run_hook_helper(argv: &[String], default_state_dir: &Path) -> Option<i32> {
    let sub = argv.first()?.as_str();
    if !matches!(sub, "drain-local" | "record-verify" | "pre-push-verify") {
        return None;
    }

    let mut state_dir = default_state_dir.to_path_buf();
    let mut project: Option<PathBuf> = None;
    let mut tier = VerifyTier::FullPreflight;

    let mut i = 1;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--state-dir" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => state_dir = PathBuf::from(v),
                Err(e) => {
                    eprintln!("locaility hook {sub}: {e}");
                    return Some(2);
                }
            },
            "--project" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => project = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("locaility hook {sub}: {e}");
                    return Some(2);
                }
            },
            "--tier" => match take_opt_val(argv, &mut i, inline, k) {
                Ok(v) => match VerifyTier::parse(&v) {
                    Some(t) => tier = t,
                    None => {
                        eprintln!(
                            "locaility hook {sub}: --tier must be incremental|full-preflight"
                        );
                        return Some(2);
                    }
                },
                Err(e) => {
                    eprintln!("locaility hook {sub}: {e}");
                    return Some(2);
                }
            },
            other => {
                eprintln!("locaility hook {sub}: unknown option '{other}'");
                return Some(2);
            }
        }
        i += 1;
    }

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("locaility hook {sub}: runtime error: {e}");
            return Some(1);
        }
    };

    match sub {
        "drain-local" => {
            let unloaded = rt.block_on(crate::cli_run_unload::drain_and_unload_local_for_run(
                &state_dir,
            ));
            println!("{}", json!({"status": "ok", "unloaded": unloaded}));
            Some(0)
        }
        "record-verify" => {
            let dir = project
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            match record_explicit_receipt(&state_dir, &dir, tier) {
                Ok(path) => {
                    println!(
                        "{}",
                        json!({"status": "ok", "tier": tier.as_str(), "receipt": path})
                    );
                    Some(0)
                }
                Err(e) => {
                    eprintln!("locaility hook record-verify: {e}");
                    Some(1)
                }
            }
        }
        "pre-push-verify" => {
            Some(rt.block_on(exec_pre_push_verify(&state_dir, project.as_deref())))
        }
        _ => None,
    }
}

async fn exec_pre_push_verify(state_dir: &Path, project: Option<&Path>) -> i32 {
    if bypass_hooks_env_active() {
        return 0;
    }
    let raw_cfg = load_config_json(state_dir);
    let policy = resolve_hooks_policy(&raw_cfg, None);
    if policy.enforcement == EnforcementLevel::Off {
        return 0;
    }
    let dir = project
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let Some(repo_root) = resolve_git_toplevel(&dir) else {
        return 0;
    };
    if !has_code_changes_against_base(&repo_root, None) {
        eprintln!("locaility pre-push: docs-only changes; skipping code verification.");
        return 0;
    }
    match check_repo_verified_for_push(state_dir, &repo_root, VerifyTier::FullPreflight) {
        Ok(()) => {
            eprintln!(
                "locaility pre-push: verified receipt matches current code tree; proceeding."
            );
            0
        }
        Err(detail) if policy.enforcement == EnforcementLevel::Warn => {
            eprintln!("locaility pre-push [warn]: {detail}");
            0
        }
        Err(_) => {
            let suite = recommended_verify_argv(&repo_root);
            eprintln!(
                "locaility pre-push: no matching verification receipt for current code tree; running 'llm-use run --errors-only -- {}'...",
                suite.join(" ")
            );
            let mut run_args = vec!["--errors-only".to_string(), "--".to_string()];
            run_args.extend(suite);
            crate::cli_run::cmd_run_in_dir(&run_args, state_dir, Some(repo_root)).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

    fn run_git(repo: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
    }

    fn init_repo(prefix: &str) -> PathBuf {
        let repo = unique_temp_dir(prefix);
        run_git(&repo, &["init", "-b", "main"]);
        repo
    }

    #[test]
    fn installs_checks_backs_up_user_hook_and_removes_cleanly() {
        let repo = init_repo("locaility-git-hook-repo");
        let state = unique_temp_dir("locaility-git-hook-state");
        let hook_path = repo.join(".git").join("hooks").join("pre-push");

        let chk0 = run_git_hook_action(Some(&repo), None, &state, "check", true).unwrap();
        assert_eq!(chk0["status"], "missing");

        fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
        fs::write(&hook_path, "#!/bin/sh\necho custom user hook\n").unwrap();

        let dry = run_git_hook_action(Some(&repo), None, &state, "install", true).unwrap();
        assert_eq!(dry["action"], "update");
        assert!(fs::read_to_string(&hook_path)
            .unwrap()
            .contains("custom user hook"));

        let ins = run_git_hook_action(Some(&repo), None, &state, "install", false).unwrap();
        assert_eq!(ins["action"], "update");
        let bak = ins["backup"].as_str().expect("backup path");
        assert!(Path::new(bak).is_file());
        let installed_body = fs::read_to_string(&hook_path).unwrap();
        assert!(installed_body.contains("# locaility-managed-git-hook: pre-push"));
        assert!(installed_body.contains("pre-push-verify"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&hook_path).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "pre-push must be executable");
        }

        let ins2 = run_git_hook_action(Some(&repo), None, &state, "install", false).unwrap();
        assert_eq!(ins2["action"], "unchanged");
        let chk1 = run_git_hook_action(Some(&repo), None, &state, "check", true).unwrap();
        assert_eq!(chk1["status"], "ok");

        let rem = run_git_hook_action(Some(&repo), None, &state, "remove", false).unwrap();
        assert_eq!(rem["action"], "remove");
        assert!(!hook_path.exists());

        let _ = fs::remove_dir_all(&repo);
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn record_verify_and_pre_push_verify_fast_path_when_receipt_matches() {
        let _lock = lock_env();
        let _no_bypass = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
        let repo = init_repo("locaility-pre-push-exec");
        let state = unique_temp_dir("locaility-pre-push-exec-state");
        run_git(&repo, &["config", "user.email", "t@example.invalid"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "init"]);
        fs::write(repo.join("lib.rs"), "pub fn ok() {}\n").unwrap();
        run_git(&repo, &["add", "lib.rs"]);
        run_git(&repo, &["commit", "-m", "feat: add lib"]);

        let rec_code = try_run_hook_helper(
            &[
                "record-verify".into(),
                "--tier".into(),
                "full-preflight".into(),
                "--project".into(),
                repo.display().to_string(),
            ],
            &state,
        );
        assert_eq!(rec_code, Some(0));

        let verify_code = try_run_hook_helper(
            &[
                "pre-push-verify".into(),
                "--project".into(),
                repo.display().to_string(),
            ],
            &state,
        );
        assert_eq!(verify_code, Some(0));

        let _ = fs::remove_dir_all(&repo);
        let _ = fs::remove_dir_all(&state);
    }
}
