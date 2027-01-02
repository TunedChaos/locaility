// crates/locaility-domain/src/harness/auto_select.rs
//! Hands-off dynamic harness pool resolver (`harness.id = "auto"` and
//! `auto:<edit|build|review|unattended|triage>`), unwired-binary safety guard,
//! graveyard sidelining, and `PickResult` / `StrategyPlan` enrichment.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bandit_joint::rank_joint_arms_for_facet;
use crate::cli_kit::load_config_json;
use crate::config::Config;
use crate::facets::extract_prompt_facets;
use crate::selector::{PickResult, SlotSnapshot};
use crate::strategy::StrategyPlan;

use super::bridge_advisor::evaluate_bridge_upgrade;
use super::intel_sync::load_verified_harness_intel;
use super::upgrade_advisor::evaluate_uninstalled_upgrade;
use super::{
    detect_all, is_valid_auto_selector, load_catalog, load_harness_config_block, wire, HarnessEntry,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoHarnessIntent {
    General,
    Edit,
    Build,
    Review,
    Unattended,
    Triage,
}

#[derive(Debug, Clone)]
pub struct AutoPoolResolution {
    pub eligible: Vec<HarnessEntry>,
    pub sidelined_graveyard: Vec<String>,
    pub excluded_by_user: Vec<String>,
    pub skipped_unwired: Vec<String>,
}

pub fn infer_intent(
    task_hint: Option<&str>,
    prompt_hint: Option<&str>,
    read_only: bool,
) -> AutoHarnessIntent {
    if read_only {
        return AutoHarnessIntent::Review;
    }
    let combined =
        format!("{} {}", task_hint.unwrap_or(""), prompt_hint.unwrap_or("")).to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| combined.contains(w));
    if has(&["review", "critique", "audit", "inspect", "security_audit"]) {
        AutoHarnessIntent::Review
    } else if has(&[
        "unattended",
        "overnight",
        "autonomous",
        "headless",
        "daemon",
    ]) {
        AutoHarnessIntent::Unattended
    } else if has(&["triage", "summarize", "summary", "classify", "log"]) {
        AutoHarnessIntent::Triage
    } else if has(&["typo", "rename", "patch", "small edit", "one-line", "edit"])
        && !has(&["multi-file", "implement", "architecture", "test suite"])
    {
        AutoHarnessIntent::Edit
    } else if has(&[
        "build",
        "implement",
        "feature",
        "multi-file",
        "refactor",
        "test",
        "code",
    ]) {
        AutoHarnessIntent::Build
    } else {
        AutoHarnessIntent::General
    }
}

/// Returns `Some(intent)` when `selector_or_id` is `"auto"` or `"auto:<intent>"`,
/// or `None` when a concrete harness ID is pinned.
pub fn parse_auto_intent(
    selector_or_id: Option<&str>,
    task_hint: Option<&str>,
    prompt_hint: Option<&str>,
    read_only: bool,
) -> Option<AutoHarnessIntent> {
    let raw = selector_or_id.unwrap_or("auto").trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
        return Some(infer_intent(task_hint, prompt_hint, read_only));
    }
    let lower = raw.to_ascii_lowercase();
    if let Some(sub) = lower.strip_prefix("auto:") {
        return match sub.trim() {
            "edit" | "diff" | "patch" => Some(AutoHarnessIntent::Edit),
            "build" | "code" => Some(AutoHarnessIntent::Build),
            "review" | "audit" | "critique" => Some(AutoHarnessIntent::Review),
            "unattended" | "headless" => Some(AutoHarnessIntent::Unattended),
            "triage" | "fast" => Some(AutoHarnessIntent::Triage),
            _ => None,
        };
    }
    None
}

/// Resolve the hands-off auto-routing pool: strictly **installed AND LocAIlity-wired**
/// harnesses that are not in `harness.exclude` and not in static or weekly `graveyard`.
pub fn resolve_auto_harness_pool_with_detected(
    state_dir: &Path,
    cfg_json: &Value,
    installed_ids_override: Option<&[String]>,
) -> AutoPoolResolution {
    let catalog = load_catalog(state_dir).unwrap_or_default();
    let h_cfg = load_harness_config_block(cfg_json);
    let gw_base = wire::gateway_base_url(cfg_json);

    let mut all_graveyard = catalog.graveyard.clone();
    if let Some(intel) = load_verified_harness_intel(state_dir) {
        all_graveyard.extend(intel.graveyard_updates);
    }

    let installed_set: Vec<String> = match installed_ids_override {
        Some(ids) => ids.to_vec(),
        None => detect_all(state_dir)
            .into_iter()
            .filter(|d| d.installed)
            .map(|d| d.id)
            .collect(),
    };

    let mut eligible = Vec::new();
    let mut sidelined_graveyard = Vec::new();
    let mut excluded_by_user = Vec::new();
    let mut skipped_unwired = Vec::new();

    for entry in catalog.harnesses {
        if !installed_set.iter().any(|id| id == &entry.id) {
            continue;
        }
        if all_graveyard.iter().any(|g| {
            g.matches_query(&entry.id)
                || entry
                    .source_repo
                    .as_deref()
                    .is_some_and(|sr| g.matches_query(sr))
        }) {
            sidelined_graveyard.push(entry.id);
            continue;
        }
        if h_cfg
            .exclude
            .iter()
            .any(|ex| ex.eq_ignore_ascii_case(&entry.id))
        {
            excluded_by_user.push(entry.id);
            continue;
        }
        if !wire::is_wired(&entry, &gw_base) {
            skipped_unwired.push(entry.id);
            continue;
        }
        eligible.push(entry);
    }

    AutoPoolResolution {
        eligible,
        sidelined_graveyard,
        excluded_by_user,
        skipped_unwired,
    }
}

pub fn resolve_auto_harness_pool(state_dir: &Path, cfg_json: &Value) -> AutoPoolResolution {
    resolve_auto_harness_pool_with_detected(state_dir, cfg_json, None)
}

pub fn format_harness_cmd_hint(entry: &HarnessEntry, model: &str, read_only: bool) -> String {
    let tpl = if read_only {
        entry
            .read_only_template
            .as_deref()
            .unwrap_or(&entry.run_template)
    } else {
        entry.run_template.as_str()
    };
    let rendered = tpl
        .replace("{model}", model)
        .replace("\"{prompt}\"", "\"<prompt>\"")
        .replace("{prompt}", "\"<prompt>\"");
    if entry.stdin_prompt && !tpl.contains("{prompt}") {
        format!("printf '%s\\n' \"<prompt>\" | {rendered}")
    } else {
        rendered
    }
}

fn effective_selector(state_dir: &Path, explicit: Option<&str>) -> Option<String> {
    if let Some(s) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    let raw = load_config_json(state_dir);
    raw.pointer("/harness/id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| Some("auto".to_string()))
}

#[allow(clippy::too_many_arguments)]
pub fn attach_harness_to_pick(
    pick: &mut PickResult,
    cfg: &Config,
    slots: &[SlotSnapshot],
    state_dir: &Path,
    harness_req: Option<&str>,
    task_hint: Option<&str>,
    prompt_hint: Option<&str>,
    read_only: bool,
) {
    let Some(sel) = effective_selector(state_dir, harness_req) else {
        return;
    };
    let raw_cfg = load_config_json(state_dir);
    let fa = extract_prompt_facets(
        prompt_hint.unwrap_or(""),
        None,
        pick.facet.as_deref().or(task_hint),
    );
    if is_valid_auto_selector(&sel) {
        let intent = parse_auto_intent(Some(&sel), task_hint, prompt_hint, read_only)
            .unwrap_or(AutoHarnessIntent::General);
        let pool = resolve_auto_harness_pool(state_dir, &raw_cfg);
        pick.recommended_harness_install = evaluate_uninstalled_upgrade(
            state_dir,
            &raw_cfg,
            cfg,
            slots,
            &pool.eligible,
            Some(&pick.model),
            intent,
            pick.tier,
            task_hint.or(prompt_hint),
        );
        pick.recommended_bridge_install = evaluate_bridge_upgrade(state_dir, &pool.eligible, &fa);
        if pool.eligible.is_empty() {
            return;
        }
        let eff_ro = read_only || intent == AutoHarnessIntent::Review;
        let ranked = rank_joint_arms_for_facet(
            cfg,
            slots,
            &pool.eligible,
            state_dir,
            intent,
            pick.tier,
            task_hint,
            Some(&fa),
            eff_ro,
            Some(0x5eed_cafe),
        );
        if let Some(chosen) = ranked
            .iter()
            .find(|r| r.model == pick.model)
            .or_else(|| ranked.first())
        {
            pick.harness = Some(chosen.harness.clone());
            pick.harness_mode = Some("auto".to_string());
            pick.bridge_mode = chosen.bridge_mode.map(|m| m.as_str().to_string());
            if let Some(entry) = pool.eligible.iter().find(|e| e.id == chosen.harness) {
                pick.harness_cmd_hint = Some(format_harness_cmd_hint(entry, &pick.model, eff_ro));
            } else {
                pick.harness_cmd_hint = Some(chosen.cmd_hint.clone());
            }
            if pick.cloud_bypass == Some(true) && pick.recommended_cloud_model.is_none() {
                pick.recommended_cloud_model = chosen.recommended_cloud_model.clone();
            }
            if pick.fallback_reason.is_none() {
                pick.fallback_reason = chosen.fallback_reason.clone();
            }
        }
    } else if let Ok(entries) = super::load_harnesses(state_dir) {
        if let Some(entry) = entries.iter().find(|e| e.id == sel) {
            pick.harness = Some(entry.id.clone());
            pick.harness_mode = Some("pinned".to_string());
            pick.harness_cmd_hint = Some(format_harness_cmd_hint(entry, &pick.model, read_only));
            let intent = infer_intent(task_hint, prompt_hint, read_only);
            pick.recommended_harness_install = evaluate_uninstalled_upgrade(
                state_dir,
                &raw_cfg,
                cfg,
                slots,
                std::slice::from_ref(entry),
                Some(&pick.model),
                intent,
                pick.tier,
                task_hint.or(prompt_hint),
            );
            pick.recommended_bridge_install =
                evaluate_bridge_upgrade(state_dir, std::slice::from_ref(entry), &fa);
        }
    }
}

pub fn enrich_plan_steps(
    plan: &mut StrategyPlan,
    cfg: &Config,
    slots: &[SlotSnapshot],
    state_dir: &Path,
    harness_req: Option<&str>,
) {
    let Some(sel) = effective_selector(state_dir, harness_req) else {
        return;
    };
    let raw_cfg = load_config_json(state_dir);
    let plan_fa = extract_prompt_facets(&plan.inferred_task, None, Some(&plan.inferred_task));
    if is_valid_auto_selector(&sel) {
        let pool = resolve_auto_harness_pool(state_dir, &raw_cfg);
        let primary_model = plan.steps.first().map(|s| s.model.as_str());
        let primary_intent = infer_intent(Some(&plan.inferred_task), None, false);
        plan.recommended_harness_install = evaluate_uninstalled_upgrade(
            state_dir,
            &raw_cfg,
            cfg,
            slots,
            &pool.eligible,
            primary_model,
            primary_intent,
            plan.inferred_tier,
            Some(&plan.inferred_task),
        );
        plan.recommended_bridge_install =
            evaluate_bridge_upgrade(state_dir, &pool.eligible, &plan_fa);
        if pool.eligible.is_empty() {
            return;
        }
        for step in &mut plan.steps {
            let ro =
                step.role == "critique" || step.role == "review" || step.role == "render_critic";
            let intent = parse_auto_intent(
                Some(&sel),
                Some(&step.role),
                step.subtask.as_deref().or(Some(&plan.inferred_task)),
                ro,
            )
            .unwrap_or(AutoHarnessIntent::General);
            let scoped_slots: Vec<SlotSnapshot> = slots
                .iter()
                .filter(|s| step.slot.as_deref().is_none_or(|target| s.name == target))
                .cloned()
                .collect();
            let use_slots = if scoped_slots.is_empty() {
                slots
            } else {
                &scoped_slots
            };
            let step_fa = extract_prompt_facets(
                step.subtask.as_deref().unwrap_or(&plan.inferred_task),
                None,
                Some(&plan.inferred_task),
            );
            let ranked = rank_joint_arms_for_facet(
                cfg,
                use_slots,
                &pool.eligible,
                state_dir,
                intent,
                step.tier,
                Some(&plan.inferred_task),
                Some(&step_fa),
                ro,
                Some(0x5eed_cafe),
            );
            if let Some(chosen) = ranked
                .iter()
                .find(|r| r.model == step.model)
                .or_else(|| ranked.first())
            {
                step.harness = Some(chosen.harness.clone());
                step.harness_mode = Some("auto".to_string());
                if let Some(entry) = pool.eligible.iter().find(|e| e.id == chosen.harness) {
                    step.harness_cmd_hint = Some(format_harness_cmd_hint(entry, &step.model, ro));
                } else {
                    step.harness_cmd_hint = Some(chosen.cmd_hint.clone());
                }
            }
        }
    } else if let Ok(entries) = super::load_harnesses(state_dir) {
        if let Some(entry) = entries.iter().find(|e| e.id == sel) {
            for step in &mut plan.steps {
                let ro = step.role == "critique"
                    || step.role == "review"
                    || step.role == "render_critic";
                step.harness = Some(entry.id.clone());
                step.harness_mode = Some("pinned".to_string());
                step.harness_cmd_hint = Some(format_harness_cmd_hint(entry, &step.model, ro));
            }
        }
    }
}

pub fn doctor_harness_and_intel_checks(state_dir: &Path) -> Vec<crate::doctor::Check> {
    use super::intel_sync::{
        read_harness_intel_meta, HARNESS_INTEL_FILE, HARNESS_INTEL_META_FILE, WEEKLY_TTL_SECS,
    };
    use super::prereqs::check_prereqs;
    use super::{detect_binary, find_graveyard_match};
    use crate::doctor::Check;
    use crate::profiles::model_intel::{
        load_verified_model_intel, read_model_intel_meta, MODEL_INTEL_FILE, MODEL_INTEL_META_FILE,
    };

    let mut out = Vec::new();
    let cfg_path = state_dir.join("config.json");
    if cfg_path.is_file() {
        let raw_cfg = load_config_json(state_dir);
        if let Some(hid) = raw_cfg
            .pointer("/harness/id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if is_valid_auto_selector(hid) {
                let pool = resolve_auto_harness_pool(state_dir, &raw_cfg);
                if !pool.sidelined_graveyard.is_empty() {
                    out.push(Check::new(
                        "harness_health",
                        "warn",
                        format!(
                            "auto pool sidelined graveyard-flagged harness(es): {}; active pool: {}",
                            pool.sidelined_graveyard.join(", "),
                            pool.eligible
                                .iter()
                                .map(|e| e.id.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    ));
                } else if pool.eligible.is_empty() {
                    out.push(Check::new(
                        "harness_health",
                        "warn",
                        format!("dynamic '{hid}' configured with 0 wired harnesses; run: locaility harness select <id> --install"),
                    ));
                } else {
                    let ids: Vec<&str> = pool.eligible.iter().map(|e| e.id.as_str()).collect();
                    out.push(Check::new(
                        "harness_health",
                        "ok",
                        format!(
                            "dynamic '{hid}' active across {} wired harness(es): {}",
                            ids.len(),
                            ids.join(", ")
                        ),
                    ));
                }
            } else if let Ok(cat) = load_catalog(state_dir) {
                let mut all_g = cat.graveyard;
                if let Some(hi) = load_verified_harness_intel(state_dir) {
                    all_g.extend(hi.graveyard_updates);
                }
                if let Some(g) = find_graveyard_match(&all_g, hid) {
                    out.push(Check::new(
                        "harness_health",
                        "fail",
                        format!(
                            "active harness '{}' is blocked by graveyard ({}): {} (replace with '{}')",
                            g.id,
                            g.status,
                            g.reason,
                            g.replacement_id.as_deref().unwrap_or("opencode")
                        ),
                    ));
                } else if let Some(entry) = cat.harnesses.iter().find(|e| e.id == hid) {
                    let gw_base = wire::gateway_base_url(&raw_cfg);
                    let prereqs = check_prereqs(Some(&entry.id), &entry.prereqs);
                    if detect_binary(entry).is_none() {
                        out.push(Check::new(
                            "harness_health",
                            "warn",
                            format!("active harness '{hid}' binary not detected; run: locaility harness select {hid} --install"),
                        ));
                    } else if !prereqs.missing.is_empty() {
                        out.push(Check::new(
                            "harness_health",
                            "warn",
                            format!(
                                "active harness '{hid}' missing prerequisites: {}",
                                prereqs.missing.join(", ")
                            ),
                        ));
                    } else if !wire::is_wired(entry, &gw_base) {
                        out.push(Check::new(
                            "harness_health",
                            "warn",
                            format!("active harness '{hid}' is not wired to {gw_base}; run: locaility harness sync-models"),
                        ));
                    } else {
                        out.push(Check::new(
                            "harness_health",
                            "ok",
                            format!(
                                "active harness '{hid}' installed, prerequisites ok, and wired"
                            ),
                        ));
                    }
                } else {
                    out.push(Check::new(
                        "harness_health",
                        "warn",
                        format!("unknown active harness '{hid}' in config.json"),
                    ));
                }
            }
        }
    }

    let h_exists = state_dir.join(HARNESS_INTEL_FILE).exists()
        || state_dir.join(HARNESS_INTEL_META_FILE).exists();
    let m_exists =
        state_dir.join(MODEL_INTEL_FILE).exists() || state_dir.join(MODEL_INTEL_META_FILE).exists();
    if h_exists || m_exists {
        let h_bad = h_exists && load_verified_harness_intel(state_dir).is_none();
        let m_bad = m_exists && load_verified_model_intel(state_dir).is_none();
        if h_bad || m_bad {
            out.push(Check::new(
                "intel_cache",
                "warn",
                "remote intelligence cache failed SHA-256 sidecar verification; run: locaility harness intel sync",
            ));
        } else {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let stale_h = read_harness_intel_meta(state_dir)
                .is_some_and(|m| now.saturating_sub(m.synced_at_epoch) > WEEKLY_TTL_SECS * 2);
            let stale_m = read_model_intel_meta(state_dir)
                .is_some_and(|m| now.saturating_sub(m.synced_at_epoch) > WEEKLY_TTL_SECS * 2);
            if stale_h || stale_m {
                out.push(Check::new(
                    "intel_cache",
                    "warn",
                    "remote intelligence cache is older than 14 days; run: locaility harness intel sync",
                ));
            } else {
                out.push(Check::new(
                    "intel_cache",
                    "ok",
                    "remote harness & model intelligence caches SHA-256 verified",
                ));
            }
        }
    }

    out
}
