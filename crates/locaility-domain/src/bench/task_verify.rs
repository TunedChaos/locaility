// crates/locaility-domain/src/bench/task_verify.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic benchmark task verifiers shared by `locaility bench ab` and
//! `locaility bench cloud` (`rust_test`, `json_review`, `markdown_changelog`,
//! and `cli_help`, zero LLM-as-judge).

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const FENCE: &str = "```";
const EN_DASH: char = '\u{2013}';
const EM_DASH: char = '\u{2014}';
const MAX_LINES: usize = 30;
const MAX_LINE_LENGTH: usize = 88;

#[derive(Debug, Clone)]
pub struct VerifyOutcome {
    pub ok: bool,
    pub error: String,
}

impl VerifyOutcome {
    pub fn pass() -> Self {
        Self {
            ok: true,
            error: String::new(),
        }
    }

    pub fn fail(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: msg.into(),
        }
    }
}

/// Extract the first fenced code block if present, else return trimmed raw text.
pub fn extract_code(raw_text: &str) -> String {
    let text = raw_text.replace('\r', "");
    let Some(open) = text.find(FENCE) else {
        return text.trim().to_string();
    };
    let Some(open_end_rel) = text[open..].find('\n') else {
        return text.trim().to_string();
    };
    let body_start = open + open_end_rel + 1;
    let close_needle = format!("\n{FENCE}");
    let body = match text[body_start..].find(&close_needle) {
        Some(close_rel) => &text[body_start..body_start + close_rel],
        None => &text[body_start..],
    };
    body.trim().to_string()
}

/// Scrub local user home directories and temporary benchmark paths from verifier errors.
pub fn scrub_verifier_output(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];
        let home_prefix = if rest.starts_with("/home/") {
            Some("/home/".len())
        } else if rest.starts_with("/Users/") {
            Some("/Users/".len())
        } else {
            None
        };
        if let Some(plen) = home_prefix {
            let after = &rest[plen..];
            let ulen = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                .count();
            if ulen > 0 {
                out.push_str("<home>");
                i += plen + ulen;
                continue;
            }
        }
        if rest.starts_with("/tmp/locaility-bench-cloud-") {
            let plen = "/tmp/locaility-bench-cloud-".len();
            let after = &rest[plen..];
            let slen = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                .count();
            if slen > 0 {
                out.push_str("<bench-tmp>");
                i += plen + slen;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn concise_output(stderr: &[u8], stdout: &[u8]) -> String {
    let mut merged = String::new();
    let err_s = String::from_utf8_lossy(stderr);
    let out_s = String::from_utf8_lossy(stdout);
    if !err_s.trim().is_empty() {
        merged.push_str(&err_s);
    }
    if !out_s.trim().is_empty() {
        if !merged.is_empty() {
            merged.push('\n');
        }
        merged.push_str(&out_s);
    }
    let scrubbed = scrub_verifier_output(&merged);
    let lines: Vec<&str> = scrubbed
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .take(MAX_LINES)
        .collect();
    lines.join("\n")
}

pub fn verify_task(task: &Value, reply_text: &str, workdir: Option<&Path>) -> VerifyOutcome {
    let verifier = task
        .get("verifier")
        .or_else(|| task.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("");
    match verifier {
        "rust_test" => verify_rust(task, reply_text, workdir),
        "json_review" => verify_json(task, reply_text),
        "markdown_changelog" => verify_text(task, reply_text, 0),
        "cli_help" => verify_text(task, reply_text, MAX_LINE_LENGTH),
        other => VerifyOutcome::fail(format!("unknown verifier: {other}")),
    }
}

fn verify_rust(task: &Value, reply_text: &str, workdir: Option<&Path>) -> VerifyOutcome {
    let Some(dir) = workdir else {
        return VerifyOutcome::fail("no workdir supplied for rust_test");
    };
    let extracted = extract_code(reply_text);
    if extracted.is_empty() {
        return VerifyOutcome::fail("empty Rust output");
    }
    if let Err(e) = fs::create_dir_all(dir) {
        return VerifyOutcome::fail(format!("cannot create workdir: {e}"));
    }
    let harness = task.get("harness").and_then(Value::as_str).unwrap_or("");
    let source = format!("{extracted}\n\n{harness}\n");
    let code_file = dir.join("solution.rs");
    let exe_name = if cfg!(windows) {
        "solution_test.exe"
    } else {
        "solution_test"
    };
    let bin_file = dir.join(exe_name);
    if let Err(e) = fs::write(&code_file, source) {
        return VerifyOutcome::fail(format!("cannot write solution.rs: {e}"));
    }

    let compile = match Command::new("rustc")
        .args(["--edition=2021", "--test"])
        .arg(&code_file)
        .arg("-o")
        .arg(&bin_file)
        .output()
    {
        Ok(o) => o,
        Err(e) => return VerifyOutcome::fail(format!("rustc execution failed: {e}")),
    };
    if !compile.status.success() {
        let detail = concise_output(&compile.stderr, &compile.stdout);
        let msg = if detail.is_empty() {
            "no output".to_string()
        } else {
            detail
        };
        return VerifyOutcome::fail(format!("rustc compile failed:\n{msg}"));
    }

    let run = match Command::new(&bin_file).arg("--nocapture").output() {
        Ok(o) => o,
        Err(e) => return VerifyOutcome::fail(format!("test binary execution failed: {e}")),
    };
    if !run.status.success() {
        let detail = concise_output(&run.stderr, &run.stdout);
        let msg = if detail.is_empty() {
            "no output".to_string()
        } else {
            detail
        };
        return VerifyOutcome::fail(format!("unit tests failed:\n{msg}"));
    }
    VerifyOutcome::pass()
}

fn verify_json(task: &Value, reply_text: &str) -> VerifyOutcome {
    let raw = extract_code(reply_text);
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => return VerifyOutcome::fail(format!("invalid JSON: {e}")),
    };
    let Some(findings) = parsed.get("findings").and_then(Value::as_array) else {
        return VerifyOutcome::fail("output is not valid JSON with a findings array");
    };
    let mut missing = Vec::new();
    if let Some(req) = task.get("required_categories").and_then(Value::as_array) {
        for cat_v in req {
            let Some(cat) = cat_v.as_str() else {
                continue;
            };
            let found = findings.iter().any(|f| {
                f.get("category").and_then(Value::as_str) == Some(cat)
                    && f.get("fix")
                        .and_then(Value::as_str)
                        .is_some_and(|fx| fx.trim().len() > 3)
            });
            if !found {
                missing.push(cat.to_string());
            }
        }
    }
    if !missing.is_empty() {
        return VerifyOutcome::fail(format!(
            "missing required findings categories: {}",
            missing.join(" ")
        ));
    }
    VerifyOutcome::pass()
}

fn verify_text(task: &Value, reply_text: &str, max_line_length: usize) -> VerifyOutcome {
    let text = reply_text.replace('\r', "");
    for (bad, code) in [(EN_DASH, "U+2013"), (EM_DASH, "U+2014")] {
        if let Some(at) = text.find(bad) {
            let line = text[..at].split('\n').count();
            return VerifyOutcome::fail(format!("forbidden dash {code} on line {line}"));
        }
    }
    let mut missing = Vec::new();
    if let Some(req) = task.get("required_tokens").and_then(Value::as_array) {
        for tok_v in req {
            if let Some(tok) = tok_v.as_str() {
                if !text.contains(tok) {
                    missing.push(format!("[{tok}]"));
                }
            }
        }
    }
    if !missing.is_empty() {
        return VerifyOutcome::fail(format!("missing required tokens: {}", missing.join(" ")));
    }
    if max_line_length > 0 {
        let longest = text
            .split('\n')
            .map(|l| l.chars().count())
            .max()
            .unwrap_or(0);
        if longest > max_line_length {
            return VerifyOutcome::fail(format!(
                "line length {longest} exceeds {max_line_length}-char limit"
            ));
        }
    }
    VerifyOutcome::pass()
}
