// crates/locaility-core/src/scrub.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure `std` PII and prose-dash scrubbing scanners (personal home paths,
//! RFC 1918 private IPs, secret tokens, em/en-dashes, local hostname, and
//! optional `scripts/scrub-extra.txt`) shared by profile sanitization and
//! benchmark exports.

use std::fs;

const REDACTED: &str = "[REDACTED]";
const EXTRA_PATTERNS_FILE: &str = "scripts/scrub-extra.txt";

const RULE_HOME_PATH: &str = "personal home path";
const RULE_PRIVATE_IP: &str = "private IP address";
const RULE_TOKEN: &str = "token-like string";
const RULE_EM_DASH: &str = "em dash";
const RULE_EN_DASH: &str = "en dash";
const RULE_HOSTNAME: &str = "local hostname";
const RULE_EXTRA: &str = "extra pattern";

/// Replace all sensitive matches in `text` with `[REDACTED]`.
pub fn sanitize_string(text: &str, hostname: Option<&str>, extra: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap();
        let w = ch.len_utf8();
        if ch == '\u{2014}' || ch == '\u{2013}' {
            out.push_str(REDACTED);
            i += w;
            continue;
        }
        if let Some(end) = home_path_end(bytes, i) {
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        if let Some(end) = token_match_end(bytes, i) {
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        if let Some(end) = private_ip_end(bytes, i) {
            out.push_str(REDACTED);
            i = end;
            continue;
        }
        if let Some(host) = active_hostname(hostname) {
            if starts_ignore_case(bytes, i, host.as_bytes()) {
                out.push_str(REDACTED);
                i += host.len();
                continue;
            }
        }
        if let Some(pat) = extra
            .iter()
            .find(|p| !p.is_empty() && text[i..].starts_with(p.as_str()))
        {
            out.push_str(REDACTED);
            i += pat.len();
            continue;
        }
        out.push(ch);
        i += w;
    }
    out
}

/// Return deduplicated rule names for any scrub violation found in `text`.
pub fn find_scrub_violations(text: &str, hostname: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut hits = Vec::new();
    let mut push_unique = |name: &str| {
        if !hits.iter().any(|h: &String| h == name) {
            hits.push(name.to_string());
        }
    };
    let bytes = text.as_bytes();
    let mut i = 0;
    let host = active_hostname(hostname);
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap();
        if ch == '\u{2014}' {
            push_unique(RULE_EM_DASH);
        } else if ch == '\u{2013}' {
            push_unique(RULE_EN_DASH);
        }
        if home_path_end(bytes, i).is_some() {
            push_unique(RULE_HOME_PATH);
        }
        if private_ip_end(bytes, i).is_some() {
            push_unique(RULE_PRIVATE_IP);
        }
        if token_match_end(bytes, i).is_some() {
            push_unique(RULE_TOKEN);
        }
        if let Some(h) = host {
            if starts_ignore_case(bytes, i, h.as_bytes()) {
                push_unique(RULE_HOSTNAME);
            }
        }
        if extra
            .iter()
            .any(|p| !p.is_empty() && text[i..].starts_with(p.as_str()))
        {
            push_unique(RULE_EXTRA);
        }
        i += ch.len_utf8();
    }
    hits
}

/// Verify no scrub rule matches `text`.
pub fn verify_scrubbed(
    text: &str,
    hostname: Option<&str>,
    extra: &[String],
) -> Result<(), Vec<String>> {
    let hits = find_scrub_violations(text, hostname, extra);
    if hits.is_empty() {
        Ok(())
    } else {
        Err(hits)
    }
}

fn active_hostname(hostname: Option<&str>) -> Option<&str> {
    hostname
        .map(str::trim)
        .filter(|h| h.len() >= 3 && !h.eq_ignore_ascii_case("localhost"))
}

fn starts_ignore_case(haystack: &[u8], offset: usize, needle: &[u8]) -> bool {
    haystack.len() >= offset + needle.len()
        && haystack[offset..offset + needle.len()].eq_ignore_ascii_case(needle)
}

fn home_path_end(bytes: &[u8], i: usize) -> Option<usize> {
    let (prefix_len, allow_upper) = if bytes[i..].starts_with(b"/home/") {
        (6, false)
    } else if bytes[i..].starts_with(b"/Users/") {
        (7, true)
    } else {
        return None;
    };
    let first = *bytes.get(i + prefix_len)?;
    let valid_first = first.is_ascii_lowercase() || (allow_upper && first.is_ascii_uppercase());
    if !valid_first {
        return None;
    }
    let mut end = i + prefix_len;
    while end < bytes.len()
        && !matches!(
            bytes[end],
            b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b',' | b')' | b']'
        )
    {
        end += 1;
    }
    Some(end)
}

fn private_ip_end(bytes: &[u8], i: usize) -> Option<usize> {
    if !bytes[i].is_ascii_digit() {
        return None;
    }
    if i > 0 && (bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.') {
        return None;
    }
    let mut pos = i;
    let mut octets = [0u16; 4];
    for (idx, slot) in octets.iter_mut().enumerate() {
        let start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() && pos - start < 4 {
            pos += 1;
        }
        if pos == start {
            return None;
        }
        let s = std::str::from_utf8(&bytes[start..pos]).ok()?;
        let val: u16 = s.parse().ok()?;
        if val > 255 {
            return None;
        }
        *slot = val;
        if idx < 3 {
            if bytes.get(pos) != Some(&b'.') {
                return None;
            }
            pos += 1;
        }
    }
    if pos < bytes.len() && (bytes[pos].is_ascii_digit() || bytes[pos] == b'.') {
        return None;
    }
    let is_private = octets[0] == 10
        || (octets[0] == 192 && octets[1] == 168)
        || (octets[0] == 172 && (16..=31).contains(&octets[1]));
    is_private.then_some(pos)
}

fn token_match_end(bytes: &[u8], i: usize) -> Option<usize> {
    let rules: [(&[u8], usize, bool); 4] = [
        (b"sk-", 20, false),
        (b"hf_", 20, false),
        (b"ghp_", 20, false),
        (b"AKIA", 16, true),
    ];
    for (prefix, min_len, upper_only) in rules {
        if !bytes[i..].starts_with(prefix) {
            continue;
        }
        let start = i + prefix.len();
        let mut end = start;
        while end < bytes.len() {
            let b = bytes[end];
            let ok = if upper_only {
                b.is_ascii_uppercase() || b.is_ascii_digit()
            } else {
                b.is_ascii_alphanumeric()
            };
            if !ok {
                break;
            }
            end += 1;
        }
        if end - start >= min_len {
            return Some(end);
        }
    }
    None
}

/// Best-effort local hostname for export scrubbing.
pub fn local_hostname() -> Option<String> {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .or_else(|| {
            fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|h| !h.is_empty())
        })
}

/// Load optional extra scrub patterns from `scripts/scrub-extra.txt`.
pub fn load_extra_patterns() -> Vec<String> {
    let Ok(raw) = fs::read_to_string(EXTRA_PATTERNS_FILE) else {
        return Vec::new();
    };
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}
