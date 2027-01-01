// gateway/src/control/system_harness.rs
//! Enriched harness catalog, dynamic `auto` pool, prerequisite inspection,
//! zero-sudo headless installer guard, selection advisor, portability audit,
//! and weekly remote intelligence handlers for `/admin/control/system`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

#[path = "system_harness_pty.rs"]
mod pty_actions;

use crate::cli_kit;
use crate::config::Config;
use crate::control::staged::backup_and_write_config;
use crate::harness::auto_select::{resolve_auto_harness_pool_with_detected, AutoHarnessIntent};
use crate::harness::intel_sync::{
    load_verified_harness_intel, read_harness_intel_meta, sync_weekly_intel_live,
};
use crate::harness::portability::audit_project_portability;
use crate::harness::prereqs::{
    check_prereqs, current_home_dir, current_path_dirs, execute_headless_zero_sudo,
    plan_prereqs_with_env, run_cmd_with_augmented_path, HostPlatform,
};
use crate::harness::pty_session::global_session_manager;
use crate::harness::recommend::{
    compare_harnesses, recommend_harness, walk_away_score, RecommendReq,
};
use crate::harness::upgrade_advisor::evaluate_uninstalled_upgrade_with_detected;
use crate::harness::{
    detect_all, find_graveyard_match, is_valid_auto_selector, load_catalog,
    load_harness_config_block, load_harnesses, wire, AutonomyTier,
};
use crate::profiles::model_intel::{load_verified_model_intel, read_model_intel_meta};
use crate::secrets_store::{detect_backends, list_vault_entries};
use crate::selector::Tier;

fn str_field(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn str_list(args: &Value, key: &str) -> Option<Vec<String>> {
    let arr = args.get(key)?.as_array()?;
    Some(
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

pub fn build_harnesses_snapshot(state_dir: &Path, cfg: &Value) -> Value {
    let detected = detect_all(state_dir);
    let catalog = load_catalog(state_dir).unwrap_or_default();
    let h_block = load_harness_config_block(cfg);
    let gw_base = wire::gateway_base_url(cfg);
    let installed_ids: Vec<String> = detected
        .iter()
        .filter(|d| d.installed)
        .map(|d| d.id.clone())
        .collect();
    let pool = resolve_auto_harness_pool_with_detected(state_dir, cfg, Some(&installed_ids));

    let h_meta = read_harness_intel_meta(state_dir);
    let m_meta = read_model_intel_meta(state_dir);
    let h_intel = load_verified_harness_intel(state_dir);
    let m_intel = load_verified_model_intel(state_dir);

    let mut all_graveyard = catalog.graveyard.clone();
    if let Some(ref hi) = h_intel {
        for g in &hi.graveyard_updates {
            if !all_graveyard.iter().any(|x| x.id == g.id) {
                all_graveyard.push(g.clone());
            }
        }
    }

    let pool_ids: Vec<String> = pool.eligible.iter().map(|e| e.id.clone()).collect();
    let detected_json: Vec<Value> = detected
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "installed": d.installed,
                "binary": d.binary.as_ref().map(|b| b.display().to_string()),
            })
        })
        .collect();

    let path_dirs = current_path_dirs();
    let home_dir = current_home_dir();
    let platform = HostPlatform::detect_with_env(&path_dirs, home_dir.as_deref());

    let catalog_json: Vec<Value> = catalog
        .harnesses
        .iter()
        .map(|e| {
            let det = detected.iter().find(|d| d.id == e.id);
            let installed = det.is_some_and(|d| d.installed);
            let wired = wire::is_wired(e, &gw_base);
            let excluded = h_block
                .exclude
                .iter()
                .any(|ex| ex.eq_ignore_ascii_case(&e.id));
            let prereq_rep = plan_prereqs_with_env(
                Some(&e.id),
                &e.prereqs,
                &platform,
                &path_dirs,
                home_dir.as_deref(),
            );
            let cmd_sudo = e
                .effective_install_cmd()
                .is_some_and(|c| c.contains("sudo "));
            let third_party_score = h_intel
                .as_ref()
                .and_then(|hi| hi.remote_scores.get(&e.id).copied());
            let req_consent = crate::licensing::consent::harness_requires_explicit_consent(e);
            let consent_ok = !req_consent
                || e.licensing.as_ref().is_some_and(|l| {
                    crate::licensing::has_consent(
                        state_dir,
                        crate::licensing::ConsentSubjectKind::Harness,
                        &e.id,
                        &l.spdx_id,
                    )
                });
            json!({
                "id": e.id,
                "name": e.display_name(),
                "tier": e.tier,
                "protocol": e.protocol,
                "installed": installed,
                "binary": det.and_then(|d| d.binary.as_ref().map(|b| b.display().to_string())),
                "wired": wired,
                "in_auto_pool": pool_ids.iter().any(|p| p == &e.id),
                "excluded": excluded,
                "prereqs": e.prereqs,
                "missing_prereqs": prereq_rep.missing,
                "any_requires_sudo": prereq_rep.any_requires_sudo || cmd_sudo,
                "install_cmd": e.effective_install_cmd(),
                "fit": e.fit,
                "footprint": e.footprint,
                "walk_away_score": walk_away_score(e),
                "third_party_score": third_party_score,
                "edit_format": e.pairing_hints.edit_format,
                "capabilities": e.capabilities,
                "rubric": e.rubric,
                "licensing": e.licensing,
                "requires_explicit_consent": req_consent,
                "consent_recorded": consent_ok,
            })
        })
        .collect();

    let active_raw = cfg.pointer("/harness/id").cloned().unwrap_or(Value::Null);
    let mode = if h_block.is_auto() { "auto" } else { "pinned" };
    let parsed_cfg = Config::from_value(cfg).unwrap_or_default();
    let recommended_install = evaluate_uninstalled_upgrade_with_detected(
        state_dir,
        cfg,
        &parsed_cfg,
        &[],
        &pool.eligible,
        parsed_cfg.default_model.as_deref(),
        AutoHarnessIntent::General,
        Tier::Medium,
        None,
        Some(&installed_ids),
    );

    json!({
        "active": active_raw,
        "mode": mode,
        "exclude": h_block.exclude,
        "dismissed_recommendations": h_block.dismissed_recommendations,
        "recommended_install": recommended_install,
        "active_pty_sessions": global_session_manager().list_active(),
        "secrets": {
            "backends": detect_backends(state_dir),
            "items": list_vault_entries(state_dir),
        },
        "auto_sync_installed": h_block.auto_sync_installed,
        "auto_pool": pool_ids,
        "sidelined_graveyard": pool.sidelined_graveyard,
        "excluded_by_user": pool.excluded_by_user,
        "skipped_unwired": pool.skipped_unwired,
        "detected": detected_json,
        "catalog": catalog_json,
        "graveyard": all_graveyard,
        "intel": {
            "harness_meta": h_meta,
            "model_meta": m_meta,
            "newly_graveyard_installed": h_intel.as_ref().map(|b| &b.newly_graveyard_installed),
            "top_uninstalled_upgrade": h_intel
                .as_ref()
                .and_then(|b| b.top_uninstalled_upgrade.as_ref())
                .filter(|u| {
                    !h_block
                        .dismissed_recommendations
                        .iter()
                        .any(|d| d.eq_ignore_ascii_case(&u.id))
                        && !detected.iter().any(|d| d.id == u.id && d.installed)
                }),
            "top_model_challenger": m_intel.as_ref().and_then(|b| b.top_model_challenger.as_ref()),
            "recent_changes": h_intel.as_ref().map(|b| &b.recent_changes),
            "attribution": h_intel.as_ref().map(|b| &b.attribution),
        }
    })
}

fn check_not_graveyard(state_dir: &Path, id: &str) -> Result<(), String> {
    let cat = load_catalog(state_dir)?;
    let mut all_g = cat.graveyard;
    if let Some(hi) = load_verified_harness_intel(state_dir) {
        all_g.extend(hi.graveyard_updates);
    }
    if let Some(g) = find_graveyard_match(&all_g, id) {
        return Err(format!(
            "'{}' is blocked by the harness graveyard ({}): {} (replacement: {})",
            g.id,
            g.status,
            g.reason,
            g.replacement_id.as_deref().unwrap_or("opencode")
        ));
    }
    Ok(())
}

fn exec_harness_select_or_sync(
    cfg_path: &Path,
    state_dir: &Path,
    req: &Value,
    dry_run: bool,
    save_selection: bool,
) -> Result<(Value, bool), String> {
    let cfg = cli_kit::load_config_json(state_dir);
    let existing = load_harness_config_block(&cfg);
    let hid = str_field(req, "harness").unwrap_or_else(|| existing.id.clone());
    let exclude_opt = str_list(req, "exclude");

    if is_valid_auto_selector(&hid) {
        let exclude = exclude_opt.unwrap_or(existing.exclude);
        let mut next = cfg.clone();
        let mut h_obj = json!({
            "id": hid,
            "exclude": exclude,
            "auto_sync_installed": true,
        });
        if !existing.dismissed_recommendations.is_empty() {
            h_obj["dismissed_recommendations"] = json!(existing.dismissed_recommendations);
        }
        if !existing.custom.is_empty() {
            h_obj["custom"] = serde_json::to_value(&existing.custom).unwrap_or_else(|_| json!([]));
        }
        if let Some(obj) = next.as_object_mut() {
            obj.insert("harness".into(), h_obj);
        }
        let synced = wire::sync_installed_harnesses(state_dir, &next, dry_run)?;
        let mut wrote_cfg = false;
        if save_selection && !dry_run {
            let _ = crate::setup::mark_status(&mut next, "harness", "configured");
            backup_and_write_config(cfg_path, state_dir, next)?;
            wrote_cfg = true;
        }
        let sync_rows: Vec<Value> = synced
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "action": r.action,
                    "path": r.path.display().to_string(),
                })
            })
            .collect();
        return Ok((
            json!({
                "dry_run": dry_run,
                "harness": hid,
                "mode": "auto",
                "synced": sync_rows,
                "saved": wrote_cfg,
            }),
            wrote_cfg,
        ));
    }

    check_not_graveyard(state_dir, &hid)?;
    let entries = load_harnesses(state_dir)?;
    let entry = entries
        .iter()
        .find(|e| e.id == hid)
        .ok_or_else(|| format!("unknown harness '{hid}'"))?;
    let accept_lic = req
        .get("accept_license")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !dry_run {
        crate::licensing::ensure_harness_consent(
            state_dir,
            entry,
            accept_lic,
            crate::licensing::ConsentMethod::ApiConfirmation,
            false,
        )
        .map_err(|e| e.message)?;
    }

    let res = wire::sync_harness_config(entry, &cfg, dry_run)?;
    let mut out = json!({
        "dry_run": dry_run,
        "harness": entry.id,
        "mode": "pinned",
        "action": res.action,
        "path": res.path.display().to_string(),
        "backup": res.backup.map(|b| b.display().to_string()),
    });
    let mut wrote_cfg = false;
    if save_selection && !dry_run {
        let mut next = cfg;
        let exclude = exclude_opt.unwrap_or(existing.exclude);
        let mut h_obj = json!({
            "id": entry.id,
            "config_path": entry.config_path,
            "exclude": exclude,
            "auto_sync_installed": existing.auto_sync_installed,
        });
        if !existing.custom.is_empty() {
            h_obj["custom"] = serde_json::to_value(&existing.custom).unwrap_or_else(|_| json!([]));
        }
        if !existing.dismissed_recommendations.is_empty() {
            h_obj["dismissed_recommendations"] = json!(existing.dismissed_recommendations);
        }
        if let Some(obj) = next.as_object_mut() {
            obj.insert("harness".into(), h_obj);
        }
        let _ = crate::setup::mark_status(&mut next, "harness", "configured");
        backup_and_write_config(cfg_path, state_dir, next)?;
        wrote_cfg = true;
        out["saved"] = json!(true);
    }
    Ok((out, wrote_cfg))
}

fn exec_harness_install(
    cfg_path: &Path,
    state_dir: &Path,
    req: &Value,
    dry_run: bool,
) -> Result<(Value, bool), String> {
    let hid = str_field(req, "harness").ok_or_else(|| "'harness' field is required".to_string())?;
    check_not_graveyard(state_dir, &hid)?;
    let entries = load_harnesses(state_dir)?;
    let entry = entries
        .iter()
        .find(|e| e.id == hid)
        .ok_or_else(|| format!("unknown harness '{hid}'"))?;

    let prereq_rep = check_prereqs(Some(&entry.id), &entry.prereqs);
    let install_cmd = entry
        .effective_install_cmd()
        .ok_or_else(|| format!("'{}' has no automated install command", entry.id))?;
    let cmd_needs_sudo = install_cmd.contains("sudo ");
    let fallback_cmd = format!(
        "locaility harness select {} --install-prereqs --install",
        entry.id
    );

    let req_consent = crate::licensing::consent::harness_requires_explicit_consent(entry);
    let consent_ok = !req_consent
        || entry.licensing.as_ref().is_some_and(|l| {
            crate::licensing::has_consent(
                state_dir,
                crate::licensing::ConsentSubjectKind::Harness,
                &entry.id,
                &l.spdx_id,
            )
        });

    if prereq_rep.any_requires_sudo || cmd_needs_sudo {
        return Ok((
            json!({
                "ok": false,
                "harness": entry.id,
                "requires_sudo": true,
                "missing_prereqs": prereq_rep.missing,
                "prereq_steps": prereq_rep.steps,
                "install_cmd": install_cmd,
                "cli_fallback_cmd": fallback_cmd,
                "licensing": entry.licensing,
                "requires_explicit_consent": req_consent,
                "consent_recorded": consent_ok,
            }),
            false,
        ));
    }

    if dry_run {
        return Ok((
            json!({
                "ok": true,
                "dry_run": true,
                "harness": entry.id,
                "requires_sudo": false,
                "missing_prereqs": prereq_rep.missing,
                "prereq_steps": prereq_rep.steps,
                "install_cmd": install_cmd,
                "licensing": entry.licensing,
                "requires_explicit_consent": req_consent,
                "consent_recorded": consent_ok,
            }),
            false,
        ));
    }

    let accept_lic = req
        .get("accept_license")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    crate::licensing::ensure_harness_consent(
        state_dir,
        entry,
        accept_lic,
        crate::licensing::ConsentMethod::ApiConfirmation,
        false,
    )
    .map_err(|e| format!("{}: {}", e.code, e.message))?;

    let allow_prereqs = req
        .get("install_prereqs")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !prereq_rep.missing.is_empty() {
        if !allow_prereqs {
            return Err(format!(
                "missing prerequisite(s) [{}] for '{}'; confirm stage 1 with install_prereqs: true first",
                prereq_rep.missing.join(", "),
                entry.id
            ));
        }
        execute_headless_zero_sudo(&prereq_rep, false)?;
    }

    run_cmd_with_augmented_path(install_cmd)
        .map_err(|e| format!("harness install command failed: {e}"))?;

    let cfg = cli_kit::load_config_json(state_dir);
    let sync_res = wire::sync_harness_config(entry, &cfg, false)?;
    let keep_auto = req
        .get("keep_auto")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| load_harness_config_block(&cfg).is_auto());
    let mut wrote_cfg = false;
    if !keep_auto {
        let mut next = cfg;
        let existing = load_harness_config_block(&next);
        if let Some(obj) = next.as_object_mut() {
            obj.insert(
                "harness".into(),
                json!({
                    "id": entry.id,
                    "config_path": entry.config_path,
                    "exclude": existing.exclude,
                    "auto_sync_installed": existing.auto_sync_installed,
                }),
            );
        }
        let _ = crate::setup::mark_status(&mut next, "harness", "configured");
        backup_and_write_config(cfg_path, state_dir, next)?;
        wrote_cfg = true;
    }

    Ok((
        json!({
            "ok": true,
            "dry_run": false,
            "harness": entry.id,
            "requires_sudo": false,
            "wire_action": sync_res.action,
            "config_path": sync_res.path.display().to_string(),
        }),
        wrote_cfg,
    ))
}

pub fn handle_system_harness_post(
    action: &str,
    req: &Value,
    cfg_path: &Path,
    state_dir: &Path,
    dry_run: bool,
) -> Option<Result<(Value, bool), String>> {
    if let Some(res) = pty_actions::handle_pty_and_secrets_post(action, req, state_dir, dry_run) {
        return Some(res);
    }
    match action {
        "harness_select" => Some(exec_harness_select_or_sync(
            cfg_path, state_dir, req, dry_run, true,
        )),
        "harness_sync_models" => Some(exec_harness_select_or_sync(
            cfg_path, state_dir, req, dry_run, false,
        )),
        "harness_recommend" => {
            let cfg = cli_kit::load_config_json(state_dir);
            let mut r = RecommendReq {
                need: str_field(req, "need"),
                model_hint: str_field(req, "model_hint"),
                open_source_only: req
                    .get("open_source_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                require_full_hooks: req
                    .get("require_full_hooks")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                ..RecommendReq::default()
            };
            if req.get("low_ram").and_then(Value::as_bool) == Some(true) {
                r.profile_hint = Some("cpu".to_string());
                r.max_vram_gib = Some(0.0);
            }
            if let Some(aut) = str_field(req, "min_autonomy") {
                r.min_autonomy = match aut.to_ascii_lowercase().as_str() {
                    "headless" | "unattended" => Some(AutonomyTier::Headless),
                    "bounded" => Some(AutonomyTier::Bounded),
                    "checkpoint" | "checkpoint_gated" => Some(AutonomyTier::CheckpointGated),
                    "step" | "step_gated" => Some(AutonomyTier::StepGated),
                    _ => None,
                };
            }
            let rep = recommend_harness(state_dir, &cfg, &r);
            Some(
                serde_json::to_value(&rep)
                    .map(|v| (v, false))
                    .map_err(|e| format!("serialize recommend report: {e}")),
            )
        }
        "harness_compare" => {
            let Some(ids) = str_list(req, "harnesses").filter(|v| v.len() >= 2) else {
                return Some(Err(
                    "'harnesses' array with at least 2 IDs is required".to_string()
                ));
            };
            let rep = compare_harnesses(state_dir, &ids, str_field(req, "model_hint").as_deref());
            Some(
                serde_json::to_value(&rep)
                    .map(|v| (v, false))
                    .map_err(|e| format!("serialize compare report: {e}")),
            )
        }
        "harness_prereqs" => {
            let res = if let Some(hid) = str_field(req, "harness") {
                load_harnesses(state_dir).and_then(|entries| {
                    let e = entries
                        .iter()
                        .find(|x| x.id == hid)
                        .ok_or_else(|| format!("unknown harness '{hid}'"))?;
                    Ok(check_prereqs(Some(&e.id), &e.prereqs))
                })
            } else {
                Ok(check_prereqs(
                    None,
                    &[
                        "curl".into(),
                        "git".into(),
                        "uv".into(),
                        "node".into(),
                        "python3".into(),
                        "pipx".into(),
                        "go".into(),
                        "cargo".into(),
                        "docker".into(),
                    ],
                ))
            };
            Some(res.and_then(|rep| {
                serde_json::to_value(&rep)
                    .map(|v| (v, false))
                    .map_err(|e| format!("serialize prereq report: {e}"))
            }))
        }
        "harness_install" => Some(exec_harness_install(cfg_path, state_dir, req, dry_run)),
        "harness_audit" => {
            let proj = str_field(req, "project")
                .map(PathBuf::from)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            let init_bridges = req
                .get("init_bridges")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(
                audit_project_portability(state_dir, &proj, init_bridges, dry_run).and_then(
                    |rep| {
                        serde_json::to_value(&rep)
                            .map(|v| (v, false))
                            .map_err(|e| format!("serialize audit report: {e}"))
                    },
                ),
            )
        }
        "harness_intel_status" => {
            let cfg = cli_kit::load_config_json(state_dir);
            let snap = build_harnesses_snapshot(state_dir, &cfg);
            Some(Ok((snap["intel"].clone(), false)))
        }
        "harness_intel_sync" => {
            let allow_unattested = req
                .get("allow_unattested")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(
                sync_weekly_intel_live(state_dir, true, dry_run, allow_unattested).and_then(
                    |out| {
                        serde_json::to_value(&out)
                            .map(|v| (v, false))
                            .map_err(|e| format!("serialize sync outcome: {e}"))
                    },
                ),
            )
        }
        _ => None,
    }
}
