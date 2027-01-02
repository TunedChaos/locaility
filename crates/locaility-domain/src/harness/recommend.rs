// crates/locaility-domain/src/harness/recommend.rs
//! Multi-axis 6-question harness selection advisor, side-by-side comparison,
//! Complementary Pair `auto` onboarding recommender, walk-away portability
//! scorer, and interactive `--guided` / `?` terminal wizard.

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli_install::prompt_line;
use crate::config::Config;
use crate::profiles::model_intel::{load_verified_model_intel, lookup_model_intel};
use crate::selector::parse_params_b_from_text;

use super::intel_sync::load_verified_harness_intel;
use super::prereqs::check_prereqs;
use super::{
    detect_all, find_graveyard_match, load_catalog, AutonomyTier, ComplexityTier, GraveyardEntry,
    HarnessEntry, HarnessRubric, HarnessTier, HookRating, LicenseClass, RecoveryTier, RubricRating,
};

#[cfg(test)]
#[path = "recommend_tests.rs"]
mod tests;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RecommendReq {
    pub need: Option<String>,
    pub model_hint: Option<String>,
    pub profile_hint: Option<String>,
    pub max_vram_gib: Option<f64>,
    pub min_autonomy: Option<AutonomyTier>,
    pub min_recovery: Option<RecoveryTier>,
    pub min_sandboxing: Option<RubricRating>,
    pub require_full_hooks: bool,
    pub max_complexity: Option<ComplexityTier>,
    pub open_source_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecommendCandidate {
    pub id: String,
    pub name: String,
    pub tier: HarnessTier,
    pub score: f64,
    pub walk_away_score: u8,
    pub installed: bool,
    pub prereqs_satisfied: bool,
    pub missing_prereqs: Vec<String>,
    pub edit_format: String,
    pub rationale: String,
    pub rubric: HarnessRubric,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplementaryPairSuggestion {
    pub tool_loop_id: String,
    pub edit_diff_id: String,
    pub rationale: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecommendReport {
    pub recommendation: Option<RecommendCandidate>,
    pub alternatives: Vec<RecommendCandidate>,
    pub complementary_auto_pair: Option<ComplementaryPairSuggestion>,
    pub avoid: Vec<GraveyardEntry>,
    pub hardware_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareRow {
    pub id: String,
    pub name: String,
    pub tier: HarnessTier,
    pub protocol: String,
    pub installed: bool,
    pub prereqs_satisfied: bool,
    pub missing_prereqs: Vec<String>,
    pub walk_away_score: u8,
    pub edit_format: String,
    pub fit: String,
    pub rubric: HarnessRubric,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareReport {
    pub rows: Vec<CompareRow>,
    pub axis_leaders: BTreeMap<String, String>,
    pub graveyard_warnings: Vec<GraveyardEntry>,
}

pub fn walk_away_score(entry: &HarnessEntry) -> u8 {
    let mut score: u16 = match entry.rubric.license_class {
        LicenseClass::OpenSource => 35,
        LicenseClass::SourceAvailable => 18,
        LicenseClass::Proprietary => 0,
    };
    if entry.capabilities.rules {
        score += 20;
        if entry
            .rules_path
            .as_deref()
            .is_some_and(|p| p.ends_with("AGENTS.md"))
        {
            score += 5;
        }
    }
    if entry.capabilities.skills {
        score += 15;
    }
    if entry.capabilities.mcp {
        score += 15;
    }
    if entry.capabilities.multi_model {
        score += 10;
    }
    score.min(100) as u8
}

fn infer_hardware_context(
    state_dir: &Path,
    cfg_json: &Value,
    req: &RecommendReq,
) -> (bool, f64, f64, String) {
    let parsed_cfg = Config::from_value(cfg_json).unwrap_or_default();
    let profile = req
        .profile_hint
        .clone()
        .or_else(|| parsed_cfg.profile.clone())
        .unwrap_or_else(|| "auto".to_string());
    let max_gpu_gib = req.max_vram_gib.unwrap_or_else(|| {
        parsed_cfg
            .slots
            .iter()
            .filter(|s| {
                s.device
                    .as_deref()
                    .unwrap_or("gpu")
                    .eq_ignore_ascii_case("gpu")
            })
            .map(|s| s.memory_gib)
            .fold(0.0_f64, f64::max)
    });
    let model_intel = load_verified_model_intel(state_dir);
    let best_params_b = if let Some(ref hint) = req.model_hint {
        parsed_cfg
            .models
            .get(hint)
            .and_then(|s| s.params_b)
            .or_else(|| {
                model_intel
                    .as_ref()
                    .and_then(|b| lookup_model_intel(b, hint, None, None))
                    .and_then(|e| e.param_count_b)
            })
            .or_else(|| parse_params_b_from_text(hint))
            .unwrap_or(14.0)
    } else {
        parsed_cfg
            .models
            .iter()
            .filter_map(|(n, s)| s.params_b.or_else(|| parse_params_b_from_text(n)))
            .fold(0.0_f64, f64::max)
            .max(if max_gpu_gib >= 16.0 { 24.0 } else { 14.0 })
    };
    let is_cpu_or_small = profile.eq_ignore_ascii_case("cpu")
        || (req.max_vram_gib.is_some() && max_gpu_gib < 8.0)
        || best_params_b <= 12.0;
    let summary = format!(
        "profile={profile}, vram_budget={max_gpu_gib:.1} GiB, target_params={best_params_b:.1}B"
    );
    (is_cpu_or_small, max_gpu_gib, best_params_b, summary)
}

pub fn recommend_harness(
    state_dir: &Path,
    cfg_json: &Value,
    req: &RecommendReq,
) -> RecommendReport {
    let catalog = load_catalog(state_dir).unwrap_or_default();
    let detected = detect_all(state_dir);
    let h_intel = load_verified_harness_intel(state_dir);

    let mut all_graveyard = catalog.graveyard.clone();
    if let Some(ref hi) = h_intel {
        for g in &hi.graveyard_updates {
            if !all_graveyard.iter().any(|x| x.id == g.id) {
                all_graveyard.push(g.clone());
            }
        }
    }

    let (is_cpu_or_small, max_gpu_gib, best_params_b, hardware_summary) =
        infer_hardware_context(state_dir, cfg_json, req);
    let need_low = req.need.as_deref().unwrap_or("").to_ascii_lowercase();

    let mut scored: Vec<RecommendCandidate> = Vec::new();
    for entry in &catalog.harnesses {
        if all_graveyard.iter().any(|g| g.matches_query(&entry.id)) {
            continue;
        }
        if req.open_source_only && entry.rubric.license_class != LicenseClass::OpenSource {
            continue;
        }
        if let Some(min_aut) = req.min_autonomy {
            if entry.rubric.autonomy < min_aut {
                continue;
            }
        }
        if let Some(min_rec) = req.min_recovery {
            if entry.rubric.recovery < min_rec {
                continue;
            }
        }
        if let Some(min_sb) = req.min_sandboxing {
            if entry.rubric.sandboxing < min_sb {
                continue;
            }
        }
        if req.require_full_hooks && entry.rubric.lifecycle_hooks != HookRating::Full {
            continue;
        }
        if let Some(max_cmp) = req.max_complexity {
            if entry.rubric.complexity > max_cmp {
                continue;
            }
        }

        let is_installed = detected.iter().any(|d| d.id == entry.id && d.installed);
        let prereq_rep = check_prereqs(Some(&entry.id), &entry.prereqs);
        let walk_score = walk_away_score(entry);
        let edit_fmt = entry.pairing_hints.edit_format.clone();
        let is_diff = matches!(edit_fmt.as_str(), "edit_diff" | "hash_anchored");

        let mut score = match entry.tier {
            HarnessTier::Recommended => 78.0,
            HarnessTier::Verified => 70.0,
            HarnessTier::Community => 58.0,
            HarnessTier::Utility => 50.0,
        };
        if let Some(remote_sc) = h_intel
            .as_ref()
            .and_then(|hi| hi.remote_scores.get(&entry.id).copied())
        {
            score = 0.75 * score + 0.25 * remote_sc;
        }

        let mut reasons = Vec::new();
        if is_cpu_or_small {
            if is_diff || entry.capabilities.weak_tool_call_fallback {
                score += 20.0;
                reasons.push(format!(
                    "{} resilience on {:.0}B/CPU models",
                    edit_fmt, best_params_b
                ));
            } else if edit_fmt == "tool_call" {
                score -= 14.0;
            }
            if entry.pairing_hints.low_ram_friendly {
                score += 5.0;
            }
        } else {
            if edit_fmt == "tool_call" && entry.capabilities.mcp {
                score += 12.0;
                reasons.push(format!(
                    "full tool-loop + MCP pairing on {:.0} GiB / {:.0}B",
                    max_gpu_gib.max(16.0),
                    best_params_b
                ));
            }
            if entry.rubric.lifecycle_hooks == HookRating::Full {
                score += 6.0;
                reasons.push("enforceable PreToolUse hooks".to_string());
            }
        }

        if need_low.contains("unattended") || need_low.contains("headless") {
            if entry.rubric.autonomy == AutonomyTier::Headless {
                score += 10.0;
                reasons.push("headless autonomy".to_string());
            }
            if entry.rubric.recovery >= RecoveryTier::Resumable {
                score += 5.0;
            }
        }
        if need_low.contains("sandbox") && entry.rubric.sandboxing == RubricRating::Strong {
            score += 12.0;
            reasons.push("strong OS/container sandboxing".to_string());
        }
        if need_low.contains("review") && entry.capabilities.read_only_agent {
            score += 10.0;
            reasons.push("dedicated read-only review agent".to_string());
        }
        if is_installed {
            score += 4.0;
            reasons.push("already installed".to_string());
        } else if prereq_rep.missing.is_empty() {
            score += 2.0;
        }
        score += (walk_score as f64) * 0.06;

        if reasons.is_empty() {
            reasons.push(entry.fit.clone());
        }

        scored.push(RecommendCandidate {
            id: entry.id.clone(),
            name: entry.display_name().to_string(),
            tier: entry.tier,
            score: (score * 10.0).round() / 10.0,
            walk_away_score: walk_score,
            installed: is_installed,
            prereqs_satisfied: prereq_rep.missing.is_empty(),
            missing_prereqs: prereq_rep.missing,
            edit_format: edit_fmt,
            rationale: reasons.join("; "),
            rubric: entry.rubric.clone(),
        });
    }

    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.walk_away_score.cmp(&a.walk_away_score))
            .then_with(|| a.id.cmp(&b.id))
    });

    let tool_pick = scored
        .iter()
        .find(|c| c.edit_format == "tool_call")
        .map(|c| c.id.clone())
        .or_else(|| Some("opencode".to_string()));
    let diff_pick = scored
        .iter()
        .find(|c| matches!(c.edit_format.as_str(), "edit_diff" | "hash_anchored"))
        .map(|c| c.id.clone())
        .or_else(|| Some("cecli".to_string()));
    let complementary_auto_pair = match (tool_pick, diff_pick) {
        (Some(t), Some(d)) if t != d => Some(ComplementaryPairSuggestion {
            rationale: format!(
                "Install and wire both '{t}' (multi-file tool/MCP loop) and '{d}' (edit-diff resilience) with harness='auto' for hands-off per-task routing and automatic retry failover."
            ),
            tool_loop_id: t,
            edit_diff_id: d,
        }),
        _ => None,
    };

    let recommendation = scored.first().cloned();
    let alternatives: Vec<RecommendCandidate> = scored.into_iter().skip(1).take(3).collect();
    let avoid: Vec<GraveyardEntry> = all_graveyard
        .into_iter()
        .filter(|g| {
            g.status == "integrity_flagged"
                || g.id == "roo-code"
                || (!need_low.is_empty() && need_low.contains(&g.id.to_ascii_lowercase()))
        })
        .take(5)
        .collect();

    RecommendReport {
        recommendation,
        alternatives,
        complementary_auto_pair,
        avoid,
        hardware_summary,
    }
}

pub fn compare_harnesses(
    state_dir: &Path,
    ids: &[String],
    _model_hint: Option<&str>,
) -> CompareReport {
    let catalog = load_catalog(state_dir).unwrap_or_default();
    let detected = detect_all(state_dir);
    let h_intel = load_verified_harness_intel(state_dir);

    let mut all_graveyard = catalog.graveyard.clone();
    if let Some(hi) = h_intel {
        all_graveyard.extend(hi.graveyard_updates);
    }

    let mut rows = Vec::new();
    let mut graveyard_warnings = Vec::new();

    for raw_id in ids {
        let q = raw_id.trim();
        if q.is_empty() {
            continue;
        }
        if let Some(g) = find_graveyard_match(&all_graveyard, q) {
            if !graveyard_warnings
                .iter()
                .any(|x: &GraveyardEntry| x.id == g.id)
            {
                graveyard_warnings.push(g.clone());
            }
            continue;
        }
        if let Some(entry) = catalog
            .harnesses
            .iter()
            .find(|e| e.id.eq_ignore_ascii_case(q))
        {
            let installed = detected.iter().any(|d| d.id == entry.id && d.installed);
            let prereq_rep = check_prereqs(Some(&entry.id), &entry.prereqs);
            rows.push(CompareRow {
                id: entry.id.clone(),
                name: entry.display_name().to_string(),
                tier: entry.tier,
                protocol: entry.protocol.clone(),
                installed,
                prereqs_satisfied: prereq_rep.missing.is_empty(),
                missing_prereqs: prereq_rep.missing,
                walk_away_score: walk_away_score(entry),
                edit_format: entry.pairing_hints.edit_format.clone(),
                fit: entry.fit.clone(),
                rubric: entry.rubric.clone(),
            });
        }
    }

    let mut axis_leaders = BTreeMap::new();
    if let Some(sb) = rows
        .iter()
        .max_by_key(|r| (r.rubric.sandboxing, r.walk_away_score))
    {
        axis_leaders.insert("strongest_sandbox".to_string(), sb.id.clone());
    }
    if let Some(diff) = rows
        .iter()
        .find(|r| matches!(r.edit_format.as_str(), "edit_diff" | "hash_anchored"))
    {
        axis_leaders.insert("best_weak_model_diff".to_string(), diff.id.clone());
    }
    if let Some(wa) = rows.iter().max_by_key(|r| r.walk_away_score) {
        axis_leaders.insert("highest_walk_away_portability".to_string(), wa.id.clone());
    }

    CompareReport {
        rows,
        axis_leaders,
        graveyard_warnings,
    }
}

pub fn run_guided_picker(state_dir: &Path, cfg_json: &Value) -> Result<Option<String>, String> {
    if !std::io::stdin().is_terminal() {
        return Err("guided harness picker requires an interactive terminal".to_string());
    }
    println!("== Guided Harness Advisor");
    let sup = prompt_line(
        "1/4 Supervision [1=interactive/bounded, 2=unattended headless]",
        "1",
    );
    let guard = prompt_line(
        "2/4 Guardrails [1=standard, 2=strong sandbox, 3=full PreToolUse hooks]",
        "1",
    );
    let oss = prompt_line(
        "3/4 Licensing [1=open-source only, 2=allow source-available/proprietary]",
        "1",
    );
    let hw = prompt_line(
        "4/4 Local model profile [1=auto/16+ GiB GPU, 2=CPU or 4B-14B model]",
        "1",
    );

    let req = RecommendReq {
        min_autonomy: (sup.trim() == "2").then_some(AutonomyTier::Headless),
        min_sandboxing: (guard.trim() == "2").then_some(RubricRating::Strong),
        require_full_hooks: guard.trim() == "3",
        open_source_only: oss.trim() != "2",
        profile_hint: (hw.trim() == "2").then(|| "cpu".to_string()),
        max_vram_gib: (hw.trim() == "2").then_some(0.0),
        ..RecommendReq::default()
    };

    let rep = recommend_harness(state_dir, cfg_json, &req);
    let Some(top) = rep.recommendation else {
        println!("  no harness matched all strict filters; try relaxing hook or sandbox filters");
        return Ok(None);
    };
    println!(
        "  Top recommendation: {} (score {:.1}, walk-away {}/100) - {}",
        top.id, top.score, top.walk_away_score, top.rationale
    );
    for alt in &rep.alternatives {
        println!(
            "  Alternative:        {} (score {:.1}, walk-away {}/100) - {}",
            alt.id, alt.score, alt.walk_away_score, alt.rationale
        );
    }
    if let Some(pair) = &rep.complementary_auto_pair {
        println!(
            "  Auto Pair Tip:      {} + {} -> then `locaility harness select auto`",
            pair.tool_loop_id, pair.edit_diff_id
        );
    }
    let choice = prompt_line(
        "Select harness ID (or 'auto' for dynamic routing, or 'skip')",
        &top.id,
    );
    let trimmed = choice.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("skip") {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}
