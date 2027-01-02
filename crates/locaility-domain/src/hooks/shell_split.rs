// crates/locaility-domain/src/hooks/shell_split.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Quote- and redirection-aware shell command splitting and unquoting helpers
//! shared across `hooks::guards`, `hooks::verify_gate`, and `verify_receipt`.

/// Split a shell command string on unquoted control operators (`;`, `\n`, `&&`,
/// `||`, `|`, and background `&`) while keeping quoted strings (`'...'`, `"..."`),
/// backslash escapes, and file-descriptor redirections (`2>&1`, `>&2`, `<&0`, `&>`)
/// intact inside their owning segment.
pub fn split_shell_segments(cmd: &str) -> Vec<&str> {
    let bytes = cmd.as_bytes();
    let mut segs = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'"' | b'\\') {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' if i + 1 < bytes.len() => {
                let nxt = bytes[i + 1];
                if nxt == b'\r' && bytes.get(i + 2) == Some(&b'\n') {
                    i += 3;
                    continue;
                }
                let prev_ws = i == 0 || bytes[i - 1].is_ascii_whitespace();
                if matches!(nxt, b'\n' | b'\'' | b'"' | b'\\' | b'|')
                    || (prev_ws && matches!(nxt, b';' | b'&'))
                {
                    i += 2;
                    continue;
                }
            }
            b'\'' => {
                in_single = true;
                i += 1;
                continue;
            }
            b'"' => {
                in_double = true;
                i += 1;
                continue;
            }
            b';' | b'\n' => {
                let s = cmd[start..i].trim();
                if !s.is_empty() {
                    segs.push(s);
                }
                i += 1;
                start = i;
                continue;
            }
            b'|' => {
                let s = cmd[start..i].trim();
                if !s.is_empty() {
                    segs.push(s);
                }
                if i + 1 < bytes.len() && bytes[i + 1] == b'|' {
                    i += 2;
                } else {
                    i += 1;
                }
                start = i;
                continue;
            }
            b'&' => {
                let prev = (i > 0).then(|| bytes[i - 1]);
                let next = bytes.get(i + 1).copied();
                // Redirection forms: 2>&1, >&2, <&0, &>file, &>>file
                if matches!(prev, Some(b'>' | b'<')) || next == Some(b'>') {
                    i += 1;
                    continue;
                }
                let s = cmd[start..i].trim();
                if !s.is_empty() {
                    segs.push(s);
                }
                if next == Some(b'&') {
                    i += 2;
                } else {
                    i += 1;
                }
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = cmd[start..].trim();
    if !tail.is_empty() {
        segs.push(tail);
    }
    segs
}

/// Tokenize a single shell segment on unquoted ASCII whitespace, stripping
/// surrounding single or double quotes while preserving interior spaces.
pub fn tokenize_unquoted(seg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut active = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = seg.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            active = true;
            continue;
        }
        if in_double {
            if c == '\\' {
                if let Some(&nxt) = chars.peek() {
                    if matches!(nxt, '"' | '\\' | '$' | '`') {
                        cur.push(chars.next().unwrap_or(nxt));
                        active = true;
                        continue;
                    }
                }
            }
            if c == '"' {
                in_double = false;
            } else {
                cur.push(c);
            }
            active = true;
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                active = true;
            }
            '"' => {
                in_double = true;
                active = true;
            }
            '\\' => match chars.peek().copied() {
                Some('\n') => {
                    chars.next();
                }
                Some('\r') => {
                    chars.next();
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                }
                Some(nxt @ ('"' | '\'' | ';' | '|' | '&')) => {
                    chars.next();
                    cur.push(nxt);
                    active = true;
                }
                Some(nxt @ (' ' | '\t')) if !looks_like_windows_path(&cur) => {
                    chars.next();
                    cur.push(nxt);
                    active = true;
                }
                _ => {
                    cur.push('\\');
                    active = true;
                }
            },
            c if c.is_ascii_whitespace() => {
                if active {
                    out.push(std::mem::take(&mut cur));
                    active = false;
                }
            }
            other => {
                cur.push(other);
                active = true;
            }
        }
    }
    if active {
        out.push(cur);
    }
    out
}

fn looks_like_windows_path(cur: &str) -> bool {
    let b = cur.as_bytes();
    cur.contains('\\') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// Compare an executable token against an expected binary stem across POSIX and
/// Windows (`/` and `\` separators plus optional `.exe` suffix).
pub fn bin_stem_eq(raw: &str, expected: &str) -> bool {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let stem = if base.len() > 4 && base[base.len() - 4..].eq_ignore_ascii_case(".exe") {
        &base[..base.len() - 4]
    } else {
        base
    };
    stem.eq_ignore_ascii_case(expected)
}

#[cfg(test)]
mod tests {
    use super::{split_shell_segments, tokenize_unquoted};

    #[test]
    fn preserves_unquoted_windows_backslash_paths_and_posix_escapes() {
        assert_eq!(
            tokenize_unquoted(
                r"git -C D:\a\_temp\locaility-verify-formats-repo-123 push -u origin main"
            ),
            vec![
                "git",
                "-C",
                r"D:\a\_temp\locaility-verify-formats-repo-123",
                "push",
                "-u",
                "origin",
                "main",
            ]
        );
        assert_eq!(
            tokenize_unquoted(r"git -C \\?\D:\a\_temp\repo push"),
            vec!["git", "-C", r"\\?\D:\a\_temp\repo", "push"]
        );
        assert_eq!(
            tokenize_unquoted(r"git -C D:\a\repo\ push"),
            vec!["git", "-C", r"D:\a\repo\", "push"]
        );
        assert_eq!(
            split_shell_segments(r"cd D:\a\repo\; git push"),
            vec![r"cd D:\a\repo\", "git push"]
        );
        assert_eq!(
            split_shell_segments(r"find . -exec echo {} \; && git push"),
            vec![r"find . -exec echo {} \;", "git push"]
        );
        assert_eq!(
            tokenize_unquoted(r"cd /tmp/my\ project/repo"),
            vec!["cd", "/tmp/my project/repo"]
        );
        let cont = "llm-use run --errors-only -- \\\r\n  cargo test --locked";
        assert_eq!(split_shell_segments(cont), vec![cont]);
        assert_eq!(
            tokenize_unquoted(cont),
            vec![
                "llm-use",
                "run",
                "--errors-only",
                "--",
                "cargo",
                "test",
                "--locked"
            ]
        );
    }
}
