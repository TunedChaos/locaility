// crates/locaility-core/src/http/secrets.rs
//! Request secret guard: scans JSON request-body string values for common
//! credential patterns (API keys, tokens, private key blocks) so secrets are
//! never forwarded to a backend or written to the usage log. Zero external
//! crates: a byte scanner over ASCII prefixes with token-tail charsets.
//!
//! Modes: "redact" replaces each matched token in place with
//! "[REDACTED:<KIND>]", "block" refuses the request by reporting the detected
//! kinds (never the secret bytes), "off" skips the scan. Unknown modes behave
//! like "redact", the safe default.

use std::collections::BTreeSet;

use serde_json::Value;

/// One matched span: the byte range [start, end) inside a string plus its
/// kind. Spans are ASCII-delimited, so slicing at their edges is always on a
/// character boundary.
#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
    kind: &'static str,
}

/// Scan one string value and return its non-overlapping secret spans,
/// longest-span-first when starts collide.
fn scan_string(s: &str) -> Vec<Span> {
    let bytes = s.as_bytes();
    let mut spans: Vec<Span> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        // Cheap gate: every pattern starts with one of these bytes.
        if matches!(b, b's' | b'g' | b'h' | b'A' | b'x' | b'-') {
            if let Some(span) = match_at(bytes, i) {
                spans.push(span);
                i = span.end;
                continue;
            }
        }
        i += 1;
    }
    // Sort by start, then longest first, and drop spans nested in an accepted
    // one (greedy left-to-right).
    spans.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    let mut kept: Vec<Span> = Vec::with_capacity(spans.len());
    let mut covered = 0usize;
    for span in spans {
        if span.start >= covered {
            covered = span.end;
            kept.push(span);
        }
    }
    kept
}

/// Try every prefix at `i` (longest first) and return the first match.
fn match_at(bytes: &[u8], i: usize) -> Option<Span> {
    if prefix_at(bytes, i, b"github_pat_") {
        return token_tail(
            bytes,
            i,
            i + b"github_pat_".len(),
            Tail::AlnumUnderscore,
            20,
            "GITHUB_TOKEN",
        );
    }
    if prefix_at(bytes, i, b"sk-ant-") {
        return token_tail(
            bytes,
            i,
            i + b"sk-ant-".len(),
            Tail::AlnumDashUnderscore,
            20,
            "ANTHROPIC_KEY",
        );
    }
    if prefix_at(bytes, i, b"xoxb-")
        || prefix_at(bytes, i, b"xoxp-")
        || prefix_at(bytes, i, b"xoxa-")
        || prefix_at(bytes, i, b"xoxr-")
        || prefix_at(bytes, i, b"xoxs-")
    {
        return token_tail(bytes, i, i + 5, Tail::AlnumDash, 16, "SLACK_TOKEN");
    }
    if prefix_at(bytes, i, b"ghp_") {
        return token_tail(
            bytes,
            i,
            i + b"ghp_".len(),
            Tail::AlnumUnderscore,
            20,
            "GITHUB_TOKEN",
        );
    }
    if prefix_at(bytes, i, b"hf_") {
        return token_tail(
            bytes,
            i,
            i + b"hf_".len(),
            Tail::AlnumUnderscore,
            20,
            "HF_TOKEN",
        );
    }
    if prefix_at(bytes, i, b"AKIA") {
        return aws_key(bytes, i);
    }
    if prefix_at(bytes, i, b"sk-") {
        return token_tail(bytes, i, i + 3, Tail::AlnumDashUnderscore, 20, "OPENAI_KEY");
    }
    if prefix_at(bytes, i, b"-----BEGIN") {
        return private_key_block(bytes, i);
    }
    None
}

fn prefix_at(bytes: &[u8], i: usize, prefix: &[u8]) -> bool {
    bytes.len() >= i + prefix.len() && &bytes[i..i + prefix.len()] == prefix
}

#[derive(Clone, Copy)]
enum Tail {
    /// [A-Za-z0-9_-]
    AlnumDashUnderscore,
    /// [A-Za-z0-9-]
    AlnumDash,
    /// [A-Za-z0-9_]
    AlnumUnderscore,
    /// [A-Z0-9]
    UpperAlnum,
}

fn tail_byte(tail: Tail, b: u8) -> bool {
    match tail {
        Tail::AlnumDashUnderscore => b.is_ascii_alphanumeric() || b == b'-' || b == b'_',
        Tail::AlnumDash => b.is_ascii_alphanumeric() || b == b'-',
        Tail::AlnumUnderscore => b.is_ascii_alphanumeric() || b == b'_',
        Tail::UpperAlnum => b.is_ascii_uppercase() || b.is_ascii_digit(),
    }
}

/// Consume a token tail of at least `min` tail-charset bytes after the prefix
/// that starts at `prefix_start`. The span covers prefix plus tail.
fn token_tail(
    bytes: &[u8],
    prefix_start: usize,
    mut j: usize,
    tail: Tail,
    min: usize,
    kind: &'static str,
) -> Option<Span> {
    let start = j;
    while j < bytes.len() && tail_byte(tail, bytes[j]) {
        j += 1;
    }
    if j - start >= min {
        Some(Span {
            start: prefix_start,
            end: j,
            kind,
        })
    } else {
        None
    }
}

/// AKIA followed by exactly 16 uppercase alphanumerics; a 17th uppercase
/// alnum byte means this is not an AWS key id, so the match is rejected.
fn aws_key(bytes: &[u8], i: usize) -> Option<Span> {
    let start = i + 4;
    let end = start + 16;
    if bytes.len() < end {
        return None;
    }
    if !bytes[start..end]
        .iter()
        .all(|b| tail_byte(Tail::UpperAlnum, *b))
    {
        return None;
    }
    if bytes.len() > end && tail_byte(Tail::UpperAlnum, bytes[end]) {
        return None;
    }
    Some(Span {
        start: i,
        end,
        kind: "AWS_KEY",
    })
}

/// A "-----BEGIN <x> PRIVATE KEY-----" block through its matching
/// "-----END <x> PRIVATE KEY-----" line. A BEGIN header with no END line is
/// left alone (it is not a complete key).
fn private_key_block(bytes: &[u8], i: usize) -> Option<Span> {
    const PK: &[u8] = b"PRIVATE KEY-----";
    let header_tail = find_sub(bytes, i + b"-----BEGIN".len(), PK)?;
    let end_marker = find_sub(bytes, header_tail + PK.len(), b"-----END")?;
    let footer_tail = find_sub(bytes, end_marker + b"-----END".len(), PK)?;
    // Cover the footer line's trailing newline too, so redaction removes the
    // whole line rather than leaving a bare newline behind.
    let mut end = footer_tail + PK.len();
    if bytes.get(end) == Some(&b'\n') {
        end += 1;
    } else if bytes.get(end) == Some(&b'\r') && bytes.get(end + 1) == Some(&b'\n') {
        end += 2;
    }
    Some(Span {
        start: i,
        end,
        kind: "PRIVATE_KEY",
    })
}

fn find_sub(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if from >= haystack.len() || needle.len() > haystack.len() - from {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// Replace every accepted span in `s` with "[REDACTED:<KIND>]". Returns the
/// replacement count and the new string.
fn redact_string(s: &str) -> (String, usize) {
    let spans = scan_string(s);
    if spans.is_empty() {
        return (s.to_string(), 0);
    }
    let mut out = String::with_capacity(s.len());
    let mut last = 0usize;
    for span in &spans {
        out.push_str(&s[last..span.start]);
        out.push_str(&format!("[REDACTED:{}]", span.kind));
        last = span.end;
    }
    out.push_str(&s[last..]);
    (out, spans.len())
}

/// Walk every string value in the JSON tree, collecting detected kinds.
fn collect_kinds(value: &Value, kinds: &mut BTreeSet<&'static str>) {
    match value {
        Value::String(s) => {
            for span in scan_string(s) {
                kinds.insert(span.kind);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_kinds(item, kinds);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_kinds(v, kinds);
            }
        }
        _ => {}
    }
}

/// Walk every string value in the JSON tree, redacting matches in place.
/// Returns the total number of replaced tokens.
fn redact_value(value: &mut Value) -> usize {
    match value {
        Value::String(s) => {
            let (new, count) = redact_string(s);
            *s = new;
            count
        }
        Value::Array(items) => items.iter_mut().map(redact_value).sum(),
        Value::Object(map) => map.values_mut().map(redact_value).sum(),
        _ => 0,
    }
}

/// Scan a parsed request body according to `mode`. "off" is a no-op; "block"
/// returns Err with the sorted, deduplicated kinds when any secret is found
/// and leaves the body untouched; "redact" (and any unknown mode) replaces
/// matched tokens in place and returns the replacement count.
pub fn scan_and_apply(body_json: &mut Value, mode: &str) -> Result<usize, Vec<String>> {
    match mode {
        "off" => Ok(0),
        "block" => {
            let mut kinds = BTreeSet::new();
            collect_kinds(body_json, &mut kinds);
            if kinds.is_empty() {
                Ok(0)
            } else {
                Err(kinds.into_iter().map(str::to_string).collect())
            }
        }
        _ => {
            let count = redact_value(body_json);
            Ok(count)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_anthropic_and_openai_keys() {
        let s = "key sk-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWXYZ and sk-".to_string() + &"a".repeat(24);
        let spans = scan_string(&s);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].kind, "ANTHROPIC_KEY");
        assert_eq!(spans[1].kind, "OPENAI_KEY");
    }

    #[test]
    fn anthropic_prefix_is_not_double_counted_as_openai() {
        let s = format!("sk-ant-{}", "x".repeat(24));
        let spans = scan_string(&s);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, "ANTHROPIC_KEY");
    }

    #[test]
    fn short_tails_do_not_match() {
        let s = format!("sk-{}", "a".repeat(19));
        assert!(scan_string(&s).is_empty());
        let s = format!("sk-{}", "a".repeat(20));
        assert_eq!(scan_string(&s).len(), 1);
    }

    #[test]
    fn detects_github_tokens() {
        let s = format!("ghp_{}", "a".repeat(36));
        assert_eq!(scan_string(&s)[0].kind, "GITHUB_TOKEN");
        let s = format!("github_pat_{}", "b".repeat(30));
        assert_eq!(scan_string(&s)[0].kind, "GITHUB_TOKEN");
        let s = format!("ghp_{}", "c".repeat(5));
        assert!(scan_string(&s).is_empty());
    }

    #[test]
    fn aws_key_needs_exactly_16_upper_alnum() {
        let s = format!("AKIA{}", "A".repeat(16));
        assert_eq!(scan_string(&s)[0].kind, "AWS_KEY");
        let s = format!("AKIA{}", "A".repeat(17));
        assert!(scan_string(&s).is_empty());
        let s = format!("AKIA{}abc", "A".repeat(16));
        assert_eq!(scan_string(&s)[0].kind, "AWS_KEY");
        let s = format!("AKIA{}", "a".repeat(16));
        assert!(scan_string(&s).is_empty());
    }

    #[test]
    fn detects_slack_tokens() {
        for prefix in ["xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-"] {
            let s = format!("{prefix}{}", "1".repeat(16));
            let spans = scan_string(&s);
            assert_eq!(spans.len(), 1, "{prefix}");
            assert_eq!(spans[0].kind, "SLACK_TOKEN");
        }
        let s = format!("xoxb-{}", "1".repeat(15));
        assert!(scan_string(&s).is_empty());
    }

    #[test]
    fn detects_private_key_block() {
        let s = "-----BEGIN RSA PRIVATE KEY-----\nMIIEow\nxyz\n-----END RSA PRIVATE KEY-----\n";
        let spans = scan_string(s);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].kind, "PRIVATE_KEY");
        assert_eq!(spans[0].end, s.len());
        // A certificate header is not a private key.
        let s = "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----\n";
        assert!(scan_string(s).is_empty());
        // A BEGIN with no END is left alone.
        let s = "-----BEGIN OPENSSH PRIVATE KEY-----\ntruncated";
        assert!(scan_string(s).is_empty());
    }

    #[test]
    fn off_mode_is_a_noop() {
        let mut body = json!({"messages": [{"content": "sk-"}]});
        let original = body.clone();
        let count = scan_and_apply(&mut body, "off").unwrap();
        assert_eq!(count, 0);
        assert_eq!(body, original);
    }

    #[test]
    fn block_mode_reports_kinds_without_leaking_secrets() {
        let gh = format!("use ghp_{} please", "a".repeat(20));
        let sk = format!("sk-{}", "a".repeat(20));
        let mut body = json!({
            "model": "m",
            "messages": [
                {"role": "user", "content": gh},
                {"role": "system", "content": [{"text": sk}]}
            ]
        });
        let err = scan_and_apply(&mut body, "block").unwrap_err();
        assert_eq!(err, vec!["GITHUB_TOKEN", "OPENAI_KEY"]);
        // The body is untouched and the error carries no secret bytes.
        assert!(body.to_string().contains("ghp_"));
        assert!(!err.iter().any(|k| k.contains("ghp_")));
    }

    #[test]
    fn redact_mode_replaces_nested_tokens() {
        let sk = format!("hi sk-{}", "a".repeat(20));
        let gh = format!("ghp_{}", "b".repeat(20));
        let mut body = json!({
            "messages": [{"content": sk}],
            "meta": {"token": gh, "safe": "hello"}
        });
        let count = scan_and_apply(&mut body, "redact").unwrap();
        assert_eq!(count, 2);
        assert_eq!(body["messages"][0]["content"], "hi [REDACTED:OPENAI_KEY]");
        assert_eq!(body["meta"]["token"], "[REDACTED:GITHUB_TOKEN]");
        assert_eq!(body["meta"]["safe"], "hello");
    }

    #[test]
    fn clean_body_redacts_zero() {
        let mut body = json!({"messages": [{"content": "just a normal prompt"}]});
        assert_eq!(scan_and_apply(&mut body, "redact").unwrap(), 0);
        assert_eq!(scan_and_apply(&mut body, "block").unwrap(), 0);
    }

    #[test]
    fn unicode_around_tokens_is_preserved() {
        let content = format!("caf\u{e9} sk-{} \u{1f600}", "a".repeat(20));
        let mut body = json!({"content": content});
        let count = scan_and_apply(&mut body, "redact").unwrap();
        assert_eq!(count, 1);
        assert_eq!(body["content"], "caf\u{e9} [REDACTED:OPENAI_KEY] \u{1f600}");
    }
}
