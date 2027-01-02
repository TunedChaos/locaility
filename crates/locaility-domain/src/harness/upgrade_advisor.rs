// crates/locaility-domain/src/harness/upgrade_advisor.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cloud / third-party intelligence evaluator for uninstalled vetted coding
//! harnesses, on-demand install prompt builder, and dismissal memory.

#[cfg(test)]
#[path = "upgrade_advisor_tests.rs"]
mod tests;

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli_kit::load_config_json;
use crate::config::Config;
use crate::kit;
use crate::profiles::model_intel::{
    load_verified_model_intel, lookup_model_intel, ModelIntelBundle,
};
use crate::selector::{parse_params_b_from_text, SlotSnapshot, Tier};
use crate::version;

use super::auto_select::AutoHarnessIntent;
use super::intel_sync::{load_verified_harness_intel, HarnessIntelBundle};
use super::prereqs::check_prereqs;
use super::recommend::walk_away_score;
use super::{
    detect_all, load_catalog, load_harness_config_block, AutonomyTier, HarnessEntry, HarnessTier,
    HookRating, RubricRating,
};

pub const MIN_UPGRADE_SCORE_DELTA: f64 = 8.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessInstallPrompt {
    pub id: String,
    pub name: String,
    pub tier: HarnessTier,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_best_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_best_score: Option<f64>,
    pub score_delta: f64,
    pub trigger: String,
    pub rationale: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub third_party_score: Option<f64>,
    pub missing_prereqs: Vec<String>,
    pub any_requires_sudo: bool,
    pub install_cmd: String,
    pub mcp_hint: String,
    pub dismiss_cmd: String,
}

struct EvalContext {
    params_b: f64,
    needs_edit_diff: bool,
    needs_sandbox_unattended: bool,
    needs_read_only_review: bool,
    intent: AutoHarnessIntent,
}

#[allow(clippy::too_many_arguments)]
fn build_eval_context(
    raw_cfg: &Value,
    parsed_cfg: &Config,
    slots: &[SlotSnapshot],
    m_intel: Option<&ModelIntelBundle>,
    selected_model: Option<&str>,
    intent: AutoHarnessIntent,
    tier: Tier,
    task_hint: Option<&str>,
) -> EvalContext {
    let profile = raw_cfg
        .get("profile")
        .and_then(Value::as_str)
        .or(parsed_cfg.profile.as_deref())
        .unwrap_or("auto");

    let resolved_auto_model = match selected_model {
        Some(m) if crate::selector::parse_auto_target(m).is_none() => Some(m.to_string()),
        _ => crate::selector::select_model(
            parsed_cfg,
            slots,
            &|_| true,
            &crate::selector::PickRequest::default(),
        )
        .ok()
        .map(|p| p.model)
        .or_else(|| parsed_cfg.models.keys().next().cloned()),
    };
    let effective_model = resolved_auto_model.as_deref();

    let model_spec = effective_model.and_then(|m| parsed_cfg.models.get(m));
    let intel_entry = effective_model.and_then(|m| {
        m_intel.and_then(|b| {
            lookup_model_intel(b, m, model_spec.and_then(|s| s.source.as_deref()), None)
        })
    });

    let params_b = model_spec
        .and_then(|s| s.params_b)
        .or_else(|| intel_entry.and_then(|e| e.param_count_b))
        .or_else(|| effective_model.and_then(parse_params_b_from_text))
        .unwrap_or(match tier {
            Tier::Small => 8.0,
            Tier::Medium => 14.0,
            Tier::Large => 30.0,
        });

    let supports_tools = intel_entry
        .filter(|e| !e.supported_parameters.is_empty())
        .map(|e| {
            e.supported_parameters
                .iter()
                .any(|p| p.eq_ignore_ascii_case("tools"))
        })
        .unwrap_or(params_b >= 14.0);

    let active_slot_cpu = slots.iter().any(|s| {
        effective_model.is_some_and(|m| s.model.as_deref() == Some(m))
            && s.device.eq_ignore_ascii_case("cpu")
    }) || (!slots.is_empty()
        && slots.iter().all(|s| s.device.eq_ignore_ascii_case("cpu")));

    let needs_edit_diff = profile.eq_ignore_ascii_case("cpu")
        || active_slot_cpu
        || params_b <= 12.0
        || !supports_tools;
    let task_low = task_hint.unwrap_or("").to_ascii_lowercase();
    let needs_sandbox_unattended = intent == AutoHarnessIntent::Unattended
        || task_low.contains("sandbox")
        || task_low.contains("unattended")
        || task_low.contains("overnight");
    let needs_read_only_review =
        intent == AutoHarnessIntent::Review || task_low.contains("security_audit");

    EvalContext {
        params_b,
        needs_edit_diff,
        needs_sandbox_unattended,
        needs_read_only_review,
        intent,
    }
}

fn score_entry(
    entry: &HarnessEntry,
    ctx: &EvalContext,
    h_intel: Option<&HarnessIntelBundle>,
) -> (f64, Option<f64>, Vec<String>) {
    let mut score = match entry.tier {
        HarnessTier::Recommended => 78.0,
        HarnessTier::Verified => 70.0,
        HarnessTier::Community => 58.0,
        HarnessTier::Utility => 50.0,
    };
    let tp_score = h_intel
        .and_then(|hi| hi.remote_scores.get(&entry.id).copied())
        .filter(|s| s.is_finite() && *s > 0.0);
    let mut reasons = Vec::new();
    if let Some(tp) = tp_score {
        score = 0.60 * score + 0.40 * tp;
        reasons.push(format!("third-party intel {:.1}", tp));
    }

    let edit_fmt = entry.pairing_hints.edit_format.as_str();
    let is_diff = matches!(edit_fmt, "edit_diff" | "hash_anchored");
    if ctx.needs_edit_diff {
        if is_diff || entry.capabilities.weak_tool_call_fallback {
            score += 20.0;
            reasons.push(format!(
                "{edit_fmt} resilience for {:.0}B/CPU model",
                ctx.params_b
            ));
        } else if edit_fmt == "tool_call" {
            score -= 14.0;
        }
        if entry.pairing_hints.low_ram_friendly {
            score += 4.0;
        }
    } else {
        if edit_fmt == "tool_call" && entry.capabilities.mcp {
            score += 12.0;
            reasons.push("tool-call + MCP fit".to_string());
        }
        if entry.rubric.lifecycle_hooks == HookRating::Full {
            score += 6.0;
            reasons.push("full lifecycle hooks".to_string());
        }
    }

    if ctx.intent == AutoHarnessIntent::Edit && is_diff {
        score += 6.0;
    }
    if ctx.needs_sandbox_unattended {
        if entry.rubric.autonomy == AutonomyTier::Headless {
            score += 10.0;
            reasons.push("headless autonomy".to_string());
        }
        if entry.rubric.sandboxing == RubricRating::Strong {
            score += 10.0;
            reasons.push("strong OS sandboxing".to_string());
        }
    }
    if ctx.needs_read_only_review && entry.capabilities.read_only_agent {
        score += 10.0;
        reasons.push("read-only review mode".to_string());
    }
    score += (walk_away_score(entry) as f64) * 0.06;
    if reasons.is_empty() {
        reasons.push(entry.fit.clone());
    }
    ((score * 10.0).round() / 10.0, tp_score, reasons)
}

fn has_diff_resilience(e: &HarnessEntry) -> bool {
    matches!(
        e.pairing_hints.edit_format.as_str(),
        "edit_diff" | "hash_anchored"
    ) || e.capabilities.weak_tool_call_fallback
}

fn has_sandbox_headless(e: &HarnessEntry) -> bool {
    e.rubric.autonomy == AutonomyTier::Headless && e.rubric.sandboxing == RubricRating::Strong
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_uninstalled_upgrade_with_detected(
    state_dir: &Path,
    raw_cfg: &Value,
    parsed_cfg: &Config,
    slots: &[SlotSnapshot],
    installed_pool: &[HarnessEntry],
    selected_model: Option<&str>,
    intent: AutoHarnessIntent,
    tier: Tier,
    task_hint: Option<&str>,
    installed_ids_override: Option<&[String]>,
) -> Option<HarnessInstallPrompt> {
    let catalog = load_catalog(state_dir).ok()?;
    let h_cfg = load_harness_config_block(raw_cfg);
    let h_intel = load_verified_harness_intel(state_dir);
    let m_intel = load_verified_model_intel(state_dir);

    let mut all_graveyard = catalog.graveyard;
    if let Some(ref hi) = h_intel {
        all_graveyard.extend(hi.graveyard_updates.clone());
    }

    let installed_ids: Vec<String> = match installed_ids_override {
        Some(ids) => ids.to_vec(),
        None => detect_all(state_dir)
            .into_iter()
            .filter(|d| d.installed)
            .map(|d| d.id)
            .collect(),
    };

    let ctx = build_eval_context(
        raw_cfg,
        parsed_cfg,
        slots,
        m_intel.as_ref(),
        selected_model,
        intent,
        tier,
        task_hint,
    );

    let active_installed: Vec<&HarnessEntry> = if !installed_pool.is_empty() {
        installed_pool.iter().collect()
    } else {
        catalog
            .harnesses
            .iter()
            .filter(|e| installed_ids.iter().any(|id| id == &e.id))
            .collect()
    };

    let best_installed = active_installed
        .iter()
        .filter(|e| {
            !all_graveyard.iter().any(|g| {
                g.matches_query(&e.id)
                    || e.source_repo
                        .as_deref()
                        .is_some_and(|sr| g.matches_query(sr))
            })
        })
        .map(|e| {
            let (sc, _, _) = score_entry(e, &ctx, h_intel.as_ref());
            (e.id.clone(), sc)
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

    let mut best_uninstalled: Option<(&HarnessEntry, f64, Option<f64>, Vec<String>)> = None;
    for entry in &catalog.harnesses {
        if installed_ids.iter().any(|id| id == &entry.id) {
            continue;
        }
        if entry.effective_install_cmd().is_none() {
            continue;
        }
        if h_cfg
            .dismissed_recommendations
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&entry.id))
        {
            continue;
        }
        if all_graveyard.iter().any(|g| {
            g.matches_query(&entry.id)
                || entry
                    .source_repo
                    .as_deref()
                    .is_some_and(|sr| g.matches_query(sr))
        }) {
            continue;
        }
        let (sc, tp, reasons) = score_entry(entry, &ctx, h_intel.as_ref());
        if best_uninstalled
            .as_ref()
            .is_none_or(|(_, best_sc, _, _)| sc > *best_sc)
        {
            best_uninstalled = Some((entry, sc, tp, reasons));
        }
    }

    let (cand, cand_score, tp_score, reasons) = best_uninstalled?;
    let (inst_id, inst_score) = match best_installed {
        Some((id, sc)) => (Some(id), Some(sc)),
        None => (None, None),
    };
    let delta = ((cand_score - inst_score.unwrap_or(0.0)) * 10.0).round() / 10.0;

    let diff_gap = ctx.needs_edit_diff
        && has_diff_resilience(cand)
        && !active_installed.iter().any(|e| has_diff_resilience(e));
    let sandbox_gap = ctx.needs_sandbox_unattended
        && has_sandbox_headless(cand)
        && !active_installed.iter().any(|e| has_sandbox_headless(e));

    let trigger = if inst_id.is_none() {
        "no_installed_harness"
    } else if (diff_gap || sandbox_gap) && delta > 0.0 {
        "capability_gap"
    } else if delta >= MIN_UPGRADE_SCORE_DELTA {
        "score_margin"
    } else {
        return None;
    };

    let prereq_rep = check_prereqs(Some(&cand.id), &cand.prereqs);
    let install_cmd = cand.effective_install_cmd().unwrap_or("").to_string();
    let cmd_sudo = install_cmd.contains("sudo ");
    let mcp_hint = format!(
        "locaility_harness(action=\"install_start\", harness=\"{}\", install_prereqs={})",
        cand.id,
        !prereq_rep.missing.is_empty()
    );

    Some(HarnessInstallPrompt {
        id: cand.id.clone(),
        name: cand.display_name().to_string(),
        tier: cand.tier,
        score: cand_score,
        installed_best_id: inst_id,
        installed_best_score: inst_score,
        score_delta: delta,
        trigger: trigger.to_string(),
        rationale: reasons.join(", "),
        third_party_score: tp_score,
        missing_prereqs: prereq_rep.missing,
        any_requires_sudo: prereq_rep.any_requires_sudo || cmd_sudo,
        install_cmd,
        mcp_hint,
        dismiss_cmd: format!("locaility harness dismiss {}", cand.id),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_uninstalled_upgrade(
    state_dir: &Path,
    raw_cfg: &Value,
    parsed_cfg: &Config,
    slots: &[SlotSnapshot],
    installed_pool: &[HarnessEntry],
    selected_model: Option<&str>,
    intent: AutoHarnessIntent,
    tier: Tier,
    task_hint: Option<&str>,
) -> Option<HarnessInstallPrompt> {
    evaluate_uninstalled_upgrade_with_detected(
        state_dir,
        raw_cfg,
        parsed_cfg,
        slots,
        installed_pool,
        selected_model,
        intent,
        tier,
        task_hint,
        None,
    )
}

pub fn format_agent_upgrade_prompt(p: &HarnessInstallPrompt) -> String {
    let vs = p
        .installed_best_id
        .as_deref()
        .map(|id| format!(" over installed '{id}'"))
        .unwrap_or_default();
    format!(
        "Harness upgrade suggestion: uninstalled '{}' ({}) scores +{:.1}{} for this task/model ({}). Ask the user if they want to download and install '{}' via {} (or dismiss via `{}`).",
        p.id, p.name, p.score_delta, vs, p.rationale, p.id, p.mcp_hint, p.dismiss_cmd
    )
}

pub fn dismiss_harness_recommendation(
    state_dir: &Path,
    harness_id: Option<&str>,
    reset: bool,
) -> Result<Vec<String>, String> {
    let path = state_dir.join("config.json");
    let mut cfg = load_config_json(state_dir);
    let mut block = load_harness_config_block(&cfg);
    if reset {
        block.dismissed_recommendations.clear();
    } else if let Some(raw_id) = harness_id.map(str::trim).filter(|s| !s.is_empty()) {
        if !block
            .dismissed_recommendations
            .iter()
            .any(|d| d.eq_ignore_ascii_case(raw_id))
        {
            block.dismissed_recommendations.push(raw_id.to_string());
        }
    } else {
        return Err("provide a harness ID to dismiss or pass reset=true".to_string());
    }
    block.dismissed_recommendations.sort();
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| "config.json is not a JSON object".to_string())?;
    let mut h_obj = obj
        .get("harness")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if !h_obj.contains_key("id") {
        h_obj.insert("id".to_string(), json!(block.id));
    }
    if block.dismissed_recommendations.is_empty() {
        h_obj.remove("dismissed_recommendations");
    } else {
        h_obj.insert(
            "dismissed_recommendations".to_string(),
            json!(block.dismissed_recommendations),
        );
    }
    obj.insert("harness".to_string(), Value::Object(h_obj));
    if path.is_file() {
        let _ = version::backup_config(state_dir);
    }
    kit::atomic_write(
        &path,
        serde_json::to_string_pretty(&cfg)
            .unwrap_or_default()
            .as_bytes(),
        None,
    )?;
    Ok(block.dismissed_recommendations)
}

pub fn cmd_dismiss(argv: &[String], state_dir: &Path) -> i32 {
    let as_json = argv.iter().any(|a| a == "--json");
    let reset = argv.iter().any(|a| a == "--reset");
    let list_only = argv.iter().any(|a| a == "--list");
    if argv
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "help"))
    {
        println!(
            "usage: locaility harness dismiss <ID|--list|--reset> [--json]\n\nSuppress or reset uninstalled harness upgrade suggestions ('Don't ask again')."
        );
        return 0;
    }
    if list_only {
        let cfg = load_config_json(state_dir);
        let list = load_harness_config_block(&cfg).dismissed_recommendations;
        if as_json {
            println!("{}", json!({"dismissed_recommendations": list}));
        } else if list.is_empty() {
            println!("(no dismissed harness recommendations)");
        } else {
            println!("dismissed harness recommendations: {}", list.join(", "));
        }
        return 0;
    }
    let target = argv[1..]
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str);
    match dismiss_harness_recommendation(state_dir, target, reset) {
        Ok(list) => {
            if as_json {
                println!("{}", json!({"ok": true, "dismissed_recommendations": list}));
            } else if reset {
                println!("cleared dismissed harness recommendations");
            } else {
                println!(
                    "dismissed harness recommendation '{}' (active dismissals: {})",
                    target.unwrap_or(""),
                    list.join(", ")
                );
            }
            0
        }
        Err(e) => {
            eprintln!("locaility harness dismiss: {e}");
            2
        }
    }
}
