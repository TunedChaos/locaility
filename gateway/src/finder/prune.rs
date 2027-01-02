// gateway/src/finder/prune.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Minimal-footprint unused-model pruning (`llm-find prune`).
//!
//! Reads recent local request counts from `<state_dir>/locaility.db` and
//! identifies configured models with negligible recent usage while strictly
//! preserving active high-quality models (regardless of size), the configured
//! default model, explicitly protected models (`models_cleanup.keep_models`),
//! and any model that is the sole provider of a configured capability or role.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli_kit::take_opt_val;
use crate::finder::actions::{load_state_config, normalized_models_map, save_config_with_backup};
use crate::finder::{fmt_gib, FindError};

pub const DEFAULT_WINDOW_DAYS: u64 = 30;
pub const DEFAULT_MIN_REQUESTS: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelsCleanupConfig {
    pub prune_unused: bool,
    pub window_days: u64,
    pub min_requests: u64,
    pub keep_models: Vec<String>,
}

impl Default for ModelsCleanupConfig {
    fn default() -> Self {
        Self {
            prune_unused: true,
            window_days: DEFAULT_WINDOW_DAYS,
            min_requests: DEFAULT_MIN_REQUESTS,
            keep_models: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneCandidate {
    pub name: String,
    pub size_gib: f64,
    pub requests: u64,
    pub last_used: Option<String>,
    pub roles: Vec<String>,
    pub sole_provider: bool,
    pub removable: bool,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empirical_pass_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_wh: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dominated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PruneReport {
    pub enabled: bool,
    pub window_days: u64,
    pub min_requests: u64,
    pub kept: Vec<PruneCandidate>,
    pub candidates: Vec<PruneCandidate>,
    pub reclaimable_gib: f64,
}

fn bool_field(v: Option<&Value>, default: bool) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => true,
            "false" | "no" | "off" | "0" => false,
            _ => default,
        },
        Some(Value::Number(n)) => n.as_i64().map(|x| x != 0).unwrap_or(default),
        _ => default,
    }
}

pub fn parse_models_cleanup_config(cfg: &Value) -> ModelsCleanupConfig {
    let sec = cfg.get("models_cleanup");
    let prune_unused = bool_field(sec.and_then(|s| s.get("prune_unused")), true);
    let window_days = sec
        .and_then(|s| s.get("window_days"))
        .and_then(Value::as_u64)
        .filter(|&d| d > 0)
        .unwrap_or(DEFAULT_WINDOW_DAYS);
    let min_requests = sec
        .and_then(|s| s.get("min_requests"))
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_MIN_REQUESTS);
    let keep_models = sec
        .and_then(|s| s.get("keep_models"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    ModelsCleanupConfig {
        prune_unused,
        window_days,
        min_requests,
        keep_models,
    }
}

/// Convert Unix epoch seconds to an ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn iso_utc_from_epoch(epoch_s: i64) -> String {
    let secs = epoch_s.max(0);
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    // Howard Hinnant civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Query local request counts per model from `<state_dir>/locaility.db` within
/// the trailing `window_days`. Returns an empty map if the DB or table does not
/// exist yet.
pub fn query_model_usage(
    state_dir: &Path,
    window_days: u64,
    now_epoch_s: i64,
) -> BTreeMap<String, (u64, Option<String>)> {
    let db_path = state_dir.join("locaility.db");
    if !db_path.is_file() {
        return BTreeMap::new();
    }
    let Ok(conn) = Connection::open(&db_path) else {
        return BTreeMap::new();
    };
    let has_usage: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='usage'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        > 0;
    let has_requests: bool = !has_usage
        && conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='requests'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;
    if !has_usage && !has_requests {
        return BTreeMap::new();
    }
    let cutoff_s = now_epoch_s.saturating_sub((window_days as i64).saturating_mul(86_400));
    let cutoff_iso = iso_utc_from_epoch(cutoff_s);
    let sql = if has_usage {
        "SELECT model, COUNT(*) AS uses, MAX(ts) AS last_ts \
         FROM usage \
         WHERE ts >= ?1 AND model IS NOT NULL AND kind = 'local' AND COALESCE(agent, '') != 'locaility-bench' \
         GROUP BY model"
    } else {
        "SELECT model, COUNT(*) AS uses, MAX(ts) AS last_ts \
         FROM requests \
         WHERE ts >= ?1 AND model IS NOT NULL AND kind = 'local' \
         GROUP BY model"
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    if let Ok(rows) = stmt.query_map([cutoff_iso], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?.max(0) as u64,
            r.get::<_, Option<String>>(2)?,
        ))
    }) {
        for row in rows.flatten() {
            out.insert(row.0, (row.1, row.2));
        }
    }
    out
}

fn model_tags(m: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["capabilities", "roles"] {
        if let Some(arr) = m.get(key).and_then(Value::as_array) {
            for v in arr.iter().filter_map(Value::as_str) {
                let t = v.to_string();
                if !out.contains(&t) {
                    out.push(t);
                }
            }
        }
    }
    if out.is_empty() {
        if let Some(tag) = crate::finder::prune_facets::inferred_media_capability_tag(m) {
            out.push(tag);
        }
    }
    out
}

fn capability_owners(models: &[(String, Value)]) -> BTreeMap<String, Vec<String>> {
    let mut owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, m) in models {
        for tag in model_tags(m) {
            owners.entry(tag).or_default().push(name.clone());
        }
    }
    owners
}

/// Build a non-destructive prune plan comparing configured models against
/// observed local usage. Never recommends removing active models, the default
/// model, `keep_models`, or sole capability providers.
#[cfg(test)]
pub fn plan_prune(
    cfg: &Value,
    usage: &BTreeMap<String, (u64, Option<String>)>,
    window_override: Option<u64>,
    min_req_override: Option<u64>,
) -> PruneReport {
    plan_prune_with_scorecards(cfg, usage, &[], window_override, min_req_override)
}

/// Scorecard-aware prune planner: protects top empirical performers per active
/// task tier and surfaces dominated or high-escalation challengers first while
/// strictly preserving all keep/consent rules.
#[cfg(test)]
pub fn plan_prune_with_scorecards(
    cfg: &Value,
    usage: &BTreeMap<String, (u64, Option<String>)>,
    scorecards: &[crate::scorecard::ModelScorecard],
    window_override: Option<u64>,
    min_req_override: Option<u64>,
) -> PruneReport {
    plan_prune_with_all_scorecards(
        cfg,
        usage,
        scorecards,
        &[],
        window_override,
        min_req_override,
    )
}

/// Full scorecard + specialty-facet prune planner.
pub fn plan_prune_with_all_scorecards(
    cfg: &Value,
    usage: &BTreeMap<String, (u64, Option<String>)>,
    scorecards: &[crate::scorecard::ModelScorecard],
    facet_scorecards: &[crate::scorecard::facet_store::FacetScorecard],
    window_override: Option<u64>,
    min_req_override: Option<u64>,
) -> PruneReport {
    let cc = parse_models_cleanup_config(cfg);
    let window_days = window_override.unwrap_or(cc.window_days);
    let min_requests = min_req_override.unwrap_or(cc.min_requests);
    let default_model = cfg
        .get("default_model")
        .and_then(Value::as_str)
        .or_else(|| {
            cfg.pointer("/gateway/default_model")
                .and_then(Value::as_str)
        })
        .map(str::to_string);
    let keep_set: BTreeSet<&str> = cc.keep_models.iter().map(String::as_str).collect();
    let models = normalized_models_map(cfg);
    let owners = capability_owners(&models);
    let model_roles_list: Vec<(String, Vec<String>)> = models
        .iter()
        .map(|(n, m)| (n.clone(), model_tags(m)))
        .collect();
    let parsed_cfg = crate::config::Config::from_value(cfg).ok();
    let sc_evals = crate::finder::prune_scorecard::evaluate_prune_scorecards_and_facets(
        parsed_cfg.as_ref(),
        &model_roles_list,
        scorecards,
        facet_scorecards,
    );
    let has_any_sc = scorecards.iter().any(|c| c.is_seeded || c.total_runs > 0)
        || facet_scorecards.iter().any(|c| c.total_runs > 0);
    let no_history = usage.is_empty() && !has_any_sc;

    let mut kept = Vec::new();
    let mut candidates = Vec::new();

    for (name, m) in &models {
        let size_gib = m
            .get("size_gib")
            .and_then(Value::as_f64)
            .filter(|&v| v > 0.0)
            .or_else(|| {
                m.get("memory_gib")
                    .and_then(Value::as_f64)
                    .filter(|&v| v > 0.0)
            })
            .or_else(|| {
                parsed_cfg
                    .as_ref()
                    .and_then(|c| c.models.get(name))
                    .and_then(crate::runtime::probe_cached_model_size_gib)
                    .map(|v| (v * 100.0).round() / 100.0)
            })
            .unwrap_or(0.0);
        let roles = model_tags(m);
        let (requests, last_used) = usage.get(name).cloned().unwrap_or((0, None));
        let sole_caps: Vec<&str> = roles
            .iter()
            .filter_map(|tag| {
                owners
                    .get(tag)
                    .filter(|o| o.len() == 1 && o[0] == *name)
                    .map(|_| tag.as_str())
            })
            .collect();
        let sole_provider = !sole_caps.is_empty();
        let ev = sc_evals.get(name).cloned().unwrap_or_default();

        let keep_reason = if no_history {
            Some("no local request history recorded yet; preserving all models".to_string())
        } else if default_model.as_deref() == Some(name.as_str()) {
            Some("configured default_model".to_string())
        } else if keep_set.contains(name.as_str()) {
            Some("protected in models_cleanup.keep_models".to_string())
        } else if sole_provider {
            Some(format!("sole provider for {}", sole_caps.join(", ")))
        } else if let Some(ref leader_note) = ev.top_tier_kept {
            Some(leader_note.clone())
        } else if ev.dominated {
            None
        } else if requests >= min_requests {
            Some(format!(
                "active ({requests} request(s) in last {window_days}d)"
            ))
        } else {
            None
        };

        if let Some(reason) = keep_reason {
            kept.push(PruneCandidate {
                name: name.clone(),
                size_gib,
                requests,
                last_used,
                roles,
                sole_provider,
                removable: false,
                reason,
                empirical_pass_rate: ev.empirical_pass_rate,
                escalation_rate: ev.escalation_rate,
                avg_wh: ev.avg_wh,
                dominated: false,
            });
        } else {
            let reason = ev.dominated_reason.unwrap_or_else(|| {
                format!("low usage ({requests} < {min_requests} request(s) in last {window_days}d)")
            });
            candidates.push(PruneCandidate {
                name: name.clone(),
                size_gib,
                requests,
                last_used,
                roles,
                sole_provider: false,
                removable: true,
                reason,
                empirical_pass_rate: ev.empirical_pass_rate,
                escalation_rate: ev.escalation_rate,
                avg_wh: ev.avg_wh,
                dominated: ev.dominated,
            });
        }
    }

    // Surface dominated / high-escalation challengers first, then lowest usage, then largest footprint.
    candidates.sort_by(|a, b| {
        b.dominated
            .cmp(&a.dominated)
            .then_with(|| {
                b.escalation_rate
                    .unwrap_or(0.0)
                    .total_cmp(&a.escalation_rate.unwrap_or(0.0))
            })
            .then_with(|| a.requests.cmp(&b.requests))
            .then_with(|| b.size_gib.total_cmp(&a.size_gib))
            .then_with(|| a.name.cmp(&b.name))
    });
    kept.sort_by(|a, b| a.name.cmp(&b.name));
    let reclaimable_gib: f64 = candidates.iter().map(|c| c.size_gib).sum();

    PruneReport {
        enabled: cc.prune_unused,
        window_days,
        min_requests,
        kept,
        candidates,
        reclaimable_gib,
    }
}

/// Load usage, tier scorecards, and specialty facet scorecards from `state_dir`
/// and compute a consistent prune plan across CLI, MCP, gateway admin, and worker APIs.
pub fn plan_prune_from_state_dir(
    state_dir: &Path,
    cfg: &Value,
    window_override: Option<u64>,
    min_req_override: Option<u64>,
) -> PruneReport {
    let cc = parse_models_cleanup_config(cfg);
    let window = window_override.unwrap_or(cc.window_days);
    let usage = query_model_usage(state_dir, window, now_epoch());
    let scorecards =
        crate::finder::prune_scorecard::load_local_scorecards_for_prune(state_dir, cfg);
    let facet_scorecards =
        crate::finder::prune_facets::load_local_facet_scorecards_for_prune(state_dir, cfg);
    plan_prune_with_all_scorecards(
        cfg,
        &usage,
        &scorecards,
        &facet_scorecards,
        window_override,
        min_req_override,
    )
}

fn remove_models_from_cfg(cfg: &mut Value, names: &[String]) -> usize {
    let mut removed = 0;
    if let Some(Value::Object(models)) = cfg.get_mut("models") {
        for n in names {
            if models.remove(n).is_some() {
                removed += 1;
            }
        }
    } else if let Some(Value::Array(models)) = cfg.get_mut("models") {
        let before = models.len();
        models.retain(|m| {
            !m.get("name")
                .and_then(Value::as_str)
                .is_some_and(|nm| names.iter().any(|x| x == nm))
        });
        removed += before - models.len();
    }
    removed
}

fn print_report(report: &PruneReport) {
    println!(
        "llm-find prune: window {}d, min_requests {}, models_cleanup.prune_unused={}",
        report.window_days, report.min_requests, report.enabled
    );
    for k in &report.kept {
        println!(
            "  keep   {:<24} {:>5} req  {:>6} GiB  {}",
            k.name,
            k.requests,
            fmt_gib(k.size_gib),
            k.reason
        );
    }
    for c in &report.candidates {
        println!(
            "  prune  {:<24} {:>5} req  {:>6} GiB  {}",
            c.name,
            c.requests,
            fmt_gib(c.size_gib),
            c.reason
        );
    }
    if report.candidates.is_empty() {
        println!("  no unused models eligible for pruning");
    }
    println!("reclaimable: {} GiB", fmt_gib(report.reclaimable_gib));
}

pub fn cmd_prune(argv: &[String], state_dir: &Path) -> Result<i32, FindError> {
    let mut window_override: Option<u64> = None;
    let mut min_req_override: Option<u64> = None;
    let mut apply = false;
    let mut yes = false;
    let mut force = false;
    let mut as_json = false;

    let mut i = 0;
    while i < argv.len() {
        let (k, inline) = argv[i]
            .split_once('=')
            .map_or((argv[i].as_str(), None), |(a, b)| (a, Some(b)));
        match k {
            "--days" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                let n: u64 = s
                    .parse()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| FindError::new(format!("bad --days value '{s}'"), 2))?;
                window_override = Some(n);
            }
            "--min-requests" => {
                let s = take_opt_val(argv, &mut i, inline, k).map_err(|e| FindError::new(e, 2))?;
                let n: u64 = s
                    .parse()
                    .map_err(|_| FindError::new(format!("bad --min-requests value '{s}'"), 2))?;
                min_req_override = Some(n);
            }
            "--apply" => apply = true,
            "--yes" => yes = true,
            "--force" => force = true,
            "--json" => as_json = true,
            _ if k.starts_with('-') => {
                return Err(FindError::new(format!("unknown option {k}"), 2));
            }
            other => {
                return Err(FindError::new(format!("unexpected arg {other}"), 2));
            }
        }
        i += 1;
    }

    let mut cfg = load_state_config(state_dir);
    let report = plan_prune_from_state_dir(state_dir, &cfg, window_override, min_req_override);

    if !apply {
        let rpc_dry = crate::finder::pooled::prune_local_rpc_cache(state_dir, false);
        if as_json {
            let mut out = serde_json::to_value(&report).unwrap_or_else(|_| serde_json::json!({}));
            if rpc_dry.reclaimable_bytes > 0 {
                out["rpc_cache_reclaimable_bytes"] = serde_json::json!(rpc_dry.reclaimable_bytes);
            }
            println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        } else {
            print_report(&report);
            if rpc_dry.reclaimable_bytes > 0 {
                println!(
                    "  rpc cache reclaimable: {} GiB",
                    fmt_gib(rpc_dry.reclaimable_bytes as f64 / crate::finder::GIB)
                );
            }
            if !report.candidates.is_empty() {
                println!(
                    "dry run: nothing changed; re-run with `llm-find prune --apply --yes` to remove candidate entries from config.json"
                );
            }
        }
        return Ok(0);
    }

    if !report.enabled && !force {
        eprintln!(
            "llm-find: models_cleanup.prune_unused is false; set it to true or pass --force to apply"
        );
        return Ok(2);
    }
    if !yes {
        eprintln!(
            "llm-find: refusing to modify config.json without --yes; re-run with `llm-find prune --apply --yes`"
        );
        return Ok(2);
    }
    let rpc_applied = crate::finder::pooled::prune_local_rpc_cache(state_dir, true);
    if report.candidates.is_empty() {
        if as_json {
            let mut out = serde_json::to_value(&report).unwrap_or_else(|_| serde_json::json!({}));
            if rpc_applied.reclaimed_bytes > 0 {
                out["rpc_cache_reclaimed_bytes"] = serde_json::json!(rpc_applied.reclaimed_bytes);
            }
            println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        } else {
            print_report(&report);
        }
        return Ok(0);
    }

    let names: Vec<String> = report.candidates.iter().map(|c| c.name.clone()).collect();
    let removed = remove_models_from_cfg(&mut cfg, &names);
    save_config_with_backup(state_dir, &cfg)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "removed": names,
                "removed_count": removed,
                "report": report,
                "note": "Removed entries from config.json; weight files on disk were left untouched.",
            }))
            .unwrap_or_default()
        );
    } else {
        print_report(&report);
        println!(
            "removed {} model entry/entries from config.json: {}",
            removed,
            names.join(", ")
        );
        println!("note: weight files in the Hugging Face cache were left untouched.");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock;
    use crate::kit::test_env::unique_temp_dir;
    use serde_json::json;
    use std::fs;

    fn sample_cfg() -> Value {
        json!({
            "default_model": "default-coder",
            "models_cleanup": {
                "prune_unused": true,
                "window_days": 30,
                "min_requests": 1,
                "keep_models": ["pinned-helper"]
            },
            "models": {
                "default-coder": {"size_gib": 14.0, "capabilities": ["code"]},
                "active-large": {"size_gib": 28.0, "capabilities": ["code", "reasoning"]},
                "pinned-helper": {"size_gib": 4.0, "capabilities": ["code"]},
                "sole-vision": {"size_gib": 6.0, "capabilities": ["vision"]},
                "stale-redundant": {"size_gib": 9.5, "capabilities": ["code"]}
            }
        })
    }

    #[test]
    fn iso_utc_formats_known_epochs() {
        assert_eq!(iso_utc_from_epoch(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc_from_epoch(1_704_067_200), "2024-01-01T00:00:00Z");
    }

    #[test]
    fn plan_preserves_active_large_default_kept_and_sole_providers() {
        let cfg = sample_cfg();
        let mut usage = BTreeMap::new();
        usage.insert(
            "active-large".to_string(),
            (12, Some("2026-12-20T00:00:00Z".to_string())),
        );
        let report = plan_prune(&cfg, &usage, None, None);
        assert!(report.enabled);
        let cand_names: Vec<&str> = report.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(cand_names, vec!["stale-redundant"]);
        assert!((report.reclaimable_gib - 9.5).abs() < 1e-6);

        let kept_names: Vec<&str> = report.kept.iter().map(|k| k.name.as_str()).collect();
        assert!(kept_names.contains(&"active-large"));
        assert!(kept_names.contains(&"default-coder"));
        assert!(kept_names.contains(&"pinned-helper"));
        assert!(kept_names.contains(&"sole-vision"));
        let sole = report
            .kept
            .iter()
            .find(|k| k.name == "sole-vision")
            .unwrap();
        assert!(sole.sole_provider);
        assert!(sole.reason.contains("sole provider"));
    }

    #[test]
    fn empty_usage_preserves_all_models() {
        let cfg = sample_cfg();
        let report = plan_prune(&cfg, &BTreeMap::new(), None, None);
        assert!(report.candidates.is_empty());
        assert_eq!(report.kept.len(), 5);
    }

    #[test]
    fn disabled_config_refuses_apply_without_force_and_apply_yes_prunes_candidate() {
        let _lock = crate::kit::test_env::lock_env();
        let dir = unique_temp_dir("locaility-prune-apply");
        let mut cfg = sample_cfg();
        cfg["models_cleanup"]["prune_unused"] = json!(false);
        fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
        let conn = Connection::open(dir.join("locaility.db")).unwrap();
        conn.execute_batch("CREATE TABLE requests (ts TEXT, model TEXT, kind TEXT);")
            .unwrap();
        conn.execute(
            "INSERT INTO requests (ts, model, kind) VALUES (?1, 'active-large', 'local')",
            [clock::utc_now_iso()],
        )
        .unwrap();
        drop(conn);

        // Disabled config refuses --apply --yes without --force.
        let code = cmd_prune(&["--apply".into(), "--yes".into()], &dir).unwrap();
        assert_eq!(code, 2);

        // Missing --yes refuses even with --force.
        let code = cmd_prune(&["--apply".into(), "--force".into()], &dir).unwrap();
        assert_eq!(code, 2);

        // --apply --yes --force removes only stale-redundant.
        let code = cmd_prune(&["--apply".into(), "--yes".into(), "--force".into()], &dir).unwrap();
        assert_eq!(code, 0);
        let updated = load_state_config(&dir);
        let models = updated.get("models").unwrap().as_object().unwrap();
        assert!(!models.contains_key("stale-redundant"));
        assert!(models.contains_key("active-large"));
        assert!(models.contains_key("sole-vision"));
        let _ = fs::remove_dir_all(&dir);
    }
}
