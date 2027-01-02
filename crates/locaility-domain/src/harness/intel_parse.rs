// crates/locaility-domain/src/harness/intel_parse.rs
//! Upstream `RyanAlberts/best-of-Agent-Harnesses` JSON parser for
//! `harnesses.json`, `changes.json`, and `curation-queue.json`.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::intel_sync::{
    HarnessIntelBundle, HarnessUpgradeNotice, UnvettedQueueItem, DEFAULT_HARNESS_INTEL_URL,
    UPSTREAM_HARNESS_ATTR,
};
use super::{load_catalog, GraveyardEntry, HarnessesCatalog};

fn sanitize_prose(raw: &str) -> String {
    raw.replace(['\u{2014}', '\u{2013}'], " - ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn resolve_catalog_or_graveyard_id(
    catalog: &HarnessesCatalog,
    raw_id: Option<&str>,
    gh: Option<&str>,
) -> Option<String> {
    if let Some(rid) = raw_id.filter(|s| !s.is_empty()) {
        if let Some(h) = catalog
            .harnesses
            .iter()
            .find(|h| h.id.eq_ignore_ascii_case(rid))
        {
            return Some(h.id.clone());
        }
        if let Some(g) = catalog.graveyard.iter().find(|g| g.matches_query(rid)) {
            return Some(g.id.clone());
        }
    }
    if let Some(g_repo) = gh.filter(|s| !s.is_empty()) {
        if let Some(h) = catalog.harnesses.iter().find(|h| {
            h.source_repo
                .as_deref()
                .is_some_and(|sr| sr.eq_ignore_ascii_case(g_repo))
        }) {
            return Some(h.id.clone());
        }
        if let Some(g) = catalog.graveyard.iter().find(|g| {
            g.github_id
                .as_deref()
                .is_some_and(|gr| gr.eq_ignore_ascii_case(g_repo))
                || g.matches_query(g_repo)
        }) {
            return Some(g.id.clone());
        }
    }
    raw_id
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase().replace(' ', "-"))
        .or_else(|| {
            gh.and_then(|g| g.split('/').next_back())
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
        })
}

fn compute_rubric_composite_score(item: &Value) -> Option<f64> {
    if let Some(explicit) = item
        .get("score")
        .or_else(|| item.get("rating"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        let norm = if explicit <= 1.0 {
            explicit * 100.0
        } else {
            explicit
        };
        return Some(norm.clamp(0.0, 100.0));
    }

    let autonomy = item
        .get("autonomy_rank")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 4.0);
    let recovery = item
        .get("recovery_rank")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 3.0);
    let dd = item.get("deep_dive");
    let has_rubric = autonomy > 0.0 || recovery > 0.0 || dd.is_some_and(Value::is_object);
    if !has_rubric {
        return None;
    }

    let rank_at = |ptr: &str| -> f64 {
        item.pointer(ptr)
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 3.0)
    };
    let sandboxing = rank_at("/deep_dive/tooling_sandboxing/rank");
    let context_mem = rank_at("/deep_dive/context_memory/rank");
    let hooks = rank_at("/deep_dive/lifecycle_hooks/rank");
    let prompt_opt = rank_at("/deep_dive/prompt_optimization/rank");
    let oss_bonus = if item
        .get("license_signal")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("open-source"))
    {
        2.0
    } else {
        0.0
    };
    let mcp_bonus = if item
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|t| t.eq_ignore_ascii_case("mcp"))
        }) {
        1.0
    } else {
        0.0
    };

    let earned =
        autonomy + recovery + sandboxing + context_mem + hooks + prompt_opt + oss_bonus + mcp_bonus;
    Some(((45.0 + (earned / 22.0) * 50.0) * 10.0).round() / 10.0)
}

fn parse_recent_changes(changes_json: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(doc) = changes_json else {
        return out;
    };
    if let Some(ch_arr) = doc
        .get("changes")
        .and_then(Value::as_array)
        .or_else(|| doc.as_array())
    {
        for ch in ch_arr.iter().take(20) {
            if let Some(s) = ch
                .get("summary")
                .or_else(|| ch.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push(sanitize_prose(s));
            }
        }
    }
    if let Some(latest_week) = doc
        .get("weeks")
        .and_then(Value::as_array)
        .and_then(|w| w.first())
    {
        let date = latest_week
            .get("date")
            .and_then(Value::as_str)
            .unwrap_or("recent");
        if let Some(added) = latest_week.get("added").and_then(Value::as_array) {
            for a in added.iter().take(5) {
                if let Some(name) = a
                    .get("name")
                    .or_else(|| a.get("github_id"))
                    .and_then(Value::as_str)
                {
                    out.push(sanitize_prose(&format!("{date}: added {name}")));
                }
            }
        }
        if let Some(arch) = latest_week.get("archived").and_then(Value::as_array) {
            for a in arch.iter().take(5) {
                if let Some(name) = a
                    .get("name")
                    .or_else(|| a.get("github_id"))
                    .and_then(Value::as_str)
                {
                    out.push(sanitize_prose(&format!("{date}: archived {name}")));
                }
            }
        }
        if let Some(gainers) = latest_week.get("gainers").and_then(Value::as_array) {
            for g in gainers.iter().take(5) {
                let name = g
                    .get("name")
                    .or_else(|| g.get("github_id"))
                    .and_then(Value::as_str);
                let delta = g.get("delta").and_then(Value::as_i64);
                if let (Some(n), Some(d)) = (name, delta) {
                    out.push(sanitize_prose(&format!("{date}: {n} (+{d} stars)")));
                }
            }
        }
    }
    out.truncate(20);
    out
}

pub fn build_harness_intel_from_upstream(
    harnesses_json: &Value,
    changes_json: Option<&Value>,
    curation_queue_json: Option<&Value>,
    state_dir: &Path,
    installed_ids: &[String],
    now_epoch: u64,
) -> HarnessIntelBundle {
    let catalog = load_catalog(state_dir).unwrap_or_default();
    let mut remote_scores = BTreeMap::new();
    let mut graveyard_updates: Vec<GraveyardEntry> = Vec::new();

    if let Some(g_arr) = harnesses_json.get("graveyard").and_then(Value::as_array) {
        for g in g_arr {
            let gh = g.get("github_id").and_then(Value::as_str).map(str::trim);
            let raw_id = g
                .get("id")
                .or_else(|| g.get("slug"))
                .or_else(|| g.get("name"))
                .and_then(Value::as_str)
                .map(str::trim);
            if let Some(hid) = resolve_catalog_or_graveyard_id(&catalog, raw_id, gh) {
                let reason = sanitize_prose(
                    g.get("reason")
                        .or_else(|| g.get("flag_reason"))
                        .and_then(Value::as_str)
                        .unwrap_or("Excluded in upstream harness graveyard"),
                );
                let status = if reason.to_ascii_lowercase().contains("archiv") {
                    "archived_upstream"
                } else {
                    "integrity_flagged"
                };
                if !graveyard_updates.iter().any(|x| x.id == hid) {
                    graveyard_updates.push(GraveyardEntry {
                        id: hid,
                        aliases: Vec::new(),
                        github_id: gh.map(str::to_string),
                        status: status.to_string(),
                        reason,
                        replacement_id: Some("opencode".to_string()),
                    });
                }
            }
        }
    }

    if let Some(arr) = harnesses_json
        .get("projects")
        .or_else(|| harnesses_json.get("harnesses"))
        .and_then(Value::as_array)
        .or_else(|| harnesses_json.as_array())
    {
        for item in arr {
            let gh = item
                .get("github_id")
                .or_else(|| item.get("repo"))
                .and_then(Value::as_str)
                .map(str::trim);
            let raw_id = item
                .get("id")
                .or_else(|| item.get("slug"))
                .and_then(Value::as_str)
                .map(str::trim);
            let resolved_id = resolve_catalog_or_graveyard_id(&catalog, raw_id, gh);
            let is_archived = item.get("archived").is_some_and(|v| match v {
                Value::Bool(b) => *b,
                Value::String(s) => !s.trim().is_empty(),
                _ => false,
            });
            let flagged = item
                .get("flagged")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || is_archived
                || item.get("status").and_then(Value::as_str).is_some_and(|s| {
                    matches!(
                        s,
                        "flagged" | "integrity_flagged" | "archived" | "archived_upstream"
                    )
                });
            if flagged {
                if let Some(ref hid) = resolved_id {
                    let status = if is_archived {
                        "archived_upstream"
                    } else {
                        "integrity_flagged"
                    };
                    let reason = sanitize_prose(
                        item.get("flag_reason")
                            .or_else(|| item.get("reason"))
                            .and_then(Value::as_str)
                            .unwrap_or("Flagged or archived in upstream harness intelligence feed"),
                    );
                    if !graveyard_updates.iter().any(|x| x.id == *hid) {
                        graveyard_updates.push(GraveyardEntry {
                            id: hid.clone(),
                            aliases: Vec::new(),
                            github_id: gh.map(str::to_string),
                            status: status.to_string(),
                            reason,
                            replacement_id: Some("opencode".to_string()),
                        });
                    }
                }
                continue;
            }
            if let (Some(hid), Some(sc)) = (resolved_id, compute_rubric_composite_score(item)) {
                remote_scores.insert(hid, sc);
            }
        }
    }

    let recent_changes = parse_recent_changes(changes_json);

    let mut curation_queue = Vec::new();
    if let Some(q_arr) = curation_queue_json.and_then(|q| {
        q.get("candidates")
            .or_else(|| q.get("items"))
            .or_else(|| q.get("queue"))
            .and_then(Value::as_array)
            .or_else(|| q.as_array())
    }) {
        for q in q_arr.iter().take(50) {
            if let Some(id) = q
                .get("id")
                .or_else(|| q.get("github_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                curation_queue.push(UnvettedQueueItem {
                    id: id.to_string(),
                    github_id: q
                        .get("github_id")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    unvetted: true,
                });
            }
        }
    }

    let mut all_graveyard = catalog.graveyard.clone();
    all_graveyard.extend(graveyard_updates.clone());

    let newly_graveyard_installed: Vec<String> = installed_ids
        .iter()
        .filter(|id| all_graveyard.iter().any(|g| g.matches_query(id)))
        .cloned()
        .collect();

    let best_installed_score = installed_ids
        .iter()
        .filter(|id| !newly_graveyard_installed.contains(id))
        .filter_map(|id| remote_scores.get(id).copied())
        .fold(0.0_f64, f64::max);

    let top_uninstalled_upgrade = catalog
        .harnesses
        .iter()
        .filter(|h| {
            !installed_ids.contains(&h.id)
                && !all_graveyard.iter().any(|g| g.matches_query(&h.id))
                && h.install_cmd.is_some()
        })
        .filter_map(|h| {
            let sc = remote_scores.get(&h.id).copied()?;
            (sc >= best_installed_score + 5.0).then_some((sc, h))
        })
        .max_by(|(a, _), (b, _)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(score, h)| HarnessUpgradeNotice {
            id: h.id.clone(),
            name: h.display_name().to_string(),
            score,
            fit: h.fit.clone(),
            preview_cmd: format!("locaility harness select {} --dry-run", h.id),
        });

    HarnessIntelBundle {
        schema_version: 1,
        fetched_at_epoch: now_epoch,
        attribution: UPSTREAM_HARNESS_ATTR.to_string(),
        source_url: DEFAULT_HARNESS_INTEL_URL.to_string(),
        snapshot_ref: None,
        remote_scores,
        graveyard_updates,
        recent_changes,
        curation_queue,
        newly_graveyard_installed,
        top_uninstalled_upgrade,
    }
}
