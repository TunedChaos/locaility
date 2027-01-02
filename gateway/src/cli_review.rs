// gateway/src/cli_review.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `locaility review-packet`: a compact markdown review packet for the cloud
//! pass. Shows what changed against a base ref (staged, unstaged, and untracked
//! files), the last saved run's test/clippy results, TODO/FIXME/unsafe markers
//! on added lines, and optionally a local-model risk summary of a bounded diff.
//! Python parity: src/locaility/review_packet.py.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cli_run::default_log_path;
use crate::error_slice::extract_errors;

#[path = "cli_review_audit.rs"]
pub(crate) mod audit;

/// Markers on added lines are capped so the packet stays compact.
const MARKER_CAP: usize = 30;
/// The risk ask only sees at most this many diff lines.
pub(crate) const RISK_DIFF_CAP: usize = 400;
pub(crate) const RISK_MAX_TOKENS: u64 = 512;
/// Marker text is trimmed to this many characters.
const MARKER_TEXT_CAP: usize = 120;

const REVIEW_USAGE: &str = "locaility review-packet [--base REF] [--out PATH] [--audit auto|always|off] [--no-audit] [--author-model MODEL] [--risk]

  --base REF            base ref to diff against (default: HEAD, i.e. uncommitted changes)
  --out PATH            write the packet to PATH instead of stdout
  --audit MODE          cross-model audit policy: auto (default), always, or off
  --no-audit            shorthand for --audit off (pure deterministic packet)
  --author-model MODEL  explicit author model name to exclude from critic selection
  --risk                alias for --audit always (force local risk summary)";

/// Run a git command with argument lists (never through a shell) inside `repo`.
fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {} failed: {}", args.join(" "), msg.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Short sha for a ref that must exist. `rev-parse --verify --quiet` exits
/// non-zero with empty stdout for unknown refs; only a spawn failure errors.
fn short_sha(repo: &Path, rev: &str) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let full = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if full.is_empty() {
        return Err(format!("unknown base ref '{rev}'"));
    }
    git(repo, &["rev-parse", "--short", &full]).map(|s| s.trim().to_string())
}

/// Count lines deterministically: newline bytes, plus one for a trailing
/// partial line (matches Python's splitlines count for text files).
fn count_lines(data: &[u8]) -> usize {
    let mut n = data.iter().filter(|b| **b == b'\n').count();
    if !data.is_empty() && !data.ends_with(b"\n") {
        n += 1;
    }
    n
}

fn truncate(text: &str) -> String {
    if text.chars().count() <= MARKER_TEXT_CAP {
        return text.to_string();
    }
    let mut s: String = text.chars().take(MARKER_TEXT_CAP).collect();
    s.push_str("...");
    s
}

fn is_marker(line: &str) -> bool {
    // Skip prose that merely names the markers (docs and the scanner itself).
    if line.contains("TODO/FIXME") {
        return false;
    }
    line.contains("TODO") || line.contains("FIXME") || line.contains("unsafe")
}

struct Marker {
    file: String,
    line: usize,
    text: String,
}

/// Scan a unified diff for markers on added lines, tracking the file from
/// `+++ b/...` headers and the line number from `@@` hunk headers.
fn scan_diff_markers(diff: &str) -> Vec<Marker> {
    let mut out = Vec::new();
    let mut file = String::new();
    let mut new_line = 0usize;
    for line in diff.lines() {
        if let Some(p) = line.strip_prefix("+++ ") {
            file = p
                .strip_prefix('b')
                .map(|q| q.trim_start_matches('/').to_string())
                .unwrap_or_else(|| p.to_string());
        } else if let Some(h) = line.strip_prefix("@@ ") {
            if let Some(pos) = h.find('+') {
                new_line = h[pos + 1..]
                    .split(',')
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
            }
        } else if let Some(added) = line.strip_prefix('+') {
            if out.len() < MARKER_CAP && is_marker(added) {
                out.push(Marker {
                    file: file.clone(),
                    line: new_line,
                    text: truncate(added.trim()),
                });
            }
            new_line += 1;
        } else if !line.starts_with('-') {
            new_line += 1;
        }
    }
    out
}

/// Every line of an untracked file counts as added; scan it for markers too.
/// Binary or unreadable files are skipped.
fn scan_file_markers(repo: &Path, rel: &str, out: &mut Vec<Marker>) {
    if out.len() >= MARKER_CAP {
        return;
    }
    let Ok(data) = fs::read(repo.join(rel)) else {
        return;
    };
    let Ok(text) = String::from_utf8(data) else {
        return;
    };
    for (i, line) in text.lines().enumerate() {
        if out.len() >= MARKER_CAP {
            break;
        }
        if is_marker(line) {
            out.push(Marker {
                file: rel.to_string(),
                line: i + 1,
                text: truncate(line.trim()),
            });
        }
    }
}

fn untracked(repo: &Path) -> Result<Vec<String>, String> {
    git(repo, &["ls-files", "--others", "--exclude-standard"])
        .map(|s| s.lines().map(str::to_string).collect())
}

/// The number that precedes a label in a summary line, e.g. `12 passed`.
fn stat_num(line: &str, label: &str) -> Option<u64> {
    let idx = line.find(label)?;
    line[..idx].split_whitespace().next_back()?.parse().ok()
}

/// Summarize `<state-dir>/logs/last-run.log` (written by `llm-use run`):
/// cargo test result lines, python unittest Ran/OK/FAILED lines, and the
/// error slicer output when the run failed.
fn run_log_section(state_dir: &Path) -> String {
    let path = default_log_path(state_dir);
    let Ok(text) = fs::read_to_string(&path) else {
        return format!(
            "no saved run log at {} (run `llm-use run -- <cmd>` first)",
            path.display()
        );
    };
    let mut lines = vec![format!("source: {}", path.display())];
    let mut passed = 0u64;
    let mut failed = 0u64;
    let mut cargo = Vec::new();
    let mut ran: Option<u64> = None;
    let mut verdict: Option<String> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("test result:") {
            cargo.push(line.trim().to_string());
            passed += stat_num(rest, " passed").unwrap_or(0);
            failed += stat_num(rest, " failed").unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("Ran ") {
            if let Some(n) = rest.split_whitespace().next().and_then(|s| s.parse().ok()) {
                ran = Some(n);
            }
        } else if line.starts_with("FAILED") {
            verdict = Some(line.trim().to_string());
        } else if line.starts_with("OK") {
            verdict = Some("OK".to_string());
        }
    }
    let mut found = false;
    if !cargo.is_empty() {
        found = true;
        lines.push(format!(
            "- cargo test: {passed} passed, {failed} failed ({} suite line(s))",
            cargo.len()
        ));
        for c in &cargo {
            lines.push(format!("  {c}"));
        }
    }
    if let Some(n) = ran {
        found = true;
        lines.push(format!(
            "- python unittest: ran {n} tests, {}",
            verdict.as_deref().unwrap_or("no verdict found")
        ));
    }
    let errs = extract_errors(&text);
    if !errs.is_empty() {
        found = true;
        lines.push("- errors in log (sliced):".to_string());
        for e in &errs {
            lines.push(format!("  {e}"));
        }
    }
    if !found {
        lines.push("- no test result lines found in log".to_string());
    }
    lines.join("\n")
}

/// Ask a distinct local critic model for a short risk summary of a bounded diff.
/// Never fails the packet: errors become a note.
#[cfg(test)]
fn fetch_risk_summary(state_dir: &Path, diff: &str) -> String {
    match audit::run_packet_audit(
        Path::new("."),
        diff,
        &[],
        state_dir,
        audit::AuditMode::Always,
        None,
    ) {
        audit::PacketAuditOutcome::Executed { summary, .. }
        | audit::PacketAuditOutcome::LegacyNote(summary) => summary,
        _ => "risk summary unavailable: skipped".to_string(),
    }
}

fn build_packet_inner(
    repo: &Path,
    base: &str,
    state_dir: &Path,
    diff: &str,
    untracked: &[String],
    audit_section: &str,
) -> Result<String, String> {
    let head = short_sha(repo, "HEAD")
        .map_err(|_| "repository has no commits; nothing to review".to_string())?;
    let base_sha = short_sha(repo, base)?;
    let stat = git(repo, &["diff", "--stat", base])?;

    let mut out = String::new();
    out.push_str("# Review packet\n\n");
    out.push_str(&format!("- base: {base} ({base_sha})\n"));
    out.push_str(&format!("- head: {head}\n"));
    out.push_str(
        "- scope: staged and unstaged changes vs base; untracked files count as added\n\n",
    );

    out.push_str("## Changed files\n\n");
    let stat = stat.trim();
    if stat.is_empty() {
        out.push_str("(no tracked changes vs base)\n");
    } else {
        out.push_str("```\n");
        out.push_str(stat);
        out.push_str("\n```\n");
    }
    if untracked.is_empty() {
        out.push_str("\nUntracked: none\n");
    } else {
        out.push_str("\nUntracked (added):\n");
        for rel in untracked {
            let n = fs::read(repo.join(rel))
                .map(|d| count_lines(&d))
                .unwrap_or(0);
            out.push_str(&format!("- {rel} ({n} lines)\n"));
        }
    }

    out.push_str("\n## Last run (tests / clippy)\n\n");
    out.push_str(&run_log_section(state_dir));

    let mut markers = scan_diff_markers(diff);
    for rel in untracked {
        if markers.len() >= MARKER_CAP {
            break;
        }
        scan_file_markers(repo, rel, &mut markers);
    }
    out.push_str("\n## Markers in added lines (TODO/FIXME/unsafe)\n\n");
    if markers.is_empty() {
        out.push_str("(none)\n");
    } else {
        for m in &markers {
            out.push_str(&format!("- {}:{}: {}\n", m.file, m.line, m.text));
        }
        if markers.len() == MARKER_CAP {
            out.push_str("(capped at 30 markers)\n");
        }
    }

    if !audit_section.is_empty() {
        out.push_str(audit_section);
    }
    Ok(out)
}

/// Build the full markdown packet with an optional pre-fetched risk text note.
#[cfg(test)]
pub(crate) fn build_packet(
    repo: &Path,
    base: &str,
    state_dir: &Path,
    risk_text: Option<&str>,
) -> Result<String, String> {
    let _ = short_sha(repo, "HEAD")
        .map_err(|_| "repository has no commits; nothing to review".to_string())?;
    let _ = short_sha(repo, base)?;
    let diff = git(repo, &["diff", base])?;
    let untracked = untracked(repo)?;
    let section = risk_text
        .map(|r| format!("\n## Risk summary (local model)\n\n{}\n", r.trim()))
        .unwrap_or_default();
    build_packet_inner(repo, base, state_dir, &diff, &untracked, &section)
}

/// Build the full markdown packet with adaptive author-distinct cross-model audit gating.
pub(crate) fn build_packet_with_audit(
    repo: &Path,
    base: &str,
    state_dir: &Path,
    mode: audit::AuditMode,
    explicit_author: Option<&str>,
) -> Result<String, String> {
    let _ = short_sha(repo, "HEAD")
        .map_err(|_| "repository has no commits; nothing to review".to_string())?;
    let _ = short_sha(repo, base)?;
    let diff = git(repo, &["diff", base])?;
    let untracked = untracked(repo)?;
    let outcome =
        audit::run_packet_audit(repo, &diff, &untracked, state_dir, mode, explicit_author);
    let section = audit::render_audit_section(&outcome);
    build_packet_inner(repo, base, state_dir, &diff, &untracked, &section)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewPacketArgs {
    pub base: String,
    pub out_path: Option<PathBuf>,
    pub audit_mode: audit::AuditMode,
    pub author_model: Option<String>,
    pub show_help: bool,
}

pub(crate) fn parse_review_args(argv: &[String]) -> Result<ReviewPacketArgs, String> {
    let mut args = ReviewPacketArgs {
        base: "HEAD".to_string(),
        out_path: None,
        audit_mode: audit::AuditMode::Auto,
        author_model: None,
        show_help: false,
    };
    let mut i = 0;
    while i < argv.len() {
        let (flag, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(k, v)| (k, Some(v)));
        let next_val = |idx: &mut usize, name: &str| -> Result<String, String> {
            if let Some(v) = inline {
                return Ok(v.to_string());
            }
            *idx += 1;
            argv.get(*idx)
                .cloned()
                .ok_or_else(|| format!("locaility review-packet: {name} needs a value"))
        };
        match flag {
            "-h" | "--help" => {
                args.show_help = true;
                return Ok(args);
            }
            "--base" => args.base = next_val(&mut i, "--base")?,
            "--out" => args.out_path = Some(PathBuf::from(next_val(&mut i, "--out")?)),
            "--audit" => {
                let raw = next_val(&mut i, "--audit")?;
                args.audit_mode = audit::AuditMode::parse(&raw).ok_or_else(|| {
                    format!(
                        "locaility review-packet: invalid --audit '{raw}' (use auto, always, or off)"
                    )
                })?;
            }
            "--no-audit" => args.audit_mode = audit::AuditMode::Off,
            "--author-model" => args.author_model = Some(next_val(&mut i, "--author-model")?),
            "--risk" => args.audit_mode = audit::AuditMode::Always,
            other => {
                return Err(format!(
                    "locaility review-packet: unknown option '{other}'\n{REVIEW_USAGE}"
                ));
            }
        }
        i += 1;
    }
    Ok(args)
}

pub fn cmd_review_packet(argv: &[String], state_dir: &Path) -> i32 {
    let parsed = match parse_review_args(argv) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("{msg}");
            return 2;
        }
    };
    if parsed.show_help {
        println!("{REVIEW_USAGE}");
        return 0;
    }
    let repo = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("locaility review-packet: {e}");
            return 2;
        }
    };
    let packet = match build_packet_with_audit(
        &repo,
        &parsed.base,
        state_dir,
        parsed.audit_mode,
        parsed.author_model.as_deref(),
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility review-packet: {e}");
            return 2;
        }
    };
    match parsed.out_path {
        Some(p) => {
            if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                if let Err(e) = fs::create_dir_all(parent) {
                    eprintln!(
                        "locaility review-packet: cannot create {}: {e}",
                        parent.display()
                    );
                    return 2;
                }
            }
            if let Err(e) = fs::write(&p, &packet) {
                eprintln!("locaility review-packet: cannot write {}: {e}", p.display());
                return 2;
            }
            println!("wrote {}", p.display());
        }
        None => print!("{packet}"),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::test_env::unique_temp_dir;

    /// Create a temp git repo with one commit and return its path.
    fn init_repo(name: &str) -> PathBuf {
        let dir = unique_temp_dir(name);
        let g = |repo: &Path, args: &[&str]| {
            git(repo, args).unwrap_or_else(|e| panic!("git setup failed: {e}"))
        };
        g(&dir, &["init", "--quiet"]);
        g(&dir, &["config", "user.email", "test@locaility.invalid"]);
        g(&dir, &["config", "user.name", "LocAIlity Test"]);
        g(&dir, &["config", "commit.gpgsign", "false"]);
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        g(&dir, &["add", "a.txt"]);
        g(&dir, &["commit", "--quiet", "-m", "init"]);
        dir
    }

    fn cleanup_test_dirs(dir: &Path, state: &Path) {
        crate::scorecard::cache::invalidate_state_dir(state);
        let _ = (fs::remove_dir_all(dir), fs::remove_dir_all(state));
    }

    #[test]
    fn packet_lists_changed_staged_and_untracked_files() {
        let dir = init_repo("locaility-review-test");
        let state = unique_temp_dir("locaility-review-state");
        // Staged modification of a tracked file, with a marker on the added line.
        fs::write(dir.join("a.txt"), "one\n// TODO: staged marker\n").unwrap();
        git(&dir, &["add", "a.txt"]).unwrap();
        // Untracked new file with a marker.
        fs::write(dir.join("new.txt"), "hello\n// TODO: fix later\n").unwrap();

        let packet = build_packet(&dir, "HEAD", &state, None).unwrap();
        assert!(packet.contains("# Review packet"));
        assert!(packet.contains("- base: HEAD ("));
        assert!(packet.contains("a.txt | 1 +"));
        assert!(packet.contains("Untracked (added):"));
        assert!(packet.contains("- new.txt (2 lines)"));
        assert!(packet.contains("- a.txt:2: // TODO: staged marker"));
        assert!(packet.contains("- new.txt:2: // TODO: fix later"));
        assert!(packet.contains("no saved run log"));

        cleanup_test_dirs(&dir, &state);
    }

    #[test]
    fn unknown_base_ref_is_an_error() {
        let dir = init_repo("locaility-review-badbase");
        let state = unique_temp_dir("locaility-review-badstate");
        let err = build_packet(&dir, "no-such-ref", &state, None).unwrap_err();
        assert!(err.contains("unknown base ref"));
        cleanup_test_dirs(&dir, &state);
    }

    #[test]
    fn run_log_section_parses_cargo_and_unittest_lines() {
        let state = unique_temp_dir("locaility-review-log");
        let logs = state.join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(
            logs.join("last-run.log"),
            "running\ntest result: ok. 5 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\ntest result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s\n\nRan 7 tests in 0.3s\nFAILED (failures=1)\nerror[E0308]: mismatched types\n",
        )
        .unwrap();
        let section = run_log_section(&state);
        assert!(section.contains("cargo test: 6 passed, 2 failed"));
        assert!(section.contains("python unittest: ran 7 tests, FAILED (failures=1)"));
        assert!(section.contains("errors in log (sliced):"));
        assert!(section.contains("error[E0308]"));
        crate::scorecard::cache::invalidate_state_dir(&state);
        let _ = fs::remove_dir_all(&state);
    }

    #[test]
    fn risk_summary_degrades_gracefully_without_config() {
        let dir = init_repo("locaility-review-risk");
        let state = unique_temp_dir("locaility-review-riskstate");
        fs::write(dir.join("a.txt"), "one\ntwo\nunsafe_block();\n").unwrap();
        let diff = git(&dir, &["diff", "HEAD"]).unwrap();
        // No config.json in the fresh state dir: the ask must fail softly.
        let note = fetch_risk_summary(&state, &diff);
        assert!(note.starts_with("risk summary unavailable:"));
        let packet = build_packet(&dir, "HEAD", &state, Some(&note)).unwrap();
        assert!(packet.contains("## Risk summary (local model)"));
        assert!(packet.contains("risk summary unavailable:"));
        assert!(packet.contains("- a.txt:3: unsafe_block();"));
        cleanup_test_dirs(&dir, &state);
    }

    #[test]
    fn marker_cap_and_text_truncation() {
        let long = "x".repeat(MARKER_TEXT_CAP + 10);
        let mut diff = String::from("+++ b/x.txt\n@@ -0,0 +1,40 @@\n");
        for i in 0..40 {
            diff.push_str(&format!("+TODO item {i} {long} tail past the cap\n"));
        }
        let markers = scan_diff_markers(&diff);
        assert_eq!(markers.len(), MARKER_CAP);
        assert!(markers[0].text.ends_with("..."));
        assert_eq!(markers[0].line, 1);
        assert_eq!(markers[29].line, 30);
    }

    #[test]
    fn auto_audit_fast_exits_on_empty_docs_and_low_risk_diffs_without_gateway() {
        let dir = init_repo("locaility-review-fastpath");
        let state = unique_temp_dir("locaility-review-faststate");

        // 1. Empty diff
        let p_empty =
            build_packet_with_audit(&dir, "HEAD", &state, audit::AuditMode::Auto, None).unwrap();
        assert!(!p_empty.contains("## Cross-model audit"));

        // 2. Pure markdown edit containing scary words
        fs::write(dir.join("README.md"), "# Docs\nunsafe RwLock jwt_token\n").unwrap();
        let p_docs =
            build_packet_with_audit(&dir, "HEAD", &state, audit::AuditMode::Auto, None).unwrap();
        assert!(!p_docs.contains("## Cross-model audit"));

        cleanup_test_dirs(&dir, &state);
    }

    #[test]
    fn auto_audit_infers_author_excludes_self_review_and_defers_cold_roi_swaps_to_cloud() {
        let dir = init_repo("locaility-review-defer");
        let state = unique_temp_dir("locaility-review-deferstate");

        let cfg_val = serde_json::json!({
            "runtime": "static",
            "gateway": {"port": 9},
            "slots": [
                {"name": "gpu0", "device": "gpu", "memory_gib": 24.0},
                {"name": "cpu0", "device": "cpu", "memory_gib": 32.0}
            ],
            "models": {
                "qwen4": {"tier": "large", "memory_gib": 20.0, "roles": ["code"]},
                "qwen-heavy-critic": {"tier": "large", "memory_gib": 28.0, "roles": ["critique"]}
            }
        });
        fs::write(
            state.join("config.json"),
            serde_json::to_string_pretty(&cfg_val).unwrap(),
        )
        .unwrap();

        // Seed usage table: qwen4 authored, followed by a prior unrelated review-packet row.
        let conn = crate::scorecard::store::open_readwrite(&state).unwrap();
        conn.execute_batch(&crate::usage::schema()).unwrap();
        let now = crate::clock::utc_now_iso();
        conn.execute(
            "INSERT INTO usage (ts, kind, agent, tag, model, stream) VALUES (?1, 'local', 'every-code', 'coding', 'qwen4', 0)",
            rusqlite::params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage (ts, kind, agent, tag, model, stream) VALUES (?1, 'local', 'review-packet', 'review-packet-audit', 'qwen-heavy-critic', 0)",
            rusqlite::params![now],
        )
        .unwrap();
        drop(conn);

        assert_eq!(
            audit::infer_recent_author_model(&state, None).as_deref(),
            Some("qwen4")
        );

        // Write a high-risk code diff (unsafe + auth + concurrency).
        fs::write(
            dir.join("auth.rs"),
            "pub fn check() {\n    unsafe { std::ptr::null::<u8>() };\n    let _m = std::sync::Mutex::new(1);\n    let _ = \"jwt_token\";\n}\n",
        )
        .unwrap();
        git(&dir, &["add", "auth.rs"]).unwrap();

        // Cold 28 GiB CPU load exceeds direct cloud review ROI -> defers cleanly without network hang!
        let packet =
            build_packet_with_audit(&dir, "HEAD", &state, audit::AuditMode::Auto, None).unwrap();
        assert!(packet.contains("## Cross-model audit (deferred to cloud reviewer)"));
        assert!(packet.contains("author model: qwen4"));
        assert!(packet.contains("unsafe_code"));
        assert!(packet.contains("cold_swap_exceeds_cloud_roi"));

        cleanup_test_dirs(&dir, &state);
    }

    #[test]
    fn auto_audit_deduplicates_already_audited_code_tree_and_invalidates_on_edit() {
        let dir = init_repo("locaility-review-dedup");
        let state = unique_temp_dir("locaility-review-dedupstate");
        fs::write(
            state.join("config.json"),
            "{\"runtime\":\"static\",\"gateway\":{\"port\":9}}",
        )
        .unwrap();

        fs::write(dir.join("lib.rs"), "pub unsafe fn ptr_op() {}\n").unwrap();
        let fp = crate::verify_receipt::compute_repo_code_fingerprint(&dir).unwrap();
        crate::hooks::state::record_critic_audit(&state, &dir, &fp, "qwen-critic", Some("qwen4"));

        let p1 =
            build_packet_with_audit(&dir, "HEAD", &state, audit::AuditMode::Auto, None).unwrap();
        assert!(
            p1.contains("already audited by qwen-critic"),
            "expected deduplication note in:\n{p1}"
        );

        // Editing code mutates fingerprint -> deduplication no longer suppresses audit assessment!
        fs::write(
            dir.join("lib.rs"),
            "pub unsafe fn ptr_op() { let _x = 2; }\n",
        )
        .unwrap();
        let p2 =
            build_packet_with_audit(&dir, "HEAD", &state, audit::AuditMode::Auto, None).unwrap();
        assert!(!p2.contains("already audited by qwen-critic"));

        cleanup_test_dirs(&dir, &state);
    }

    #[test]
    fn cli_flags_and_mcp_review_packet_support_audit_modes_and_legacy_risk_alias() {
        let parsed_default = parse_review_args(&[]).unwrap();
        assert_eq!(parsed_default.audit_mode, audit::AuditMode::Auto);

        let parsed_risk = parse_review_args(&["--risk".into()]).unwrap();
        assert_eq!(parsed_risk.audit_mode, audit::AuditMode::Always);

        let parsed_off =
            parse_review_args(&["--no-audit".into(), "--author-model".into(), "qwen4".into()])
                .unwrap();
        assert_eq!(parsed_off.audit_mode, audit::AuditMode::Off);
        assert_eq!(parsed_off.author_model.as_deref(), Some("qwen4"));

        let dir = init_repo("locaility-review-mcp");
        let state = unique_temp_dir("locaility-review-mcpstate");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let resp = rt
            .block_on(crate::mcp::tools_telemetry::call(
                "locaility_telemetry",
                &serde_json::json!({
                    "action": "review_packet",
                    "repo_dir": dir.to_string_lossy(),
                    "audit": "off"
                }),
                &state,
            ))
            .unwrap();
        assert_ne!(
            resp.get("isError").and_then(serde_json::Value::as_bool),
            Some(true)
        );

        cleanup_test_dirs(&dir, &state);
    }
}
