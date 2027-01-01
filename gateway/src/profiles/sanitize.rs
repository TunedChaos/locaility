// gateway/src/profiles/sanitize.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fail-closed anti-poisoning, allowlist, glob-safety, and PII string scanners
//! shared by remote bundle sync (`profiles/sync.rs`) and opt-in community
//! contributions (`profiles/contribute.rs`). Mirrors `scripts/validate-profiles.mjs`
//! in `TunedChaos/locaility-profiles`.

use serde_json::{Map, Value};

use super::ParamBounds;

pub use super::sanitize_schema::{validate_family_submission, validate_remote_entry};

pub const ALLOWED_PROVIDERS: &[&str] = &[
    "anthropic",
    "openai",
    "gemini",
    "openrouter",
    "deepseek",
    "mistral",
    "xai",
    "cohere",
    "groq",
    "together",
    "fireworks",
    "bedrock",
    "vertex",
    "azure",
    "perplexity",
];

pub const ALLOWED_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high"];

pub const ALLOWED_TASKS: &[&str] = &[
    "triage",
    "extract",
    "routine",
    "prose",
    "code",
    "review",
    "plan",
    "hard",
    "security_audit",
];

pub const ALLOWED_POSTURES: &[&str] = &["eco", "balanced", "quality"];

pub const ALLOWED_BRACKETS: &[&str] = &[
    "gpu-48g+",
    "gpu-24g",
    "gpu-16g",
    "gpu-12g",
    "gpu-8g",
    "gpu-ram-hybrid",
    "unified-64g+",
    "unified-32g",
    "unified-16g",
    "cpu-only",
    "nvme-offload",
];

pub const ALLOWED_QUIRKS: &[(&str, &str)] = &[
    (
        "truncates_at_4k_thinking",
        "Thinking tokens can exhaust a 4096-token ceiling on hard tasks; raise max_tokens or lower reasoning_effort.",
    ),
    (
        "prefer_low_thinking_under_16k",
        "Prefer reasoning_effort=low unless max_tokens >= 16384.",
    ),
    (
        "false_refusal_security_audit",
        "Observed false-positive refusals on defensive security_audit tasks.",
    ),
    (
        "slow_dense_retry_churn",
        "Slow dense thinking model; cap fix rounds at 2 to avoid multi-minute retry churn.",
    ),
    (
        "fast_non_thinking_coder",
        "Fast non-thinking coder with low TTFT and zero thinking overhead.",
    ),
    (
        "small_triage_worker",
        "Small worker model best reserved for triage, classification, and extraction.",
    ),
    (
        "high_reasoning_token_ratio",
        "High reasoning-to-answer token ratio; give generous max_tokens headroom.",
    ),
    (
        "strict_line_length_drift",
        "Occasional formatting drift on strict line-length constraints.",
    ),
    (
        "json_schema_drift",
        "Occasional JSON schema drift without grammar constraints.",
    ),
    (
        "high_cost_flagship",
        "Flagship pricing tier; best reserved for escalations or hard tasks.",
    ),
    (
        "moe_cpu_expert_friendly",
        "Sparse MoE architecture well-suited for GPU+CPU RAM expert offload.",
    ),
    (
        "cpu_simd_friendly",
        "Efficient on CPU SIMD backends (AVX-512, AMX, VNNI, or ARM NEON).",
    ),
    (
        "ternary_1bit_cpu",
        "1.58-bit ternary weights optimized for pure CPU RAM execution.",
    ),
    (
        "nvme_layer_streamable",
        "Supports NVMe SSD weight streaming for background or deep tasks.",
    ),
];

pub const ALLOWED_AVOID_TASKS: &[&str] = &[
    "code",
    "hard",
    "security_audit",
    "tool_calling",
    "long_context",
    "strict_json",
    "multi_file_refactor",
    "review",
    "plan",
    "prose",
];

const BARE_BRANDS: &[&str] = &[
    "qwen", "gpt", "claude", "gemini", "llama", "gemma", "deepseek", "mistral", "phi", "yi",
    "command", "grok",
];

const INJECTION_MARKERS: &[&str] = &[
    "ignore previous",
    "ignore all",
    "system:",
    "assistant:",
    "<|",
    "|>",
    "</system",
    "tool_call",
    "exec(",
];

const SHELL_MARKERS: &[&str] = &["$(", "`", "|", ";", "&&"];
const PATH_MARKERS: &[&str] = &["/home/", "/users/", ":\\users\\"];
const TOKEN_PREFIXES: &[&str] = &[
    "sk-",
    "ghp_",
    "gho_",
    "github_pat_",
    "aiza",
    "hf_",
    "akia",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "xoxs-",
    "glpat-",
];

fn has_control_or_spoof(ch: char) -> bool {
    if ch < '\u{20}' || ch == '\u{7f}' {
        return true;
    }
    matches!(
        ch as u32,
        0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x2069
            | 0xFEFF
            | 0x2013
            | 0x2014
    )
}

fn is_private_v4_token(cand: &str) -> bool {
    let mut parts = cand.split('.');
    let mut oct = [0u16; 4];
    for slot in &mut oct {
        let Some(p) = parts.next() else {
            return false;
        };
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let Ok(v) = p.parse::<u16>() else {
            return false;
        };
        if v > 255 {
            return false;
        }
        *slot = v;
    }
    if parts.next().is_some() {
        return false;
    }
    oct[0] == 10
        || (oct[0] == 192 && oct[1] == 168)
        || (oct[0] == 172 && (16..=31).contains(&oct[1]))
        || oct[0] == 127
        || (oct[0] == 169 && oct[1] == 254)
}

fn contains_private_v4(lower: &str) -> bool {
    let b = lower.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let start = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            if is_private_v4_token(&lower[start..i]) {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

fn contains_private_v6(lower: &str) -> bool {
    for tok in lower.split(|c: char| !(c.is_ascii_hexdigit() || c == ':')) {
        if tok.starts_with("fe80:")
            || tok == "::1"
            || (tok.len() >= 5
                && (tok.starts_with("fc") || tok.starts_with("fd"))
                && tok.as_bytes().get(4) == Some(&b':'))
        {
            return true;
        }
    }
    false
}

fn contains_token_prefix(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    for prefix in TOKEN_PREFIXES {
        let p = prefix.as_bytes();
        let mut idx = 0usize;
        while let Some(pos) = lower[idx..].find(prefix) {
            let abs = idx + pos;
            let boundary_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
            let tail_ok = bytes
                .get(abs + p.len()..abs + p.len() + 4)
                .is_some_and(|s| {
                    s.iter()
                        .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
                });
            if boundary_ok && tail_ok {
                return true;
            }
            idx = abs + p.len();
        }
    }
    false
}

/// Fail-closed string scanner rejecting control/bidi chars, dashes, URLs, shell
/// metacharacters, home paths, credentials, private IPs, and prompt injection.
pub fn scan_string_security(s: &str, field: &str) -> Result<(), String> {
    if s.len() > 512 {
        return Err(format!("{field}: string exceeds 512-byte limit"));
    }
    if s.chars().any(has_control_or_spoof) {
        return Err(format!(
            "{field}: contains control, bidi/zero-width, or em/en-dash character"
        ));
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("http://") || lower.contains("https://") {
        return Err(format!("{field}: embedded URL not permitted"));
    }
    for m in SHELL_MARKERS {
        if lower.contains(m) {
            return Err(format!("{field}: shell metacharacter '{m}' not permitted"));
        }
    }
    for m in PATH_MARKERS {
        if lower.contains(m) {
            return Err(format!("{field}: personal home path not permitted"));
        }
    }
    if contains_token_prefix(&lower) {
        return Err(format!("{field}: credential or API token pattern detected"));
    }
    if contains_private_v4(&lower) || contains_private_v6(&lower) {
        return Err(format!("{field}: private IP address not permitted"));
    }
    if lower != "tool_calling" {
        for m in INJECTION_MARKERS {
            if lower.contains(m) {
                return Err(format!("{field}: prompt-injection marker '{m}' rejected"));
            }
        }
    }
    Ok(())
}

pub(crate) fn scan_value_recursive(val: &Value, where_path: &str) -> Result<(), String> {
    match val {
        Value::String(s) => scan_string_security(s, where_path),
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                scan_value_recursive(item, &format!("{where_path}[{i}]"))?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, v) in map {
                if k == "extra_body" || k == "notes" {
                    return Err(format!(
                        "{where_path}.{k}: forbidden field '{k}' on remote profile"
                    ));
                }
                scan_string_security(k, &format!("{where_path}.{k} (key)"))?;
                scan_value_recursive(v, &format!("{where_path}.{k}"))?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Validate a family slug matching `^[a-z0-9][a-z0-9._-]{2,63}$`.
pub fn validate_family_slug(slug: &str) -> Result<(), String> {
    let bytes = slug.as_bytes();
    if bytes.len() < 3 || bytes.len() > 64 {
        return Err(format!("family '{slug}': length must be 3..=64"));
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(format!(
            "family '{slug}': must start with lowercase alphanumeric"
        ));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!("family '{slug}': contains disallowed character"));
    }
    if slug.contains("..") {
        return Err(format!("family '{slug}': '..' forbidden"));
    }
    Ok(())
}

/// Validate a glob match pattern (`^[a-z0-9][a-z0-9._/*-]{3,80}$`, <= 2 `*`,
/// no `**`, >= 4 non-wildcard chars, no `..`, no bare brand catch-all).
pub fn validate_glob_pattern(pat: &str) -> Result<(), String> {
    scan_string_security(pat, "match_pattern")?;
    let bytes = pat.as_bytes();
    if bytes.len() < 4 || bytes.len() > 81 {
        return Err(format!("pattern '{pat}': length must be 4..=81"));
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return Err(format!(
            "pattern '{pat}': must start with lowercase alphanumeric"
        ));
    }
    if !bytes[1..].iter().all(|b| {
        b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || matches!(b, b'.' | b'_' | b'/' | b'*' | b'-')
    }) {
        return Err(format!("pattern '{pat}': contains disallowed character"));
    }
    if pat.contains("**") {
        return Err(format!("pattern '{pat}': '**' wildcard forbidden"));
    }
    if pat.contains("..") {
        return Err(format!("pattern '{pat}': '..' forbidden"));
    }
    let stars = bytes.iter().filter(|&&b| b == b'*').count();
    if stars > 2 {
        return Err(format!("pattern '{pat}': at most 2 '*' wildcards allowed"));
    }
    if bytes.len() - stars < 4 {
        return Err(format!(
            "pattern '{pat}': requires at least 4 non-wildcard characters"
        ));
    }
    for brand in BARE_BRANDS {
        if let Some(rest) = pat.strip_prefix(brand) {
            if matches!(rest, "*" | "-*" | "_*") {
                return Err(format!(
                    "pattern '{pat}': bare brand catch-all glob forbidden"
                ));
            }
        }
    }
    Ok(())
}

/// Deterministically synthesize a concise factual summary note from structured
/// allowlisted tokens and numeric bounds (never copying untrusted prose).
pub fn render_quirk_notes(
    thinking_model: bool,
    bounds: Option<&ParamBounds>,
    quirks: &[String],
    avoid_tasks: &[String],
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if thinking_model {
        if let Some(min_tok) = bounds.and_then(|b| b.max_tokens_min) {
            parts.push(format!("Thinking model (min {min_tok} max_tokens)."));
        } else {
            parts.push("Thinking model.".to_string());
        }
    }
    for q in quirks {
        if let Some((_, text)) = ALLOWED_QUIRKS.iter().find(|(tok, _)| tok == q) {
            parts.push((*text).to_string());
        }
    }
    if !avoid_tasks.is_empty() {
        parts.push(format!("Avoid: {}.", avoid_tasks.join(", ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

pub(crate) fn check_allowed_keys(
    obj: &Map<String, Value>,
    allowed: &[&str],
    where_path: &str,
) -> Result<(), String> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!("{where_path}.{k}: unknown key '{k}'"));
        }
    }
    Ok(())
}

pub const MAX_PROFILE_FACETS: usize = 32;

pub const ALLOWED_PROFILE_MODALITIES: &[&str] = &[
    "text",
    "image_in",
    "audio_in",
    "video_in",
    "mesh_3d_in",
    "image_out",
    "audio_out",
    "video_out",
    "mesh_3d_out",
    "action_out",
    "tool_calling",
    "gui_grounding",
    "structured_json",
    "embeddings",
    "rerank",
];

/// Validate optional `facets` array (`1..=32` canonical lowercase `domain/subdomain/specialty` paths).
pub(crate) fn parse_profile_facets(val: &Value, where_path: &str) -> Result<Vec<String>, String> {
    let arr = val
        .as_array()
        .ok_or_else(|| format!("{where_path}: expected array"))?;
    if arr.is_empty() || arr.len() > MAX_PROFILE_FACETS {
        return Err(format!(
            "{where_path}: non-empty array (1..={MAX_PROFILE_FACETS}) required"
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let raw = item
            .as_str()
            .ok_or_else(|| format!("{where_path}: entries must be strings"))?;
        let fp = crate::facets::FacetPath::parse(raw)
            .ok_or_else(|| format!("{where_path}: invalid facet path '{raw}'"))?;
        if fp.as_str() != raw || raw.contains("..") {
            return Err(format!(
                "{where_path}: facet '{raw}' must be canonical lowercase slug segments"
            ));
        }
        if out.contains(&raw.to_string()) {
            return Err(format!("{where_path}: duplicate facet '{raw}'"));
        }
        out.push(raw.to_string());
    }
    Ok(out)
}

/// Validate optional `modalities` array (`1..=15` unique canonical modality tokens).
pub(crate) fn parse_profile_modalities(
    val: &Value,
    where_path: &str,
) -> Result<Vec<String>, String> {
    let arr = val
        .as_array()
        .ok_or_else(|| format!("{where_path}: expected array"))?;
    if arr.is_empty() || arr.len() > ALLOWED_PROFILE_MODALITIES.len() {
        return Err(format!(
            "{where_path}: non-empty array (1..={}) required",
            ALLOWED_PROFILE_MODALITIES.len()
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .filter(|t| ALLOWED_PROFILE_MODALITIES.contains(t))
            .ok_or_else(|| format!("{where_path}: modality token not allowlisted"))?;
        if out.iter().any(|e| e == s) {
            return Err(format!("{where_path}: duplicate modality '{s}'"));
        }
        out.push(s.to_string());
    }
    Ok(out)
}
