// crates/locaility-domain/src/hooks/git_hook.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install, check, and remove the LocAIlity-managed Git `pre-push` hook
//! (`locaility hooks <install|check|remove> --platform git [--project DIR]`)
//! as a direct multi-call link to `locaility-gateway` (`argv[0] == "pre-push"`),
//! plus `locaility hook <drain-local|record-verify|pre-push-verify>` helpers.

use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::cli_kit::{load_config_json, take_opt_val};
use crate::runtime;
use crate::setup::enforce::{bypass_hooks_env_active, resolve_hooks_policy, EnforcementLevel};
use crate::verify_receipt::{
    check_repo_verified_for_push, has_code_changes_against_base, record_explicit_receipt,
    resolve_git_toplevel, VerifyTier,
};

pub const MANAGED_MARKER: &str = "# locaility-managed-git-hook: pre-push";

/// Returns `true` when Git `pre-push` stdin lists one or more ref updates and
/// every single update is a ref deletion (`local_sha` starts with 40 zeros).
pub fn should_skip_pre_push_refs(stdin_text: &str) -> bool {
    let mut saw_ref = false;
    let mut has_non_delete = false;
    for line in stdin_text.lines() {
        let mut cols = line.split_whitespace();
        let _local_ref = cols.next();
        let Some(local_sha) = cols.next() else {
            continue;
        };
        saw_ref = true;
        let is_zero =
            local_sha.len() >= 40 && local_sha.as_bytes().iter().take(40).all(|&b| b == b'0');
        if !is_zero {
            has_non_delete = true;
        }
    }
    saw_ref && !has_non_delete
}

use std::sync::OnceLock;

type HookDrainFn = fn(&Path) -> bool;
type HookRunInDirFn = fn(&[String], &Path, PathBuf) -> i32;

static HOOK_CLI_RUNNERS: OnceLock<(HookDrainFn, HookRunInDirFn)> = OnceLock::new();

/// Register in-process CLI executors for `locaility hook drain-local` and
/// `pre-push-verify` fallback runs.
pub fn register_hook_cli_runners(drain_fn: HookDrainFn, run_in_dir_fn: HookRunInDirFn) {
    let _ = HOOK_CLI_RUNNERS.set((drain_fn, run_in_dir_fn));
}

/// Entrypoint invoked directly when `locaility-gateway` is executed via a
/// `.git/hooks/pre-push` symlink or binary link (`argv[0] == "pre-push"`).
pub fn run_pre_push_entrypoint(state_dir: PathBuf) -> i32 {
    if bypass_hooks_env_active() {
        return 0;
    }
    if !io::stdin().is_terminal() {
        let mut raw = String::new();
        let _ = io::stdin().take(256 * 1024).read_to_string(&mut raw);
        if should_skip_pre_push_refs(&raw) {
            return 0;
        }
    }
    exec_pre_push_verify(&state_dir, None)
}

fn resolve_managed_hook_binary() -> Result<PathBuf, String> {
    let exe_name = if cfg!(windows) {
        "locaility-gateway.exe"
    } else {
        "locaility-gateway"
    };
    let home_bin = runtime::expand_home(&format!("~/.local/bin/{exe_name}"));
    if home_bin.is_file() {
        return Ok(home_bin);
    }
    if let Some(found) = runtime::which("locaility-gateway") {
        return Ok(found);
    }
    std::env::current_exe().map_err(|e| format!("cannot locate locaility-gateway binary: {e}"))
}

fn is_legacy_managed_shell_hook(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    if meta.len() > 16 * 1024 {
        return false;
    }
    fs::read_to_string(path)
        .ok()
        .is_some_and(|t| t.lines().any(|l| l.trim() == MANAGED_MARKER))
}

fn files_equal_fast(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    if ma.len() == 0 || ma.len() != mb.len() {
        return false;
    }
    let (Ok(mut fa), Ok(mut fb)) = (fs::File::open(a), fs::File::open(b)) else {
        return false;
    };
    let mut ba = [0u8; 16 * 1024];
    let mut bb = [0u8; 16 * 1024];
    loop {
        let Ok(n) = fa.read(&mut ba) else {
            return false;
        };
        if n == 0 {
            return true;
        }
        if fb.read_exact(&mut bb[..n]).is_err() || ba[..n] != bb[..n] {
            return false;
        }
    }
}

fn is_stale_managed_binary_hook(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink()
        || !meta.is_file()
        || meta.len() < 64
        || meta.len() > 64 * 1024 * 1024
    {
        return false;
    }
    let Ok(f) = fs::File::open(path) else {
        return false;
    };
    let mut buf = Vec::new();
    if f.take(64 * 1024 * 1024).read_to_end(&mut buf).is_err() {
        return false;
    }
    let is_exec = buf.starts_with(b"MZ")
        || buf.starts_with(b"\x7fELF")
        || buf.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
        || buf.starts_with(&[0xfe, 0xed, 0xfa, 0xcf]);
    is_exec && buf.windows(17).any(|w| w == b"locaility-gateway")
}

fn is_current_managed_link(path: &Path, expected_bin: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        let Ok(dest) = fs::read_link(path) else {
            return false;
        };
        if dest == expected_bin {
            return true;
        }
        let base = dest
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        return matches!(
            base,
            "locaility-gateway" | "locaility-gateway.exe" | "locaility" | "locaility.exe"
        ) && path.exists();
    }
    meta.is_file() && files_equal_fast(path, expected_bin)
}

fn install_direct_hook_link(target: &Path, bin: &Path) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let tmp = target.with_extension(format!("locaility-tmp-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(bin, &tmp)
            .map_err(|e| format!("cannot symlink {} -> {}: {e}", tmp.display(), bin.display()))?;
        fs::rename(&tmp, target)
            .map_err(|e| format!("cannot install {}: {e}", target.display()))?;
    }
    #[cfg(windows)]
    {
        let linked = std::os::windows::fs::symlink_file(bin, &tmp).is_ok()
            || fs::hard_link(bin, &tmp).is_ok();
        if !linked {
            fs::copy(bin, &tmp)
                .map_err(|e| format!("cannot copy {} -> {}: {e}", bin.display(), tmp.display()))?;
        }
        let _ = fs::remove_file(target);
        fs::rename(&tmp, target)
            .map_err(|e| format!("cannot install {}: {e}", target.display()))?;
    }
    Ok(())
}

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
    let out = crate::kit::isolated_git_cmd(&root)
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

pub fn run_git_hook_action(
    project: Option<&Path>,
    out_path: Option<&Path>,
    state_dir: &Path,
    action: &str,
    dry_run: bool,
) -> Result<Value, String> {
    let target = resolve_target_hook_path(project, out_path)?;
    let hook_bin = resolve_managed_hook_binary()?;
    let exists_any = fs::symlink_metadata(&target).is_ok();
    let current_link = is_current_managed_link(&target, &hook_bin);
    let stale_managed = !current_link
        && (is_legacy_managed_shell_hook(&target) || is_stale_managed_binary_hook(&target));
    let managed = current_link || stale_managed;

    match action {
        "check" => {
            let status = if current_link {
                "ok"
            } else if stale_managed {
                "stale"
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
            if current_link {
                return Ok(json!({
                    "platform": "git",
                    "path": target.display().to_string(),
                    "action": "unchanged",
                    "dry_run": dry_run,
                }));
            }
            let verb = if exists_any { "update" } else { "create" };
            let mut backup_str: Option<String> = None;
            if !dry_run {
                if exists_any && !managed {
                    let bak = backup_hook(state_dir, &target)?;
                    backup_str = Some(bak.display().to_string());
                }
                install_direct_hook_link(&target, &hook_bin)?;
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
            if !exists_any || !managed {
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

fn recommended_verify_argv(repo_root: &Path) -> Vec<String> {
    if repo_root.join("crates/xtask/Cargo.toml").is_file() {
        return vec![
            "cargo".into(),
            "xtask".into(),
            "preflight".into(),
            "--base".into(),
            "origin/main".into(),
        ];
    }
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
    if repo_root.join("Cargo.toml").is_file() {
        return vec!["cargo".into(), "test".into(), "--locked".into()];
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

    match sub {
        "drain-local" => {
            let unloaded = match HOOK_CLI_RUNNERS.get() {
                Some((drain_fn, _)) => drain_fn(&state_dir),
                None => false,
            };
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
        "pre-push-verify" => Some(exec_pre_push_verify(&state_dir, project.as_deref())),
        _ => None,
    }
}

fn exec_pre_push_verify(state_dir: &Path, project: Option<&Path>) -> i32 {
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
            match HOOK_CLI_RUNNERS.get() {
                Some((_, run_fn)) => run_fn(&run_args, state_dir, repo_root),
                None => 1,
            }
        }
    }
}

#[cfg(test)]
#[path = "git_hook_tests.rs"]
mod tests;
