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

use crate::cli_ask::{ask_single, SingleAskParams};
use crate::cli_run::default_log_path;
use crate::error_slice::extract_errors;

/// Markers on added lines are capped so the packet stays compact.
const MARKER_CAP: usize = 30;
/// The risk ask only sees at most this many diff lines.
const RISK_DIFF_CAP: usize = 400;
const RISK_MAX_TOKENS: u64 = 512;
/// Marker text is trimmed to this many characters.
const MARKER_TEXT_CAP: usize = 120;

const REVIEW_USAGE: &str = "locaility review-packet [--base REF] [--out PATH] [--risk]

  --base REF    base ref to diff against (default: HEAD, i.e. uncommitted changes)
  --out PATH    write the packet to PATH instead of stdout
  --risk        ask the local model for a short risk summary of the diff";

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

/// Ask the local model (through the same path as llm-ask) for a short risk
/// summary of a bounded diff. Never fails the packet: errors become a note.
fn fetch_risk_summary(state_dir: &Path, diff: &str) -> String {
    let bounded: String = diff
        .lines()
        .take(RISK_DIFF_CAP)
        .collect::<Vec<_>>()
        .join("\n");
    let prompt = format!(
        "You are preparing a review for a cloud reviewer. Summarize the risks in this diff in at most 6 short bullets: behavior changes, risky or untested areas, and anything the reviewer should check closely. If the diff is empty, say there is nothing to review.\n\n{bounded}"
    );
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => return format!("risk summary unavailable: {e}"),
    };
    let params = SingleAskParams {
        model: "auto".to_string(),
        prompt,
        system: None,
        files: vec![],
        max_tokens: Some(RISK_MAX_TOKENS),
        temp: None,
        json_mode: false,
        tag: Some("review-packet".to_string()),
        task: None,
        tier: None,
        agent: Some("review-packet".to_string()),
        node: None,
        slot: None,
        strict_pin: false,
        allow_swap: false,
        optimize: None,
        down: false,
    };
    match rt.block_on(ask_single(state_dir, params)) {
        Ok(text) => {
            let t = text.trim();
            if t.is_empty() {
                "risk summary unavailable: empty answer".to_string()
            } else {
                t.to_string()
            }
        }
        Err(e) => format!("risk summary unavailable: {e}"),
    }
}

/// Build the full markdown packet. `risk_text` is Some only when --risk was
/// requested: either the model's summary or an "unavailable" note.
pub(crate) fn build_packet(
    repo: &Path,
    base: &str,
    state_dir: &Path,
    risk_text: Option<&str>,
) -> Result<String, String> {
    let head = short_sha(repo, "HEAD")
        .map_err(|_| "repository has no commits; nothing to review".to_string())?;
    let base_sha = short_sha(repo, base)?;
    let stat = git(repo, &["diff", "--stat", base])?;
    let diff = git(repo, &["diff", base])?;
    let untracked = untracked(repo)?;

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
        for rel in &untracked {
            let n = fs::read(repo.join(rel))
                .map(|d| count_lines(&d))
                .unwrap_or(0);
            out.push_str(&format!("- {rel} ({n} lines)\n"));
        }
    }

    out.push_str("\n## Last run (tests / clippy)\n\n");
    out.push_str(&run_log_section(state_dir));

    let mut markers = scan_diff_markers(&diff);
    for rel in &untracked {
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

    if let Some(risk) = risk_text {
        out.push_str("\n## Risk summary (local model)\n\n");
        out.push_str(risk.trim());
        out.push('\n');
    }
    Ok(out)
}

pub fn cmd_review_packet(argv: &[String], state_dir: &Path) -> i32 {
    let mut base = "HEAD".to_string();
    let mut out_path: Option<PathBuf> = None;
    let mut risk = false;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "-h" | "--help" => {
                println!("{REVIEW_USAGE}");
                return 0;
            }
            "--base" | "--out" => {
                i += 1;
                let val = match argv.get(i) {
                    Some(v) => v.clone(),
                    None => {
                        eprintln!("locaility review-packet: {} needs a value", argv[i - 1]);
                        return 2;
                    }
                };
                if argv[i - 1] == "--base" {
                    base = val;
                } else {
                    out_path = Some(PathBuf::from(val));
                }
            }
            "--risk" => risk = true,
            other => {
                eprintln!("locaility review-packet: unknown option '{other}'\n{REVIEW_USAGE}");
                return 2;
            }
        }
        i += 1;
    }
    let repo = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("locaility review-packet: {e}");
            return 2;
        }
    };
    // The risk ask needs the diff text; fetch it before building the packet so
    // the model call happens once and its failure note lands in the packet.
    let risk_text = if risk {
        match git(&repo, &["diff", &base]) {
            Ok(diff) => fetch_risk_summary(state_dir, &diff),
            Err(e) => format!("risk summary unavailable: {e}"),
        }
    } else {
        String::new()
    };
    let risk_ref = if risk { Some(risk_text.as_str()) } else { None };
    let packet = match build_packet(&repo, &base, state_dir, risk_ref) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("locaility review-packet: {e}");
            return 2;
        }
    };
    match out_path {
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

        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn unknown_base_ref_is_an_error() {
        let dir = init_repo("locaility-review-badbase");
        let state = unique_temp_dir("locaility-review-badstate");
        let err = build_packet(&dir, "no-such-ref", &state, None).unwrap_err();
        assert!(err.contains("unknown base ref"));
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&state).unwrap();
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
        fs::remove_dir_all(&state).unwrap();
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
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&state).unwrap();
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
}
