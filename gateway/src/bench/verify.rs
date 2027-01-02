// gateway/src/bench/verify.rs
//! Deterministic answer checks for bench cases and the strict win rule.
//!
//! A verifier inspects the raw model output and returns `(passed, detail)`.
//! Code fences are stripped before checking so a model that wraps its answer
//! in ```json ... ``` still passes the json_keys verifier.

use serde::Deserialize;

/// One case's pass rule, deserialized from the suite file ("type" tag).
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Verifier {
    /// Output must parse as a JSON object holding every listed top-level key.
    JsonKeys { keys: Vec<String> },
    /// Trimmed equality. Case-insensitive when case_sensitive is false.
    Exact {
        expected: String,
        #[serde(default)]
        case_sensitive: Option<bool>,
    },
    /// Every listed substring must appear. Case-insensitive unless
    /// case_sensitive is true. Optional not_contains and max_words guards.
    ContainsAll {
        contains: Vec<String>,
        #[serde(default)]
        not_contains: Vec<String>,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        max_words: Option<usize>,
    },
    /// Non-empty output with a word count at or below the limit.
    MaxWords {
        max_words: usize,
        #[serde(default)]
        not_contains: Vec<String>,
    },
    /// Binary RIFF/WAVE audio response (`POST /v1/audio/speech`).
    WavAudio {
        min_duration_ms: u32,
        min_sample_rate: u32,
        min_rms: f64,
    },
    /// OpenAI `b64_json` or raw PNG image response (`POST /v1/images/generations`).
    PngImage {
        width: u32,
        height: u32,
        min_bytes: usize,
    },
    /// glTF 2.0 binary `.glb` or `b64_json` 3D mesh response (`POST /v1/3d/generations`).
    MediaGlb { min_bytes: usize },
    /// ISO-BMFF `.mp4` or `b64_json` video clip response (`POST /v1/videos/generations`).
    MediaMp4 { min_bytes: usize },
}

/// Drop code-fence lines ("```json", "```", ...) so the answer body can be
/// parsed or compared directly. Fence lines are removed even when unbalanced;
/// the verifiers never need fence content itself.
pub fn strip_fences(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("```"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Word count: runs of non-whitespace separated by whitespace.
pub fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// Run one verifier against the raw output. Never panics; a malformed output
/// simply fails with an explanatory detail.
pub fn check(verifier: &Verifier, output: &str) -> (bool, String) {
    let text = strip_fences(output);
    match verifier {
        Verifier::JsonKeys { keys } => check_json_keys(keys, &text),
        Verifier::Exact {
            expected,
            case_sensitive,
        } => check_exact(expected, case_sensitive.unwrap_or(true), &text),
        Verifier::ContainsAll {
            contains,
            not_contains,
            case_sensitive,
            max_words,
        } => check_contains_all(contains, not_contains, *case_sensitive, *max_words, &text),
        Verifier::MaxWords {
            max_words,
            not_contains,
        } => check_max_words(*max_words, not_contains, &text),
        Verifier::WavAudio { .. } => (
            false,
            "wav_audio verifier requires binary audio response bytes".to_string(),
        ),
        Verifier::PngImage {
            width,
            height,
            min_bytes,
        } => crate::bench::media_probe::verify_png_response(
            text.as_bytes(),
            *width,
            *height,
            *min_bytes,
        ),
        Verifier::MediaGlb { min_bytes } => {
            crate::bench::media_probe_3d_video::verify_glb_response(text.as_bytes(), *min_bytes)
        }
        Verifier::MediaMp4 { min_bytes } => {
            crate::bench::media_probe_3d_video::verify_mp4_response(text.as_bytes(), *min_bytes)
        }
    }
}

fn check_json_keys(keys: &[String], text: &str) -> (bool, String) {
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return (false, format!("output is not valid JSON: {e}")),
    };
    if !value.is_object() {
        return (false, "output JSON is not an object".to_string());
    }
    let missing: Vec<&str> = keys
        .iter()
        .filter(|k| value.get(k.as_str()).is_none())
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        (true, "all required keys present".to_string())
    } else {
        (false, format!("missing keys: {}", missing.join(", ")))
    }
}

fn check_exact(expected: &str, case_sensitive: bool, text: &str) -> (bool, String) {
    let (got, want) = if case_sensitive {
        (text.to_string(), expected.to_string())
    } else {
        (text.to_lowercase(), expected.to_lowercase())
    };
    if got == want {
        (true, "exact match".to_string())
    } else {
        (false, format!("expected {expected:?}, got {text:?}"))
    }
}

fn check_contains_all(
    contains: &[String],
    not_contains: &[String],
    case_sensitive: bool,
    max_words: Option<usize>,
    text: &str,
) -> (bool, String) {
    let hay = if case_sensitive {
        text.to_string()
    } else {
        text.to_lowercase()
    };
    let mut missing = Vec::new();
    for needle in contains {
        let probe = if case_sensitive {
            needle.clone()
        } else {
            needle.to_lowercase()
        };
        if !hay.contains(&probe) {
            missing.push(needle.as_str());
        }
    }
    if !missing.is_empty() {
        return (false, format!("missing: {}", missing.join(", ")));
    }
    let hay_lower = text.to_lowercase();
    for banned in not_contains {
        if hay_lower.contains(&banned.to_lowercase()) {
            return (false, format!("must not contain: {banned}"));
        }
    }
    if let Some(max) = max_words {
        let words = word_count(text);
        if words > max {
            return (false, format!("{words} words, max {max}"));
        }
    }
    (true, "all checks passed".to_string())
}

fn check_max_words(max: usize, not_contains: &[String], text: &str) -> (bool, String) {
    let words = word_count(text);
    if words == 0 {
        return (false, "output is empty".to_string());
    }
    if words > max {
        return (false, format!("{words} words, max {max}"));
    }
    let hay = text.to_lowercase();
    for banned in not_contains {
        if hay.contains(&banned.to_lowercase()) {
            return (false, format!("must not contain: {banned}"));
        }
    }
    (true, format!("{words} words"))
}

/// The strict win rule: the challenger takes the role only when its pass rate
/// is strictly higher, or the pass rates are equal and its throughput is at
/// least 10 percent higher. Equal quality at equal speed keeps the incumbent.
pub fn challenger_wins(
    incumbent_pass: f64,
    challenger_pass: f64,
    incumbent_tok_s: f64,
    challenger_tok_s: f64,
) -> bool {
    challenger_pass > incumbent_pass
        || ((challenger_pass - incumbent_pass).abs() < 1e-9
            && challenger_tok_s >= incumbent_tok_s * 1.10)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v(value: serde_json::Value) -> Verifier {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn strip_fences_removes_fence_lines() {
        assert_eq!(strip_fences("```json\n{\"a\": 1}\n```"), "{\"a\": 1}");
        assert_eq!(strip_fences("  plain answer  "), "plain answer");
        assert_eq!(strip_fences("```\n42\n```"), "42");
    }

    #[test]
    fn json_keys_requires_every_key() {
        let ver = v(json!({"type": "json_keys", "keys": ["a", "b"]}));
        assert!(check(&ver, "{\"a\": 1, \"b\": 2}").0);
        assert!(check(&ver, "```json\n{\"a\": 1, \"b\": 2}\n```").0);
        let (ok, detail) = check(&ver, "{\"a\": 1}");
        assert!(!ok);
        assert!(detail.contains("missing keys: b"));
        assert!(!check(&ver, "[1, 2]").0);
        assert!(!check(&ver, "not json").0);
    }

    #[test]
    fn exact_defaults_to_case_sensitive() {
        let ver = v(json!({"type": "exact", "expected": "let"}));
        assert!(check(&ver, "let").0);
        assert!(check(&ver, "  let\n").0);
        assert!(!check(&ver, "Let").0);
        let ci = v(json!({"type": "exact", "expected": "no", "case_sensitive": false}));
        assert!(!check(&ci, "No.").0);
        assert!(check(&ci, "  no  ").0);
        assert!(check(&ci, "NO").0);
    }

    #[test]
    fn contains_all_is_case_insensitive_by_default() {
        let ver = v(json!({"type": "contains_all", "contains": ["|", "wc"]}));
        assert!(check(&ver, "ls -1 | WC -l").0);
        assert!(!check(&ver, "ls -1").0);
        let cs = v(json!({"type": "contains_all", "contains": ["SUM"], "case_sensitive": true}));
        assert!(!check(&cs, "sum(nums)").0);
        assert!(check(&cs, "SUM(nums)").0);
    }

    #[test]
    fn contains_all_supports_not_contains_and_max_words() {
        let ver = v(
            json!({"type": "contains_all", "contains": ["ok"], "not_contains": ["fail"], "max_words": 5}),
        );
        assert!(check(&ver, "ok done").0);
        assert!(!check(&ver, "ok fail").0);
        assert!(!check(&ver, "ok OK one two three four five").0);
    }

    #[test]
    fn max_words_requires_non_empty_output() {
        let ver = v(json!({"type": "max_words", "max_words": 12}));
        assert!(check(&ver, "one two three").0);
        assert!(!check(&ver, "").0);
        assert!(!check(&ver, "   \n ").0);
        assert!(
            !check(
                &ver,
                "one two three four five six seven eight nine ten eleven twelve thirteen"
            )
            .0
        );
        let nc = v(json!({"type": "max_words", "max_words": 12, "not_contains": ["sorry"]}));
        assert!(!check(&nc, "sorry this is short").0);
    }

    #[test]
    fn challenger_wins_strict_rule() {
        // Higher pass rate always wins, even at lower speed.
        assert!(challenger_wins(0.5, 0.75, 100.0, 10.0));
        // Equal pass rate needs >= 10% more tok/s. The threshold is the
        // float product inc * 1.10, so test clearly above and below it.
        assert!(challenger_wins(0.75, 0.75, 100.0, 111.0));
        assert!(challenger_wins(0.75, 0.75, 100.0, 150.0));
        assert!(!challenger_wins(0.75, 0.75, 100.0, 109.999));
        // Equal pass rate at equal speed keeps the incumbent.
        assert!(!challenger_wins(0.75, 0.75, 50.0, 50.0));
        // Lower pass rate never wins.
        assert!(!challenger_wins(0.75, 0.5, 100.0, 1000.0));
        // Perfect tie.
        assert!(!challenger_wins(1.0, 1.0, 42.0, 42.0));
    }
}
