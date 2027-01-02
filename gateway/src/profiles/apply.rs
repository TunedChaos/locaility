// gateway/src/profiles/apply.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure request-body application for resolved model profiles:
//! - `X-LOCAILITY-Profile: off` bypasses mutation cleanly
//! - `X-LOCAILITY-Profile: <posture>[:<policy>]` overrides posture/policy per request
//! - `fill_missing`, `clamp` (with tiny-probe protection), and `enforce` policies
//! - Builds deterministic `X-LOCAILITY-Profile` response header for observability

use axum::http::{HeaderMap, HeaderValue};
use serde_json::{json, Map, Value};

use super::resolve::resolve_for_config;
use super::{ParamBounds, ProfilePolicy, ProfilePosture, ResolvedProfile};

/// HTTP request/response header for per-model profile control and reporting.
pub const PROFILE_HEADER: &str = "X-LOCAILITY-Profile";

/// Default threshold below (or equal to) which `clamp` will not raise
/// client-supplied `max_tokens` to `max_tokens_min`, preserving small probes
/// and short classification calls (e.g. `max_tokens: 64`).
pub const DEFAULT_MAX_TOKENS_FLOOR_ABOVE: u32 = 256;

/// Per-request directives parsed from `X-LOCAILITY-Profile`, `X-LOCAILITY-Task`,
/// and `X-LOCAILITY-Tag`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeaderDirectives {
    pub bypass: bool,
    pub posture: Option<ProfilePosture>,
    pub policy: Option<ProfilePolicy>,
    pub task: Option<String>,
}

/// Parse profile-control headers without panicking or allocating needlessly.
pub fn parse_directives(headers: &HeaderMap) -> HeaderDirectives {
    let mut out = HeaderDirectives::default();
    if let Some(raw) = headers
        .get("x-locaility-profile")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("false")
        {
            out.bypass = true;
        } else {
            for part in trimmed.split(':') {
                let token = part.trim();
                if token.is_empty() {
                    continue;
                }
                if let Some(p) = ProfilePosture::parse(token) {
                    out.posture = Some(p);
                } else if let Some(pol) = ProfilePolicy::parse(token) {
                    out.policy = Some(pol);
                }
            }
        }
    }
    // Task hint: prefer explicit X-LOCAILITY-Task-Kind, then X-LOCAILITY-Tag.
    // (X-LOCAILITY-Task carries a task hold ID like "bench-code-semver", not a task class.)
    out.task = headers
        .get("x-locaility-task-kind")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            headers
                .get("x-locaility-tag")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    out
}

/// Outcome of applying a resolved profile to one OpenAI chat request body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    pub applied: Vec<String>,
    pub header_value: Option<String>,
    /// Per-model fix-round cap override (`Some(n)` when profile defines `max_rounds`).
    pub max_rounds: Option<i64>,
    /// Whether the matched profile marks this model as a thinking/reasoning model.
    pub thinking_model: bool,
}

impl ApplyReport {
    pub fn modified(&self) -> bool {
        !self.applied.is_empty()
    }
}

fn push_unique(list: &mut Vec<String>, key: &str) {
    if !list.iter().any(|k| k == key) {
        list.push(key.to_string());
    }
}

fn set_field(
    obj: &mut Map<String, Value>,
    key: &str,
    val: Value,
    policy: ProfilePolicy,
    applied: &mut Vec<String>,
) {
    let missing = obj.get(key).is_none_or(Value::is_null);
    match policy {
        ProfilePolicy::FillMissing | ProfilePolicy::Clamp => {
            if missing {
                obj.insert(key.to_string(), val);
                push_unique(applied, key);
            }
        }
        ProfilePolicy::Enforce => {
            if obj.get(key) != Some(&val) {
                obj.insert(key.to_string(), val);
                push_unique(applied, key);
            }
        }
    }
}

fn clamp_bounds(obj: &mut Map<String, Value>, bounds: &ParamBounds, applied: &mut Vec<String>) {
    if let Some(cur) = obj
        .get("max_tokens")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
    {
        let floor_above = bounds
            .max_tokens_floor_above
            .unwrap_or(DEFAULT_MAX_TOKENS_FLOOR_ABOVE);
        let mut next = cur;
        if let Some(min_tok) = bounds.max_tokens_min {
            if next > floor_above && next < min_tok {
                next = min_tok;
            }
        }
        if let Some(max_tok) = bounds.max_tokens_max {
            if next > max_tok {
                next = max_tok;
            }
        }
        if next != cur {
            obj.insert("max_tokens".to_string(), json!(next));
            push_unique(applied, "max_tokens");
        }
    }

    if let Some(cur) = obj.get("temperature").and_then(Value::as_f64) {
        let mut next = cur;
        if let Some(min_t) = bounds.temperature_min {
            if next < min_t {
                next = min_t;
            }
        }
        if let Some(max_t) = bounds.temperature_max {
            if next > max_t {
                next = max_t;
            }
        }
        if (next - cur).abs() > f64::EPSILON {
            obj.insert("temperature".to_string(), json!(next));
            push_unique(applied, "temperature");
        }
    }

    if let Some(cur) = obj.get("top_p").and_then(Value::as_f64) {
        let mut next = cur;
        if let Some(min_p) = bounds.top_p_min {
            if next < min_p {
                next = min_p;
            }
        }
        if let Some(max_p) = bounds.top_p_max {
            if next > max_p {
                next = max_p;
            }
        }
        if (next - cur).abs() > f64::EPSILON {
            obj.insert("top_p".to_string(), json!(next));
            push_unique(applied, "top_p");
        }
    }
}

fn format_header_value(resolved: &ResolvedProfile, applied: &[String]) -> Option<String> {
    let pattern = resolved.matched_pattern.as_deref()?;
    let mut hdr = pattern.to_string();
    if let Some(task) = resolved.task.as_deref().filter(|s| !s.is_empty()) {
        hdr.push('@');
        hdr.push_str(task);
    }
    hdr.push(':');
    hdr.push_str(resolved.posture.as_str());
    if resolved.policy != ProfilePolicy::FillMissing {
        hdr.push(':');
        hdr.push_str(resolved.policy.as_str());
    }
    if !applied.is_empty() {
        hdr.push_str(":applied=");
        hdr.push_str(&applied.join(","));
    }
    Some(hdr)
}

/// Apply `resolved` to an OpenAI chat-completions request body in place.
/// Returns applied keys and the formatted `X-LOCAILITY-Profile` header.
pub fn apply_to_chat_body(body: &mut Value, resolved: &ResolvedProfile) -> ApplyReport {
    if resolved.matched_pattern.is_none() {
        return ApplyReport::default();
    }
    let Some(obj) = body.as_object_mut() else {
        return ApplyReport::default();
    };

    let mut applied = Vec::new();
    let p = &resolved.params;
    let policy = resolved.policy;

    if let Some(v) = p.max_tokens {
        set_field(obj, "max_tokens", json!(v), policy, &mut applied);
    }
    if let Some(v) = p.temperature {
        set_field(obj, "temperature", json!(v), policy, &mut applied);
    }
    if let Some(v) = p.top_p {
        set_field(obj, "top_p", json!(v), policy, &mut applied);
    }
    if let Some(ref v) = p.reasoning_effort {
        set_field(obj, "reasoning_effort", json!(v), policy, &mut applied);
    }
    if let Some(v) = p.presence_penalty {
        set_field(obj, "presence_penalty", json!(v), policy, &mut applied);
    }
    if let Some(v) = p.frequency_penalty {
        set_field(obj, "frequency_penalty", json!(v), policy, &mut applied);
    }
    for (k, v) in &p.extra_body {
        // Protect core routing/message fields from accidental extra_body overwrite.
        if matches!(k.as_str(), "model" | "messages" | "stream" | "tools") {
            continue;
        }
        set_field(obj, k, v.clone(), policy, &mut applied);
    }

    if matches!(policy, ProfilePolicy::Clamp | ProfilePolicy::Enforce) {
        clamp_bounds(obj, &resolved.bounds, &mut applied);
    }

    let header_value = format_header_value(resolved, &applied);
    ApplyReport {
        applied,
        header_value,
        max_rounds: resolved.params.max_rounds.filter(|&n| n > 0),
        thinking_model: resolved.thinking_model,
    }
}

/// Resolve and apply a model profile for a live gateway request body.
/// Skips embedding endpoints cleanly and honors `X-LOCAILITY-Profile: off`.
pub fn apply_for_state(
    state: &crate::state::AppState,
    headers: &HeaderMap,
    path: &str,
    model: &str,
    body: &mut Value,
) -> ApplyReport {
    if path.ends_with("/embeddings") {
        return ApplyReport::default();
    }
    let directives = parse_directives(headers);
    if directives.bypass {
        return ApplyReport {
            applied: Vec::new(),
            header_value: Some("off".to_string()),
            max_rounds: None,
            thinking_model: false,
        };
    }
    let task = directives.task.or_else(|| {
        let analysis = crate::strategy::analyze_request_body(body, None, None, None);
        (analysis.inferred_task != "general").then_some(analysis.inferred_task)
    });
    let cfg = state
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let state_dir = state.config_path.as_deref().and_then(|p| p.parent());
    let opt_hdr = crate::optimization::parse_optimize_header(headers);
    let ups_ob = crate::energy::ups::latest_ups_snapshot().on_battery_active;
    let eff_posture = directives.posture.or_else(|| {
        let role_configured = task.as_deref().is_some_and(|t| {
            cfg.router
                .role_profiles
                .contains_key(&t.to_ascii_lowercase())
                || (t == "coding" && cfg.router.role_profiles.contains_key("code"))
        });
        if opt_hdr.is_some()
            || cfg.router.optimization_profile.is_some()
            || role_configured
            || (ups_ob && cfg.router.auto_eco_on_battery)
        {
            Some(
                crate::optimization::resolve_optimization_policy(
                    &cfg,
                    task.as_deref(),
                    opt_hdr,
                    ups_ob,
                )
                .posture,
            )
        } else {
            None
        }
    });
    let resolved = resolve_for_config(
        &cfg,
        state_dir,
        model,
        task.as_deref(),
        eff_posture,
        directives.policy,
    );
    apply_to_chat_body(body, &resolved)
}

/// Stamp `X-LOCAILITY-Profile` on an HTTP response when a profile matched or
/// bypass was explicitly requested.
pub fn stamp_profile_header(resp_headers: &mut HeaderMap, report: &ApplyReport) {
    if let Some(ref val) = report.header_value {
        if let Ok(hv) = HeaderValue::from_str(val) {
            let _ = resp_headers.insert(PROFILE_HEADER, hv);
        }
    }
}
