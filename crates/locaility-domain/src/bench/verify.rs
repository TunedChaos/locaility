// crates/locaility-domain/src/bench/verify.rs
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

/// True when the local clock is currently inside the user's configured
/// `preferences.quiet_hours` window.
pub fn is_quiet_hours_now(state_dir: &std::path::Path) -> bool {
    let window = crate::setup::enforce::pref_str(state_dir, "quiet_hours");
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let minute_of_day = ((now_s % 86_400) / 60) as u32;
    crate::setup::enforce::in_window(&window, minute_of_day)
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModelTrialOutcome {
    pub candidate_name: String,
    pub hf_repo: String,
    pub role: String,
    pub download_gib: f64,
    pub est_memory_gib: f64,
    pub dry_run: bool,
    pub downloaded: bool,
    pub load_smoke_ok: bool,
    pub cases_run: usize,
    pub cases_passed: usize,
    pub challenger_pass_rate: f64,
    pub challenger_tok_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incumbent_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incumbent_pass_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub incumbent_tok_s: Option<f64>,
    pub won: bool,
    pub promoted: bool,
    pub cleaned_up_loser: bool,
    pub summary: String,
}

fn challenger_kind_priority(c: &crate::finder::challengers::ChallengerCandidate) -> u8 {
    use crate::finder::challengers::pareto::ChallengerKind;
    match c.challenger_kind {
        Some(ChallengerKind::TierGapFill) => 0,
        Some(ChallengerKind::EfficiencyPareto) => 1,
        Some(ChallengerKind::QualityUpgrade) => 2,
        _ if c.beats_incumbent_claim => 2,
        _ => 3,
    }
}

pub fn select_worthy_challengers(
    candidates: Vec<crate::finder::challengers::ChallengerCandidate>,
) -> Vec<crate::finder::challengers::ChallengerCandidate> {
    use crate::finder::challengers::pareto::ChallengerKind;
    use std::cmp::Ordering;
    let mut worthy: Vec<_> = candidates
        .into_iter()
        .filter(|c| {
            !c.already_installed
                && c.fits_memory
                && c.fits_disk
                && c.hf_repo.as_deref().is_some_and(|r| !r.trim().is_empty())
                && (c.beats_incumbent_claim
                    || matches!(
                        c.challenger_kind,
                        Some(
                            ChallengerKind::TierGapFill
                                | ChallengerKind::EfficiencyPareto
                                | ChallengerKind::QualityUpgrade
                        )
                    ))
        })
        .collect();
    worthy.sort_by(|a, b| {
        challenger_kind_priority(a)
            .cmp(&challenger_kind_priority(b))
            .then_with(|| {
                b.external_score
                    .partial_cmp(&a.external_score)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| {
                a.est_memory_gib
                    .partial_cmp(&b.est_memory_gib)
                    .unwrap_or(Ordering::Equal)
            })
    });
    let mut seen_repos = Vec::new();
    worthy.retain(|c| {
        let key = c
            .hf_repo
            .as_deref()
            .unwrap_or(c.id.as_str())
            .to_ascii_lowercase();
        if seen_repos.contains(&key) {
            false
        } else {
            seen_repos.push(key);
            true
        }
    });
    worthy
}

pub fn evaluate_trial_verdict(
    load_smoke_ok: bool,
    c_pass_rate: f64,
    c_tok_s: f64,
    incumbent_stats: Option<(f64, f64)>,
) -> bool {
    if !load_smoke_ok {
        return false;
    }
    match incumbent_stats {
        Some((inc_pass, inc_tok_s)) => challenger_wins(inc_pass, c_pass_rate, inc_tok_s, c_tok_s),
        None => c_pass_rate >= 0.66,
    }
}

pub fn discover_worthy_challengers_cached(
    state_dir: &std::path::Path,
) -> Vec<crate::finder::challengers::ChallengerCandidate> {
    let sd = state_dir.to_path_buf();
    let source = if cfg!(test) {
        "leaderboard".to_string()
    } else {
        "leaderboard,hf".to_string()
    };
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let opts = crate::finder::challengers::ChallengerOpts {
            role: None,
            source,
            node: None,
            limit: 5,
            max_gb: None,
            seed_priors: false,
        };
        let rep = rt
            .block_on(crate::finder::challengers::discover_challengers(&opts, &sd))
            .ok()?;
        let flat: Vec<_> = rep.roles.into_iter().flat_map(|r| r.candidates).collect();
        Some(select_worthy_challengers(flat))
    });
    handle.join().ok().flatten().unwrap_or_default()
}

type AutoTrialRunnerFn = fn(
    &std::path::Path,
    &crate::finder::challengers::ChallengerCandidate,
) -> Option<ModelTrialOutcome>;

static AUTO_TRIAL_RUNNER: std::sync::OnceLock<AutoTrialRunnerFn> = std::sync::OnceLock::new();

pub fn register_auto_trial_runner(runner: AutoTrialRunnerFn) {
    let _ = AUTO_TRIAL_RUNNER.set(runner);
}

pub fn invoke_auto_trial_if_registered(
    state_dir: &std::path::Path,
    candidate: &crate::finder::challengers::ChallengerCandidate,
) -> Option<ModelTrialOutcome> {
    AUTO_TRIAL_RUNNER
        .get()
        .and_then(|f| f(state_dir, candidate))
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
