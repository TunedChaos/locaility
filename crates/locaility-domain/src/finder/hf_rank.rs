// crates/locaility-domain/src/finder/hf_rank.rs
//! Candidate scoring, ranking, and memory/disk fit classification for `llm-find need`.

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;
use serde_json::Value;

use crate::clock;
use crate::finder::estimate::{estimate, fit, parse_params, FitResult, SlotBudget};
use crate::finder::hf::{
    fetch_details, pick_quant, pick_quant_by_estimate, quant_groups, search_models, term_matches,
    tool_size,
};
use crate::finder::{FindError, GIB, MIN_WEIGHT_BYTES, W_CAP, W_FIT, W_POP, W_REC};
use crate::planner::DEFAULT_CONTEXT;

#[derive(Debug, Clone, Serialize)]
pub struct ScoreParts {
    pub fit: f64,
    pub capability: f64,
    pub recency: f64,
    pub popularity: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CandidateRow {
    pub id: String,
    pub kind: String,
    pub capability: String,
    pub downloads: u64,
    pub likes: u64,
    pub last_modified: String,
    pub size_gib: f64,
    pub size_known: bool,
    pub quant: Option<String>,
    pub quant_label: Option<String>,
    pub params_b: Option<f64>,
    pub active_params_b: Option<f64>,
    pub moe: bool,
    pub library_name: Option<String>,
    pub vram_ok: bool,
    pub too_big: bool,
    pub disk_ok: bool,
    pub est_gib: Option<f64>,
    pub est_method: Option<String>,
    pub fit: FitResult,
    pub cap_score: f64,
    pub score_parts: ScoreParts,
    pub score: f64,
}

pub struct CandidateQuery<'a> {
    pub cap_name: &'a str,
    pub spec: &'a Value,
    pub kind: &'a str,
    pub budget_bytes: u64,
    pub gated: bool,
    pub slots: &'a [SlotBudget],
    pub kv_factor: f64,
    pub ram_free_gib: f64,
    pub disk_free_gib: f64,
    pub disk_margin_gib: f64,
}

pub fn recency_score(date_str: &str, today_days: i64) -> f64 {
    let Some(d) = clock::parse_ymd_days(date_str) else {
        return 0.3;
    };
    let days = (today_days - d).max(0) as f64;
    if days <= 90.0 {
        1.0
    } else {
        (1.0 - (days - 90.0) / 640.0).max(0.0)
    }
}

pub fn popularity_score(downloads: u64, likes: u64) -> f64 {
    let dl = (((downloads as f64) + 1.0).log10() / 6.0).min(1.0);
    let lk = (((likes as f64) + 1.0).log10() / 4.0).min(1.0);
    0.8 * dl + 0.2 * lk
}

fn role_matches(role: Option<&str>, cap: &str) -> bool {
    match role {
        Some(r) if r == cap => true,
        Some("general") => matches!(
            cap,
            "writing" | "reasoning" | "triage" | "long-context" | "text-generation"
        ),
        _ => false,
    }
}

fn cap_score(detail: &Value, spec: &Value, cap_name: &str) -> f64 {
    let mut parts = vec![detail
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()];
    if let Some(tags) = detail.get("tags").and_then(Value::as_array) {
        for t in tags.iter().filter_map(Value::as_str) {
            parts.push(t.to_string());
        }
    }
    let text = parts
        .join(" ")
        .to_ascii_lowercase()
        .replace(['/', '_'], " ");
    let mut words = vec![cap_name.to_ascii_lowercase()];
    if let Some(arr) = spec.get("keywords").and_then(Value::as_array) {
        words.extend(
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_ascii_lowercase),
        );
    }
    if let Some(s) = spec.get("search").and_then(Value::as_str) {
        words.extend(
            s.split('|')
                .filter(|w| !w.is_empty())
                .map(str::to_ascii_lowercase),
        );
    }
    let kw = words.iter().any(|w| term_matches(w, &text));
    let base: f64 = if detail.get("pipeline_tag").and_then(Value::as_str)
        == spec.get("pipeline").and_then(Value::as_str)
    {
        if kw {
            1.0
        } else {
            0.7
        }
    } else {
        0.3
    };
    let facet_boost = crate::facets::resolve_freeform_facet(cap_name)
        .filter(|(fp, _)| fp.as_str() != "general")
        .map(|(target_fp, _)| {
            let harvested = crate::facets::harvest_from_hf_detail(detail);
            let m_facets: Vec<crate::facets::FacetPath> = harvested
                .facets
                .iter()
                .filter_map(|s| crate::facets::FacetPath::parse(s))
                .collect();
            crate::facets::facet_affinity_score(&target_fp, &m_facets)
        })
        .unwrap_or(0.0);
    base.max(0.55 + 0.45 * facet_boost).min(1.0)
}

pub fn fit_flag(row: &CandidateRow) -> &'static str {
    if !row.size_known {
        "size unknown"
    } else if !row.vram_ok {
        "too big for memory"
    } else if !row.disk_ok {
        "not enough disk"
    } else {
        "FITS"
    }
}

pub fn find_candidates(q: &CandidateQuery<'_>) -> Result<Vec<CandidateRow>, FindError> {
    let gguf = q.kind == "gguf";
    let pipe = q.spec.get("pipeline").and_then(Value::as_str).unwrap_or("");
    let searches: Vec<Option<&str>> = match q.spec.get("search").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s.split('|').map(Some).collect(),
        _ => vec![None],
    };
    let mut lists = Vec::new();
    for term in searches {
        for srt in ["downloads", "trendingScore"] {
            lists.push(search_models(pipe, term, gguf, q.gated, srt, 30)?);
        }
    }

    let penalty = 30usize;
    let mut ids = BTreeSet::new();
    let mut maps = Vec::new();
    for lst in &lists {
        let mut m = HashMap::new();
        for (pos, id) in lst {
            ids.insert(id.clone());
            m.insert(id.clone(), *pos);
        }
        maps.push(m);
    }
    let mut scored_ids: Vec<(String, usize)> = ids
        .into_iter()
        .map(|id| {
            let s: usize = maps
                .iter()
                .map(|m| m.get(&id).copied().unwrap_or(penalty))
                .sum();
            (id, s)
        })
        .collect();
    scored_ids.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let today = clock::utc_date_days();
    let mut rows = Vec::new();
    for (mid, _) in scored_ids.into_iter().take(12) {
        let Ok(detail) = fetch_details(&mid) else {
            continue;
        };
        let siblings = detail
            .get("siblings")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let params = parse_params(&mid, &detail);
        let (quant, quant_label, size_bytes, too_big, est, fitres) = if gguf {
            let (groups, has_mm) = quant_groups(siblings);
            if let Some((ql, sz, tb, e, fr)) = pick_quant_by_estimate(
                &groups,
                &params,
                q.slots,
                q.kv_factor,
                q.ram_free_gib,
                DEFAULT_CONTEXT,
            ) {
                let q_disp = if has_mm {
                    format!("{ql} (+mmproj)")
                } else {
                    ql.clone()
                };
                (Some(q_disp), Some(ql), sz, tb, Some(e), fr)
            } else if let Some((ql, sz, tb)) = pick_quant(&groups, q.budget_bytes) {
                let q_disp = if has_mm {
                    format!("{ql} (+mmproj)")
                } else {
                    ql.clone()
                };
                (
                    Some(q_disp),
                    Some(ql),
                    sz,
                    tb,
                    None,
                    FitResult {
                        slot: None,
                        role: None,
                        fits: "unknown".into(),
                    },
                )
            } else {
                continue;
            }
        } else {
            let sz = tool_size(siblings);
            let mut e_opt = None;
            let mut fr = FitResult {
                slot: None,
                role: None,
                fits: "unknown".into(),
            };
            if params.total_b.is_some() || sz >= MIN_WEIGHT_BYTES {
                if let Ok(e) = estimate(params.total_b, 16.0, 2048, params.active_b, 0.0, Some(sz))
                {
                    fr = fit(&e, q.slots, q.ram_free_gib);
                    e_opt = Some(e);
                }
            }
            (None, None, sz, false, e_opt, fr)
        };

        let size_gib = size_bytes as f64 / GIB;
        let size_known =
            size_bytes >= MIN_WEIGHT_BYTES || est.as_ref().is_some_and(|e| e.method == "params");
        let fits = if est.is_some() {
            matches!(fitres.fits.as_str(), "slot" | "sharded" | "offload")
        } else {
            size_bytes <= q.budget_bytes
        };
        let dl = detail.get("downloads").and_then(Value::as_u64).unwrap_or(0);
        let lk = detail.get("likes").and_then(Value::as_u64).unwrap_or(0);
        let lm = detail
            .get("lastModified")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(10)
            .collect::<String>();
        let f_score = match fitres.fits.as_str() {
            "slot" => {
                if role_matches(fitres.role.as_deref(), q.cap_name) {
                    1.0
                } else {
                    0.8
                }
            }
            "sharded" => 0.65,
            "offload" => 0.4,
            _ if !size_known => 0.3,
            _ => 0.0,
        };
        let cs = cap_score(&detail, q.spec, q.cap_name);
        let sp = ScoreParts {
            fit: f_score,
            capability: cs,
            recency: recency_score(&lm, today),
            popularity: popularity_score(dl, lk),
        };
        let total_score =
            ((W_FIT * sp.fit + W_CAP * sp.capability + W_REC * sp.recency + W_POP * sp.popularity)
                * 1000.0)
                .round()
                / 1000.0;
        let est_gib = est.as_ref().map(|e| (e.total_gib * 100.0).round() / 100.0);
        let est_method = est.map(|e| e.method);
        rows.push(CandidateRow {
            id: mid,
            kind: q.kind.to_string(),
            capability: q.cap_name.to_string(),
            downloads: dl,
            likes: lk,
            last_modified: lm,
            size_gib,
            size_known,
            quant,
            quant_label,
            params_b: params.total_b,
            active_params_b: params.active_b,
            moe: params.moe,
            library_name: detail
                .get("library_name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| gguf.then(|| "gguf".to_string())),
            vram_ok: fits,
            too_big: too_big || !fits,
            disk_ok: size_gib + q.disk_margin_gib <= q.disk_free_gib,
            est_gib,
            est_method,
            fit: fitres,
            cap_score: cs,
            score_parts: sp,
            score: total_score,
        });
    }
    rows.sort_by(|a, b| {
        let af = fit_flag(a) == "FITS";
        let bf = fit_flag(b) == "FITS";
        bf.cmp(&af).then_with(|| b.score.total_cmp(&a.score))
    });
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finder::hf::{find_quant_label, load_catalog, resolve};
    use std::collections::BTreeMap;
    use std::path::Path;

    #[test]
    fn extracts_quant_labels_and_picks_within_budget() {
        assert_eq!(
            find_quant_label("Qwen4-35B-UD-IQ4_XS.gguf").as_deref(),
            Some("UD-IQ4_XS")
        );
        assert_eq!(
            find_quant_label("tiny-7B.Q4_K_M.gguf").as_deref(),
            Some("Q4_K_M")
        );
        let mut g = BTreeMap::new();
        g.insert("Q4_K_M".into(), 4_000_000_000);
        g.insert("Q8_0".into(), 8_000_000_000);
        let (q, _, tb) = pick_quant(&g, 5_000_000_000).unwrap();
        assert_eq!(q, "Q4_K_M");
        assert!(!tb);
    }

    #[test]
    fn resolves_capabilities_and_scores() {
        let (caps, _) = load_catalog(Path::new("/nonexistent")).unwrap();
        assert_eq!(resolve(&["coding".into()], &caps).unwrap(), vec!["code"]);
        assert!(popularity_score(1_000_000, 10_000) > 0.99);
        assert!(recency_score("1999-01-01", 20_000) < 0.01);
    }
}
