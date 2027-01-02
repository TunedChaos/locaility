// gateway/src/bench/cloud_profiles.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Layer 0 + Layer 1 model profile catalog loader, specificity matcher,
//! 33-model verified cloud pricing table, task-kind mapper, and worst-case
//! USD budget reservation guard for `locaility bench cloud`.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;

const EMBEDDED_MODEL_PROFILES_JSON: &str = include_str!("../../../rules/model_profiles.json");

#[derive(Debug, Clone, Copy)]
pub struct Rates {
    pub in_rate: f64,
    pub out_rate: f64,
    pub cached_in: f64,
}

const MODEL_RATES: &[(&str, f64, f64, f64)] = &[
    ("gemini-3.1-flash-lite", 0.25, 1.5, 0.025),
    ("gemini-3.5-flash-lite", 0.3, 2.5, 0.03),
    ("gemini-3.6-flash", 0.75, 3.75, 0.075),
    ("gemini-3.7-flash", 0.75, 3.75, 0.075),
    ("gemini-3.8-flash", 0.825, 4.125, 0.0825),
    ("gemini-3.1-pro-preview", 2.0, 12.0, 0.2),
    ("gemini-4-helium", 1.5, 7.5, 0.075),
    ("gemini-4-hydrogen", 1.5, 7.5, 0.075),
    ("gemini-4-neon", 3.0, 15.0, 0.15),
    ("gemini-4-carbon", 4.0, 20.0, 0.2),
    ("gemini-4-argon", 4.0, 20.0, 0.2),
    ("gpt-5.4-nano", 0.2, 1.25, 0.02),
    ("gpt-5.6-luna", 0.2, 1.2, 0.02),
    ("gpt-5.4-mini", 0.75, 4.5, 0.075),
    ("gpt-5.3-codex", 1.75, 14.0, 0.175),
    ("gpt-5.6-terra", 2.0, 12.0, 0.2),
    ("gpt-5.4", 2.5, 15.0, 0.25),
    ("gpt-5.5", 5.0, 30.0, 0.5),
    ("gpt-5.6-sol", 5.5, 33.0, 0.55),
    ("claude-haiku-5-5", 0.1, 0.5, 0.01),
    ("claude-haiku-4-5-20251001", 1.0, 5.0, 0.1),
    ("claude-sonnet-5-5", 2.0, 10.0, 0.1),
    ("claude-sonnet-5-6", 2.0, 10.0, 0.1),
    ("claude-sonnet-4-6", 3.0, 15.0, 0.3),
    ("claude-opus-5-5", 4.0, 20.0, 0.2),
    ("claude-opus-5-6", 4.0, 20.0, 0.2),
    ("claude-opus-4-8", 5.0, 25.0, 0.5),
    ("deepseek/deepseek-v4.1-flash-1214", 0.02, 0.1, 0.018),
    ("deepseek/deepseek-v4-flash", 0.09, 0.18, 0.018),
    ("deepseek/deepseek-v4.1-flash", 0.05, 0.24, 0.018),
    ("deepseek/deepseek-v4.1-flash-1017", 0.04, 0.3, 0.0111),
    ("deepseek/deepseek-r1-0528", 0.5, 2.15, 0.35),
    ("deepseek/deepseek-v4-pro", 0.85866, 1.5217, 0.2),
];

fn lookup_exact_rate(model: &str) -> Option<Rates> {
    MODEL_RATES
        .iter()
        .find(|&&(m, _, _, _)| m == model)
        .map(|&(_, i, o, c)| Rates {
            in_rate: i,
            out_rate: o,
            cached_in: c,
        })
}

pub fn resolve_rates(
    provider: &str,
    model: &str,
    override_in: Option<f64>,
    override_out: Option<f64>,
    profile_pricing: Option<&Value>,
    profile_pattern: &str,
) -> Rates {
    if provider == "local" {
        return Rates {
            in_rate: 0.0,
            out_rate: 0.0,
            cached_in: 0.0,
        };
    }
    let prof_rates = profile_pricing.and_then(|p| {
        let i = p.get("input_usd_per_1m").and_then(Value::as_f64)?;
        let o = p.get("output_usd_per_1m").and_then(Value::as_f64)?;
        if !i.is_finite() || !o.is_finite() {
            return None;
        }
        let c = p
            .get("cached_input_usd_per_1m")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(i * 0.1);
        Some(Rates {
            in_rate: i,
            out_rate: o,
            cached_in: c,
        })
    });
    let exact_known = lookup_exact_rate(model);
    let pat_spec = profile_pattern.replace('*', "").len();
    let short_len = model.rsplit('/').next().unwrap_or(model).len();
    let base = if let Some(pr) = prof_rates {
        if exact_known.is_none() || profile_pattern.is_empty() || pat_spec >= short_len {
            pr
        } else {
            exact_known.unwrap_or(pr)
        }
    } else {
        exact_known.unwrap_or(Rates {
            in_rate: 3.0,
            out_rate: 15.0,
            cached_in: 0.3,
        })
    };

    let in_rate = override_in
        .filter(|v| v.is_finite())
        .unwrap_or(base.in_rate);
    let out_rate = override_out
        .filter(|v| v.is_finite())
        .unwrap_or(base.out_rate);
    let cached_in = if override_in.is_some_and(|v| v.is_finite()) {
        in_rate * 0.1
    } else {
        base.cached_in
    };
    Rates {
        in_rate,
        out_rate,
        cached_in,
    }
}

pub fn step_down_max_tokens(requested: u64) -> Vec<u64> {
    let req = requested.max(256);
    let mut out = vec![req];
    for cap in [8192, 4096] {
        if cap < req {
            out.push(cap);
        }
    }
    out
}

pub fn compute_cost_usd(
    input_tokens: u64,
    cached_tokens: u64,
    billed_output_tokens: u64,
    rates: Rates,
) -> f64 {
    let cached = cached_tokens.min(input_tokens);
    let uncached = input_tokens - cached;
    (uncached as f64 * rates.in_rate
        + cached as f64 * rates.cached_in
        + billed_output_tokens as f64 * rates.out_rate)
        / 1_000_000.0
}

fn cmp_bundle_ver(a: &str, b: &str) -> Ordering {
    let pa: Vec<u64> = a
        .split('.')
        .map(|x| x.parse::<u64>().unwrap_or(0))
        .collect();
    let pb: Vec<u64> = b
        .split('.')
        .map(|x| x.parse::<u64>().unwrap_or(0))
        .collect();
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let da = pa.get(i).copied().unwrap_or(0);
        let db = pb.get(i).copied().unwrap_or(0);
        if da != db {
            return da.cmp(&db);
        }
    }
    Ordering::Equal
}

fn glob_match_ci(pattern_lc: &str, text_lc: &str) -> bool {
    let p: Vec<char> = pattern_lc.chars().collect();
    let t: Vec<char> = text_lc.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn load_merged_profile_catalog(
    repo_root: Option<&Path>,
    state_dir: &Path,
    bundle_override: Option<&Path>,
) -> BTreeMap<String, Value> {
    let mut merged = BTreeMap::new();
    let mut active_ver = String::new();

    let mut apply_doc = |idx: usize, parsed: Value| {
        let ver = parsed
            .get("bundle_version")
            .or_else(|| parsed.pointer("/bundle/bundle_version"))
            .and_then(Value::as_str)
            .map(String::from)
            .or_else(|| {
                parsed
                    .get("updated")
                    .and_then(Value::as_str)
                    .map(|u| u.replace('-', "."))
            })
            .unwrap_or_default();
        if idx == 1
            && !active_ver.is_empty()
            && !ver.is_empty()
            && cmp_bundle_ver(&ver, &active_ver) == Ordering::Less
        {
            return;
        }
        if !ver.is_empty()
            && (active_ver.is_empty() || cmp_bundle_ver(&ver, &active_ver) == Ordering::Greater)
        {
            active_ver = ver;
        }
        if let Some(entries) = parsed
            .get("profiles")
            .or_else(|| parsed.pointer("/bundle/profiles"))
            .and_then(Value::as_object)
        {
            for (pat, spec) in entries {
                merged.insert(pat.clone(), spec.clone());
            }
        }
    };

    let l0_raw = repo_root
        .map(|r| r.join("rules/model_profiles.json"))
        .and_then(|p| fs::read_to_string(p).ok())
        .unwrap_or_else(|| EMBEDDED_MODEL_PROFILES_JSON.to_string());
    if let Ok(v) = serde_json::from_str::<Value>(&l0_raw) {
        apply_doc(0, v);
    }

    let cache_file = state_dir.join("model_profiles.cache.json");
    if let Ok(raw) = fs::read_to_string(cache_file) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            apply_doc(1, v);
        }
    }

    let bundle_path = match bundle_override {
        Some(p) => Some(p.to_path_buf()),
        None => std::env::var("LOCAILITY_PROFILES_BUNDLE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| repo_root.map(|r| r.join("../locaility-profiles/dist/profiles-v1.json"))),
    };
    if let Some(bp) = bundle_path {
        if let Ok(raw) = fs::read_to_string(bp) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                apply_doc(2, v);
            }
        }
    }
    merged
}

pub fn clamp_profile_tokens(raw_max_tokens: u64, bounds: Option<&Value>) -> u64 {
    let Some(b) = bounds else {
        return raw_max_tokens;
    };
    let mut tok = raw_max_tokens;
    let floor_above = b
        .get("max_tokens_floor_above")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if let Some(min_t) = b.get("max_tokens_min").and_then(Value::as_u64) {
        if tok > floor_above {
            tok = tok.max(min_t);
        }
    }
    if let Some(max_t) = b.get("max_tokens_max").and_then(Value::as_u64) {
        tok = tok.min(max_t);
    }
    tok
}

#[derive(Debug, Clone)]
pub struct ResolvedBenchProfile {
    pub pattern: String,
    pub posture: String,
    pub thinking_model: Option<bool>,
    pub max_tokens: Option<u64>,
    pub reasoning_effort: Option<String>,
    pub max_rounds: Option<usize>,
    pub bounds: Value,
    pub by_task: Value,
    pub pricing: Option<Value>,
}

pub fn resolve_model_profile(
    model_id: &str,
    posture: &str,
    repo_root: Option<&Path>,
    state_dir: &Path,
) -> Option<ResolvedBenchProfile> {
    resolve_model_profile_with_bundle(model_id, posture, repo_root, state_dir, None)
}

pub fn resolve_model_profile_with_bundle(
    model_id: &str,
    posture: &str,
    repo_root: Option<&Path>,
    state_dir: &Path,
    bundle_override: Option<&Path>,
) -> Option<ResolvedBenchProfile> {
    let entries = load_merged_profile_catalog(repo_root, state_dir, bundle_override);
    let target = model_id.trim().to_ascii_lowercase();
    if target.is_empty() || entries.is_empty() {
        return None;
    }
    let short_target = target.rsplit('/').next().unwrap_or(&target);
    let mut best: Option<(&String, &Value, i32)> = None;

    for (pat, spec) in &entries {
        let pat_lc = pat.to_ascii_lowercase();
        let score = if !pat_lc.contains('*') {
            if pat_lc == target {
                10001
            } else if pat_lc == short_target {
                10000
            } else {
                -1
            }
        } else if pat_lc == "*" {
            0
        } else if glob_match_ci(&pat_lc, &target)
            || (short_target != target && glob_match_ci(&pat_lc, short_target))
        {
            pat_lc.replace('*', "").len() as i32
        } else {
            -1
        };
        if score < 0 {
            continue;
        }
        let replace = match best {
            None => true,
            Some((b_pat, _, b_score)) => score > b_score || (score == b_score && pat < b_pat),
        };
        if replace {
            best = Some((pat, spec, score));
        }
    }

    let (pat, spec, _) = best?;
    let mut merged_obj = spec
        .get("defaults")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(p_obj) = spec
        .get("by_posture")
        .and_then(|bp| bp.get(posture))
        .and_then(Value::as_object)
    {
        for (k, v) in p_obj {
            merged_obj.insert(k.clone(), v.clone());
        }
    }
    let bounds = spec
        .get("bounds")
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    let max_tokens = merged_obj
        .get("max_tokens")
        .and_then(Value::as_u64)
        .map(|t| clamp_profile_tokens(t, Some(&bounds)));
    let reasoning_effort = merged_obj
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(String::from);
    let max_rounds = merged_obj
        .get("max_rounds")
        .and_then(Value::as_u64)
        .map(|n| n as usize);

    Some(ResolvedBenchProfile {
        pattern: pat.clone(),
        posture: posture.to_string(),
        thinking_model: spec.get("thinking_model").and_then(Value::as_bool),
        max_tokens,
        reasoning_effort,
        max_rounds,
        bounds,
        by_task: spec
            .get("by_task")
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default())),
        pricing: spec.get("pricing").cloned(),
    })
}

pub fn map_task_kind(tier: &str, category: &str, task_id: &str) -> &'static str {
    if tier == "hard" {
        return "hard";
    }
    if category == "review" {
        let lc = task_id.to_ascii_lowercase();
        let is_sec = [
            "sql",
            "inject",
            "auth",
            "sec",
            "ssrf",
            "traversal",
            "concurren",
        ]
        .iter()
        .any(|n| lc.contains(n));
        return if is_sec { "security_audit" } else { "review" };
    }
    if matches!(category, "coding" | "debugging" | "refactoring") {
        return "code";
    }
    if category == "docs" {
        return "prose";
    }
    "routine"
}

pub struct ResolvedTaskParams {
    pub task_kind: &'static str,
    pub max_tokens: u64,
    pub effort: String,
    pub max_rounds: Option<usize>,
}

pub struct TaskParamDefaults<'a> {
    pub max_tokens: u64,
    pub max_tokens_explicit: bool,
    pub effort: &'a str,
    pub effort_explicit: bool,
}

pub fn resolve_task_params(
    defaults: &TaskParamDefaults<'_>,
    profile: Option<&ResolvedBenchProfile>,
    tier: &str,
    category: &str,
    task_id: &str,
) -> ResolvedTaskParams {
    let task_kind = map_task_kind(tier, category, task_id);
    let sec_kind = map_task_kind("routine", category, task_id);
    let by_task = profile.and_then(|p| {
        let map = p.by_task.as_object()?;
        if tier == "hard" {
            map.get("hard").or_else(|| map.get(sec_kind))
        } else {
            map.get(task_kind)
                .or_else(|| {
                    if task_kind == "security_audit" {
                        map.get("review")
                    } else {
                        None
                    }
                })
                .or_else(|| map.get("routine"))
        }
    });

    let mut max_tokens = if !defaults.max_tokens_explicit {
        by_task
            .and_then(|bt| bt.get("max_tokens").and_then(Value::as_u64))
            .or_else(|| profile.and_then(|p| p.max_tokens))
            .unwrap_or(defaults.max_tokens)
    } else {
        defaults.max_tokens
    };
    if !defaults.max_tokens_explicit {
        if let Some(p) = profile {
            max_tokens = clamp_profile_tokens(max_tokens, Some(&p.bounds));
        }
    }

    let effort = if !defaults.effort_explicit {
        by_task
            .and_then(|bt| bt.get("reasoning_effort").and_then(Value::as_str))
            .map(String::from)
            .or_else(|| profile.and_then(|p| p.reasoning_effort.clone()))
            .unwrap_or_else(|| {
                if profile.and_then(|p| p.thinking_model) == Some(false) {
                    "none".into()
                } else {
                    defaults.effort.to_string()
                }
            })
    } else {
        defaults.effort.to_string()
    };

    let max_rounds = by_task
        .and_then(|bt| bt.get("max_rounds").and_then(Value::as_u64))
        .map(|n| n as usize);

    ResolvedTaskParams {
        task_kind,
        max_tokens,
        effort,
        max_rounds,
    }
}

pub fn would_exceed_budget(
    prior_spend: f64,
    budget_usd: f64,
    prompt_chars: usize,
    max_tokens: u64,
    rates: Rates,
) -> (bool, f64) {
    if !budget_usd.is_finite() || budget_usd <= 0.0 {
        return (true, 0.0);
    }
    let est_in_tokens = ((prompt_chars as f64 / 3.0).ceil() as u64).max(64);
    let est_worst =
        (est_in_tokens as f64 * rates.in_rate + max_tokens as f64 * rates.out_rate) / 1_000_000.0;
    let halt = prior_spend >= budget_usd || (prior_spend + est_worst > budget_usd);
    (halt, est_worst)
}
