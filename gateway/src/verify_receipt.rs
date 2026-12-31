// gateway/src/verify_receipt.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic repository code-tree verification receipts written by
//! `llm-use run` / `locaility_run` and checked before `git push` or PR creation.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::hooks::shell_split::{split_shell_segments, tokenize_unquoted};
use crate::kit;
use crate::node_transport::sha256_hex;

const RECEIPTS_FILE: &str = "verify-receipts.json";
const MAX_REPOS: usize = 32;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyTier {
    Incremental,
    FullPreflight,
}

impl VerifyTier {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "incremental" | "inc" | "test" => Some(Self::Incremental),
            "full-preflight" | "full_preflight" | "preflight" | "full" => Some(Self::FullPreflight),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incremental => "incremental",
            Self::FullPreflight => "full_preflight",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifyReceipt {
    pub repo_root: String,
    pub tier: VerifyTier,
    pub fingerprint: String,
    pub command: Vec<String>,
    pub exit_code: i32,
    pub recorded_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ReceiptStore {
    #[serde(default)]
    repos: BTreeMap<String, VerifyReceipt>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn git_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

pub fn resolve_git_toplevel(cwd: &Path) -> Option<PathBuf> {
    let start = if cwd.is_file() { cwd.parent()? } else { cwd };
    if !start.exists() {
        return None;
    }
    let raw = git_stdout(start, &["rev-parse", "--show-toplevel"])?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    p.is_dir()
        .then(|| strip_windows_verbatim(fs::canonicalize(&p).unwrap_or(p)))
}

pub fn is_code_affecting_path(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    let p = norm.trim().trim_start_matches("./");
    if p.is_empty() {
        return false;
    }
    let lower = p.to_ascii_lowercase();
    // rules/* (such as rules/local-first.md) is embedded into Rust via include_str!
    if lower.starts_with("rules/") {
        return true;
    }
    if lower.ends_with(".md") || lower.starts_with("docs/wiki/") {
        return false;
    }
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    !(base.starts_with("license")
        || base.starts_with("notice")
        || matches!(base, ".gitignore" | ".editorconfig"))
}

fn parse_porcelain_z(raw: &str) -> Vec<(char, char, String)> {
    let mut out = Vec::new();
    let mut parts = raw.split('\0');
    while let Some(rec) = parts.next() {
        if rec.len() < 4 {
            continue;
        }
        let mut chars = rec.chars();
        let ix = chars.next().unwrap_or(' ');
        let wt = chars.next().unwrap_or(' ');
        let path = rec[3..].to_string();
        if matches!(ix, 'R' | 'C') || matches!(wt, 'R' | 'C') {
            let _orig = parts.next();
        }
        out.push((ix, wt, path));
    }
    out
}

fn git_hash_objects(repo_root: &Path, rel_paths: &[String]) -> Option<Vec<String>> {
    if rel_paths.is_empty() {
        return Some(Vec::new());
    }
    if rel_paths
        .iter()
        .all(|p| !p.contains('\n') && !p.contains('\r'))
    {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args(["hash-object", "--stdin-paths"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            let input = format!("{}\n", rel_paths.join("\n"));
            let _ = stdin.write_all(input.as_bytes());
        }
        let out = child.wait_with_output().ok()?;
        if out.status.success() {
            let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            if lines.len() == rel_paths.len() {
                return Some(lines);
            }
        }
    }
    let mut oids = Vec::with_capacity(rel_paths.len());
    for p in rel_paths {
        let raw = git_stdout(repo_root, &["hash-object", "--", p])?;
        oids.push(raw.trim().to_string());
    }
    Some(oids)
}

fn digest_blob_map(blobs: &BTreeMap<String, String>) -> String {
    let mut acc = String::from("locaility-code-fp-v1\n");
    for (path, oid) in blobs {
        acc.push_str(path);
        acc.push('\0');
        acc.push_str(oid);
        acc.push('\n');
    }
    sha256_hex(acc.as_bytes())
}

/// Compute a deterministic SHA-256 fingerprint over the committed `HEAD` tree's
/// code-affecting files using `git ls-tree -r -z HEAD`.
pub fn compute_head_code_fingerprint(repo_root: &Path) -> Option<String> {
    if !repo_root.is_dir() {
        return None;
    }
    let raw = git_stdout(repo_root, &["ls-tree", "-r", "-z", "HEAD"])?;
    let mut blobs: BTreeMap<String, String> = BTreeMap::new();
    for rec in raw.split('\0') {
        if rec.is_empty() {
            continue;
        }
        let Some((meta, path)) = rec.split_once('\t') else {
            continue;
        };
        if !is_code_affecting_path(path) {
            continue;
        }
        let mut fields = meta.split_whitespace();
        let mode = fields.next()?;
        let _kind = fields.next()?;
        let oid = fields.next()?;
        if mode == "120000" {
            let full = repo_root.join(path);
            if let Ok(target) = fs::read_link(&full) {
                let sym_hash = sha256_hex(target.to_string_lossy().as_bytes());
                blobs.insert(path.to_string(), format!("symlink:{sym_hash}"));
                continue;
            }
        }
        blobs.insert(path.to_string(), oid.to_string());
    }
    Some(digest_blob_map(&blobs))
}

/// Compute a deterministic SHA-256 fingerprint over the effective working-tree
/// Git blob OIDs of all existing tracked and untracked non-ignored code-affecting
/// files. Invariant across `unstaged -> git add -> git commit` when file contents
/// do not change, while mutating on any single-byte code edit.
pub fn compute_repo_code_fingerprint(repo_root: &Path) -> Option<String> {
    if !repo_root.is_dir() {
        return None;
    }
    let ls_raw = git_stdout(repo_root, &["ls-files", "-s", "-z"])?;
    let st_raw = git_stdout(repo_root, &["status", "--porcelain=v1", "-z", "-uall"])?;

    let mut blobs: BTreeMap<String, String> = BTreeMap::new();
    for rec in ls_raw.split('\0') {
        if rec.is_empty() {
            continue;
        }
        let Some((meta, path)) = rec.split_once('\t') else {
            continue;
        };
        if !is_code_affecting_path(path) {
            continue;
        }
        let mut fields = meta.split_whitespace();
        let mode = fields.next()?;
        let oid = fields.next()?;
        if mode == "120000" {
            if let Ok(target) = fs::read_link(repo_root.join(path)) {
                let sym_hash = sha256_hex(target.to_string_lossy().as_bytes());
                blobs.insert(path.to_string(), format!("symlink:{sym_hash}"));
                continue;
            }
        }
        blobs.insert(path.to_string(), oid.to_string());
    }

    let mut disk_hash_needed = Vec::new();
    for (ix, wt, path) in parse_porcelain_z(&st_raw) {
        if !is_code_affecting_path(&path) {
            continue;
        }
        if wt == 'D' || (ix == 'D' && wt != '?') {
            blobs.remove(&path);
            continue;
        }
        let full = repo_root.join(&path);
        let Ok(meta) = fs::symlink_metadata(&full) else {
            blobs.remove(&path);
            continue;
        };
        if meta.file_type().is_symlink() {
            if let Ok(target) = fs::read_link(&full) {
                let sym_hash = sha256_hex(target.to_string_lossy().as_bytes());
                blobs.insert(path, format!("symlink:{sym_hash}"));
            }
            continue;
        }
        if meta.is_dir() {
            if let Some(sub_oid) = ref_oid(&full, "HEAD") {
                blobs.insert(path, sub_oid);
            }
            continue;
        }
        if meta.is_file() && (wt != ' ' || ix == '?') {
            disk_hash_needed.push(path);
        }
    }
    disk_hash_needed.sort();
    disk_hash_needed.dedup();

    let live_oids = git_hash_objects(repo_root, &disk_hash_needed)?;
    for (path, oid) in disk_hash_needed.into_iter().zip(live_oids) {
        blobs.insert(path, oid);
    }

    Some(digest_blob_map(&blobs))
}

fn ref_oid(repo_root: &Path, git_ref: &str) -> Option<String> {
    git_stdout(repo_root, &["rev-parse", "--verify", git_ref]).map(|s| s.trim().to_string())
}

pub fn has_code_changes_against_base(repo_root: &Path, base_ref: Option<&str>) -> bool {
    let Some(st_raw) = git_stdout(repo_root, &["status", "--porcelain=v1", "-z", "-uall"]) else {
        return true;
    };
    if parse_porcelain_z(&st_raw)
        .iter()
        .any(|(_, _, p)| is_code_affecting_path(p))
    {
        return true;
    }

    let Some(head_oid) = ref_oid(repo_root, "HEAD") else {
        return false;
    };

    if let Some(explicit) = base_ref.filter(|s| !s.trim().is_empty()) {
        if explicit == "HEAD" {
            return false;
        }
        let range = format!("{explicit}...HEAD");
        let Some(diff) = git_stdout(repo_root, &["diff", "--name-only", "-z", &range]) else {
            return true;
        };
        return diff.split('\0').any(is_code_affecting_path);
    }

    for cand in [
        "origin/main",
        "origin/master",
        "origin/HEAD",
        "main",
        "master",
        "@{upstream}",
    ] {
        let Some(cand_oid) = ref_oid(repo_root, cand) else {
            continue;
        };
        if cand_oid == head_oid {
            continue;
        }
        let range = format!("{cand}...HEAD");
        if let Some(diff) = git_stdout(repo_root, &["diff", "--name-only", "-z", &range]) {
            return diff.split('\0').any(is_code_affecting_path);
        }
    }
    // Fail closed when no distinct base branch/upstream ref exists (e.g. direct
    // multi-commit push on local main without origin/main).
    true
}

fn strip_prefixes<'a>(mut tokens: &'a [&'a str]) -> &'a [&'a str] {
    while let Some(&first) = tokens.first() {
        if (first.contains('=') && !first.starts_with('-'))
            || matches!(first, "env" | "nice" | "time")
        {
            tokens = &tokens[1..];
            continue;
        }
        break;
    }
    tokens
}

fn is_shell_c_flag(tok: &str) -> bool {
    tok.starts_with('-') && !tok.starts_with("--") && tok[1..].ends_with('c')
}

fn classify_segment(tokens: &[&str], has_preflight_script: bool) -> Option<VerifyTier> {
    let tokens = strip_prefixes(tokens);
    let &raw_bin = tokens.first()?;
    if tokens
        .iter()
        .any(|t| matches!(*t, "--help" | "-h" | "--version" | "-V" | "--dry-run"))
    {
        return None;
    }
    let bin = raw_bin.rsplit(['/', '\\']).next().unwrap_or(raw_bin);
    if matches!(bin, "sh" | "bash" | "sh.exe" | "bash.exe") {
        if let Some(pos) = tokens.iter().position(|t| is_shell_c_flag(t)) {
            if let Some(inner) = tokens.get(pos + 1) {
                return classify_shell_str(inner, has_preflight_script);
            }
        }
        if let Some(script) = tokens.get(1) {
            let sbin = script.rsplit(['/', '\\']).next().unwrap_or(script);
            if sbin == "release-preflight.sh" {
                return Some(preflight_tier(&tokens[1..]));
            }
            if sbin == "run-dashboard-playwright.sh" {
                return Some(VerifyTier::Incremental);
            }
        }
    }
    if bin == "release-preflight.sh" {
        return Some(preflight_tier(tokens));
    }
    if bin == "run-dashboard-playwright.sh" {
        return Some(VerifyTier::Incremental);
    }

    let sub = tokens.get(1).copied().unwrap_or("");
    let is_test = match bin {
        "cargo" | "cargo.exe" => matches!(sub, "test" | "nextest"),
        "cargo-nextest" | "pytest" => true,
        "node" | "node.exe" => tokens.contains(&"--test"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            tokens.contains(&"test")
                || tokens
                    .windows(2)
                    .any(|w| w[0] == "run" && matches!(w[1], "test" | "build:check" | "verify"))
        }
        "go" | "go.exe" => sub == "test",
        "mvn" => matches!(sub, "test" | "verify"),
        "gradle" | "gradlew" => matches!(sub, "test" | "check"),
        "just" | "make" => matches!(sub, "test" | "check" | "verify"),
        _ => false,
    };
    if is_test {
        return Some(if has_preflight_script {
            VerifyTier::Incremental
        } else {
            VerifyTier::FullPreflight
        });
    }

    let is_compile_or_lint = match bin {
        "cargo" | "cargo.exe" => matches!(sub, "check" | "clippy" | "build"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "check" | "lint" | "build" | "typecheck")
                || tokens.windows(2).any(|w| {
                    w[0] == "run"
                        && matches!(w[1], "check" | "lint" | "build" | "typecheck" | "validate")
                })
        }
        "go" | "go.exe" => sub == "build",
        "tsc" | "svelte-check" | "golangci-lint" => true,
        _ => false,
    };
    is_compile_or_lint.then_some(VerifyTier::Incremental)
}

fn preflight_tier(tokens: &[&str]) -> VerifyTier {
    let skipped = tokens
        .iter()
        .any(|t| matches!(*t, "--skip-cargo-test" | "--skip-release-build"));
    if skipped {
        VerifyTier::Incremental
    } else {
        VerifyTier::FullPreflight
    }
}

pub(crate) fn classify_shell_str(raw: &str, has_preflight_script: bool) -> Option<VerifyTier> {
    let mut best: Option<VerifyTier> = None;
    for seg in split_shell_segments(raw) {
        let owned = tokenize_unquoted(seg);
        let toks: Vec<&str> = owned.iter().map(String::as_str).collect();
        if let Some(t) = classify_segment(&toks, has_preflight_script) {
            best = Some(best.map_or(t, |cur| cur.max(t)));
        }
    }
    best
}

pub fn classify_verify_command(cmd: &[String], repo_root: &Path) -> Option<VerifyTier> {
    if cmd.is_empty() {
        return None;
    }
    let has_pf = repo_root.join("scripts/release-preflight.sh").is_file();
    let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
    classify_segment(&refs, has_pf)
}

pub fn recommended_verify_command(repo_root: &Path) -> String {
    if repo_root.join("scripts/release-preflight.sh").is_file() {
        return "./scripts/release-preflight.sh --base origin/main".to_string();
    }
    let pkg_path = repo_root.join("package.json");
    if pkg_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&pkg_path) {
            if raw.contains("\"build:check\"") && raw.contains("\"validate\"") {
                return "sh -c \"npm run validate && npm test && npm run build:check\"".to_string();
            }
        }
        return "npm test".to_string();
    }
    if repo_root.join("gateway/Cargo.toml").is_file() {
        return "cargo test --manifest-path gateway/Cargo.toml --locked".to_string();
    }
    if repo_root.join("Cargo.toml").is_file() {
        return "cargo test --locked".to_string();
    }
    if repo_root.join("go.mod").is_file() {
        return "go test ./...".to_string();
    }
    "cargo test".to_string()
}

fn load_store(state_dir: &Path) -> ReceiptStore {
    fs::read_to_string(state_dir.join(RECEIPTS_FILE))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_store(state_dir: &Path, store: &mut ReceiptStore) -> Result<PathBuf, String> {
    while store.repos.len() > MAX_REPOS {
        let Some(oldest) = store
            .repos
            .iter()
            .min_by_key(|(_, v)| v.recorded_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        store.repos.remove(&oldest);
    }
    let _ = fs::create_dir_all(state_dir);
    let path = state_dir.join(RECEIPTS_FILE);
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    kit::atomic_write(&path, text.as_bytes(), None)?;
    Ok(path)
}

fn resolve_cand_path(cwd: &Path, raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.starts_with('-') {
        return None;
    }
    let p = Path::new(raw);
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    full.exists().then_some(full)
}

fn infer_cmd_dir(cwd: &Path, cmd: &[String]) -> PathBuf {
    for tok in cmd {
        for pref in ["--manifest-path=", "--prefix=", "-C="] {
            if let Some(val) = tok.strip_prefix(pref) {
                if let Some(full) = resolve_cand_path(cwd, val) {
                    return full;
                }
            }
        }
    }
    for pair in cmd.windows(2) {
        if matches!(pair[0].as_str(), "--manifest-path" | "--prefix" | "-C") {
            if let Some(full) = resolve_cand_path(cwd, &pair[1]) {
                return full;
            }
        }
    }
    // Check leading `cd <dir>` inside `sh -c "..."` / `bash -lc "..."`.
    if let Some(pos) = cmd.iter().position(|t| is_shell_c_flag(t)) {
        if let Some(inner) = cmd.get(pos + 1) {
            let mut cur = cwd.to_path_buf();
            for seg in split_shell_segments(inner) {
                let toks = tokenize_unquoted(seg);
                if toks.first().map(String::as_str) == Some("cd") {
                    let arg = if toks.get(1).map(String::as_str) == Some("--") {
                        toks.get(2)
                    } else {
                        toks.get(1)
                    };
                    if let Some(d) = arg {
                        let p = Path::new(d);
                        cur = if p.is_absolute() {
                            p.to_path_buf()
                        } else {
                            cur.join(p)
                        };
                    }
                }
            }
            if cur != cwd && cur.exists() {
                return cur;
            }
        }
    }
    // Check script path arguments (e.g. `["/umbrella/repo/scripts/release-preflight.sh"]`).
    for arg in cmd.iter().take(3) {
        if (arg.contains('/') || arg.contains('\\'))
            && resolve_cand_path(cwd, arg)
                .as_deref()
                .and_then(resolve_git_toplevel)
                .is_some()
        {
            if let Some(full) = resolve_cand_path(cwd, arg) {
                return full;
            }
        }
    }
    cwd.to_path_buf()
}

pub fn record_run_receipt(state_dir: &Path, cwd: &Path, cmd: &[String], exit_code: i32) {
    let probe_dir = infer_cmd_dir(cwd, cmd);
    let Some(repo_root) = resolve_git_toplevel(&probe_dir) else {
        return;
    };
    let Some(mut tier) = classify_verify_command(cmd, &repo_root) else {
        return;
    };
    let Some(fingerprint) = compute_repo_code_fingerprint(&repo_root) else {
        return;
    };
    let key = repo_root.to_string_lossy().into_owned();
    let mut store = load_store(state_dir);
    if exit_code == 0 {
        if let Some(prev) = store.repos.get(&key) {
            if prev.exit_code == 0 && prev.fingerprint == fingerprint && prev.tier > tier {
                tier = prev.tier;
            }
        }
    }
    store.repos.insert(
        key.clone(),
        VerifyReceipt {
            repo_root: key,
            tier,
            fingerprint,
            command: cmd.to_vec(),
            exit_code,
            recorded_at: now_unix(),
        },
    );
    let _ = save_store(state_dir, &mut store);
}

pub fn record_explicit_receipt(
    state_dir: &Path,
    repo_root: &Path,
    tier: VerifyTier,
) -> Result<String, String> {
    let root = resolve_git_toplevel(repo_root)
        .ok_or_else(|| format!("'{}' is not inside a git repository", repo_root.display()))?;
    let fingerprint = compute_repo_code_fingerprint(&root)
        .ok_or_else(|| format!("cannot compute code fingerprint for '{}'", root.display()))?;
    let key = root.to_string_lossy().into_owned();
    let mut store = load_store(state_dir);
    store.repos.insert(
        key.clone(),
        VerifyReceipt {
            repo_root: key,
            tier,
            fingerprint,
            command: vec![recommended_verify_command(&root)],
            exit_code: 0,
            recorded_at: now_unix(),
        },
    );
    let path = save_store(state_dir, &mut store)?;
    Ok(path.to_string_lossy().into_owned())
}

pub fn check_repo_verified(
    state_dir: &Path,
    repo_root: &Path,
    min_tier: VerifyTier,
) -> Result<(), String> {
    let root = resolve_git_toplevel(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    let key = root.to_string_lossy().into_owned();
    let rem = recommended_verify_command(&root);
    let store = load_store(state_dir);
    let Some(rec) = store.repos.get(&key) else {
        return Err(format!(
            "no local compile/test verification receipt recorded for '{}'. Run first: llm-use run --errors-only -- {rem}",
            root.display()
        ));
    };
    if rec.exit_code != 0 {
        return Err(format!(
            "last local verification run in '{}' failed (exit {}). Fix and re-run: llm-use run --errors-only -- {rem}",
            root.display(),
            rec.exit_code
        ));
    }
    let Some(current_fp) = compute_repo_code_fingerprint(&root) else {
        return Err(format!(
            "cannot inspect git working tree at '{}'",
            root.display()
        ));
    };
    if rec.fingerprint != current_fp {
        return Err(format!(
            "code files in '{}' changed since the last passing test run. Re-verify on the current code tree: llm-use run --errors-only -- {rem}",
            root.display()
        ));
    }
    if rec.tier < min_tier {
        return Err(format!(
            "only '{}' verification ran for '{}', but '{}' is required before pushing or opening a PR. Run: llm-use run --errors-only -- {rem}",
            rec.tier.as_str(),
            root.display(),
            min_tier.as_str()
        ));
    }
    Ok(())
}

/// Stricter push/PR verification check: requires both the working tree AND
/// committed `HEAD` to match the recorded verification receipt so forgotten
/// untracked or unstaged code files cannot leave `HEAD` broken on CI.
pub fn check_repo_verified_for_push(
    state_dir: &Path,
    repo_root: &Path,
    min_tier: VerifyTier,
) -> Result<(), String> {
    check_repo_verified(state_dir, repo_root, min_tier)?;
    let root = resolve_git_toplevel(repo_root).unwrap_or_else(|| repo_root.to_path_buf());
    let key = root.to_string_lossy().into_owned();
    let store = load_store(state_dir);
    let Some(rec) = store.repos.get(&key) else {
        return Ok(());
    };
    if let Some(head_fp) = compute_head_code_fingerprint(&root) {
        if head_fp != rec.fingerprint {
            let rem = recommended_verify_command(&root);
            return Err(format!(
                "committed HEAD in '{}' does not match the verified working tree (uncommitted or untracked code files remain outside HEAD). Stage and commit all verified code files, or re-run on clean HEAD: llm-use run --errors-only -- {rem}",
                root.display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "verify_receipt_tests.rs"]
mod tests;
