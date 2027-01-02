// crates/locaility-core/src/http/error_slice.rs
//! Deterministic error slicer for build and test logs: pulls the failing
//! lines and their tight context out of mixed Rust, Python, TS/JS, Go, C/C++,
//! and generic test-failure output. Bounded (~80 lines) and deduplicated so
//! an agent sees the failures without the surrounding noise.

use std::collections::HashSet;

/// Hard cap on output lines so a huge log never floods the caller.
pub const MAX_LINES: usize = 80;
/// Context lines kept after a Rust "error[...]" / "error:" line.
const MAX_CONTEXT: usize = 4;

/// Extract error lines (with tight context for Rust and Python blocks) from a
/// captured build or test log. Order is preserved; duplicates are dropped.
pub fn extract_errors(log_text: &str) -> Vec<String> {
    let lines: Vec<&str> = log_text.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut i = 0;
    while i < lines.len() && out.len() < MAX_LINES {
        let trimmed = lines[i].trim_start();
        if is_rust_error_start(trimmed) {
            i = push_rust_block(&lines, i, &mut out, &mut seen);
            continue;
        }
        if trimmed.contains("Traceback (most recent call last):") {
            i = push_python_block(&lines, i, &mut out, &mut seen);
            continue;
        }
        if is_single_line_error(trimmed) {
            push_line(lines[i], &mut out, &mut seen);
        }
        i += 1;
    }
    out
}

fn is_rust_error_start(trimmed: &str) -> bool {
    trimmed.starts_with("error[E") || trimmed.starts_with("error:")
}

/// Single-line error patterns: TS/JS runtime and compiler errors, Go position
/// errors, C/C++ position errors and fatal errors, generic test failures.
fn is_single_line_error(trimmed: &str) -> bool {
    trimmed.contains("error TS")
        || trimmed.starts_with("SyntaxError:")
        || trimmed.starts_with("TypeError:")
        || trimmed.starts_with("ReferenceError:")
        || has_go_pos(trimmed)
        || has_cc_pos_error(trimmed)
        || trimmed.contains("fatal error:")
        || is_test_failure(trimmed)
}

fn is_test_failure(trimmed: &str) -> bool {
    trimmed.starts_with("FAIL ")
        || trimmed.starts_with("FAILED ")
        || trimmed.contains("AssertionError")
        || trimmed.starts_with("failures:")
}

/// True when the line holds a Go "<file>.go:<line>:<col>:" position.
fn has_go_pos(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.len() < 4 {
        return false;
    }
    (0..=bytes.len() - 4).any(|i| bytes[i..i + 4] == *b".go:" && go_pos_at(bytes, i + 4))
}

/// "<digits>:<digits>:" starting at `from`.
fn go_pos_at(bytes: &[u8], from: usize) -> bool {
    let Some(after_first) = digit_run(bytes, from) else {
        return false;
    };
    if bytes.get(after_first) != Some(&b':') {
        return false;
    }
    let Some(after_second) = digit_run(bytes, after_first + 1) else {
        return false;
    };
    bytes.get(after_second) == Some(&b':')
}

/// ":<digits>:<digits>: error:" starting anywhere in the line (C/C++ style).
fn has_cc_pos_error(line: &str) -> bool {
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] != b':' {
            continue;
        }
        let Some(after_first) = digit_run(bytes, i + 1) else {
            continue;
        };
        if bytes.get(after_first) != Some(&b':') {
            continue;
        }
        let Some(after_second) = digit_run(bytes, after_first + 1) else {
            continue;
        };
        if bytes.get(after_second) != Some(&b':') {
            continue;
        }
        if line[after_second + 1..].starts_with(" error:") {
            return true;
        }
    }
    false
}

/// Length of the digit run starting at `from`, or None when there are none.
fn digit_run(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > from {
        Some(i)
    } else {
        None
    }
}

/// A Rust error line plus up to MAX_CONTEXT following context lines, stopping
/// at a blank line, a "note" boundary, or the next error line. Returns the
/// index after the block.
fn push_rust_block<'a>(
    lines: &[&'a str],
    start: usize,
    out: &mut Vec<String>,
    seen: &mut HashSet<&'a str>,
) -> usize {
    push_line(lines[start], out, seen);
    let mut i = start + 1;
    let mut context = 0;
    while context < MAX_CONTEXT && i < lines.len() && out.len() < MAX_LINES {
        let trimmed = lines[i].trim_start();
        if trimmed.is_empty() || trimmed.starts_with("note") || is_any_error_start(trimmed) {
            break;
        }
        push_line(lines[i], out, seen);
        context += 1;
        i += 1;
    }
    i
}

fn is_any_error_start(trimmed: &str) -> bool {
    is_rust_error_start(trimmed)
        || trimmed.contains("Traceback (most recent call last):")
        || is_single_line_error(trimmed)
}

/// A Python traceback from its "Traceback (most recent call last):" header
/// through the trailing non-indented exception line. Returns the next index.
fn push_python_block<'a>(
    lines: &[&'a str],
    start: usize,
    out: &mut Vec<String>,
    seen: &mut HashSet<&'a str>,
) -> usize {
    push_line(lines[start], out, seen);
    let mut i = start + 1;
    while i < lines.len() && out.len() < MAX_LINES {
        let raw = lines[i];
        if raw.trim_start().is_empty() {
            break;
        }
        let indented = raw.starts_with(' ') || raw.starts_with('\t');
        push_line(raw, out, seen);
        i += 1;
        if !indented {
            // The non-indented line is the exception itself; the block ends.
            break;
        }
    }
    i
}

fn push_line<'a>(line: &'a str, out: &mut Vec<String>, seen: &mut HashSet<&'a str>) {
    if seen.contains(line) || out.len() >= MAX_LINES {
        return;
    }
    seen.insert(line);
    out.push(line.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_errors_with_context() {
        let log = "   Compiling foo v0.1.0\nwarning: unused import\nerror[E0425]: cannot find value `x`\n --> src/main.rs:3:5\n  |\n3 |     foo(x);\n  |         ^ not found\n\nerror: could not compile `foo`\n";
        let out = extract_errors(log);
        assert_eq!(out[0], "error[E0425]: cannot find value `x`");
        assert!(out.contains(&" --> src/main.rs:3:5".to_string()));
        assert!(out.contains(&"error: could not compile `foo`".to_string()));
        // Context stops at the blank line, so no "could not compile" context.
        assert!(!out.contains(&"warning: unused import".to_string()));
    }

    #[test]
    fn rust_context_stops_at_four_lines_and_next_error() {
        let log = "error[E0001]: first\nctx1\nctx2\nctx3\nctx4\nctx5\nerror[E0002]: second\n";
        let out = extract_errors(log);
        // error[E0001] + ctx1..ctx4 + error[E0002]; ctx5 is cut off.
        assert_eq!(out.len(), 6);
        assert!(!out.contains(&"ctx5".to_string()));
    }

    #[test]
    fn extracts_python_traceback_block() {
        let log = "ok line\nTraceback (most recent call last):\n  File \"app.py\", line 12, in handler\n    do_thing()\nKeyError: 'missing'\nafter\n";
        let out = extract_errors(log);
        assert_eq!(
            out,
            vec![
                "Traceback (most recent call last):",
                "  File \"app.py\", line 12, in handler",
                "    do_thing()",
                "KeyError: 'missing'",
            ]
        );
    }

    #[test]
    fn extracts_ts_js_and_test_failures() {
        let log = "src/app.ts:3:10 - error TS2304: Cannot find name 'foo'.\nTypeError: x is not a function\nFAIL tests/test_a.py::test_b - AssertionError: boom\nFAILED tests/test_c.py::test_d\nfailures:\n    test_e\n";
        let out = extract_errors(log);
        assert_eq!(out.len(), 5);
        assert!(out[0].contains("error TS2304"));
        assert!(out.contains(&"failures:".to_string()));
    }

    #[test]
    fn extracts_go_and_c_errors() {
        let log = "internal/foo.go:12:5: undefined: bar\nmain.cpp:4:3: error: expected ';'\nfatal error: stdio.h: No such file or directory\nnot.go:12:x: nope\n";
        let out = extract_errors(log);
        assert_eq!(out.len(), 3);
        assert!(out[0].contains("undefined: bar"));
        assert!(out[1].contains("expected ';'"));
        assert!(out[2].starts_with("fatal error:"));
    }

    #[test]
    fn deduplicates_and_bounds_output() {
        let log = "TypeError: x is not a function\n".repeat(200);
        let out = extract_errors(&log);
        assert_eq!(out.len(), 1);
        let many: Vec<String> = (0..300)
            .map(|i| format!("error[E{i:04}]: boom {i}"))
            .collect();
        let out = extract_errors(&many.join("\n"));
        assert_eq!(out.len(), MAX_LINES);
    }

    #[test]
    fn clean_log_yields_nothing() {
        let log = "   Compiling foo\n    Finished dev [unoptimized]\ntest result: ok. 3 passed\n";
        assert!(extract_errors(log).is_empty());
    }
}
