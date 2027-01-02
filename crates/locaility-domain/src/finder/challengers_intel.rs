// crates/locaility-domain/src/finder/challengers_intel.rs
//! Offline-first enrichment of `llm-find challengers` from verified cached
//! `<state_dir>/model_intel.json` entries (HF sizing + remote quality indices).

use std::path::Path;

use crate::profiles::model_intel::load_verified_model_intel;

pub fn lookup_cached_quality_score(
    state_dir: &Path,
    model_or_repo: &str,
    role: &str,
) -> Option<f64> {
    let bundle = load_verified_model_intel(state_dir)?;
    let key = model_or_repo.trim().to_ascii_lowercase();
    let entry = bundle.models.values().find(|m| {
        !m.retracted
            && (m.canonical_id == key
                || m.openrouter_id
                    .as_deref()
                    .is_some_and(|o| o.eq_ignore_ascii_case(&key))
                || m.hf_repo_id
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(&key)))
    })?;
    match role {
        "code" => entry.quality_coding.or(entry.quality_intelligence),
        "reasoning" => entry.quality_reasoning.or(entry.quality_intelligence),
        _ => entry.quality_intelligence.or(entry.quality_coding),
    }
}
