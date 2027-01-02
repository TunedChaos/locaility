// crates/locaility-core/src/licensing/intersect.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hugging Face license token normalization, lineage inference, validation, and
//! most-restrictive multi-source license intersection.

use std::collections::BTreeSet;

use super::{
    canonical_license_meta, CanonicalLicenseMeta, CommercialUsePosture, ModelLicensing,
    RedistributionPosture, ResolvedModelLicense, ALLOWED_LICENSE_IDS, INFORMATIONAL_DISCLAIMER,
};

pub fn normalize_hf_license_token(raw: &str) -> Option<&'static str> {
    let t = raw
        .trim()
        .trim_start_matches("license:")
        .trim()
        .to_ascii_lowercase();
    if t.is_empty() {
        return None;
    }
    match t.as_str() {
        "apache-2.0" | "apache2" | "apache 2.0" => Some("apache-2.0"),
        "mit" => Some("mit"),
        "bsd-2-clause" => Some("bsd-2-clause"),
        "bsd-3-clause" | "bsd" => Some("bsd-3-clause"),
        "cc0-1.0" | "cc0" | "public-domain" => Some("cc0-1.0"),
        "unlicense" => Some("unlicense"),
        "zlib" => Some("zlib"),
        "cc-by-4.0" => Some("cc-by-4.0"),
        "cc-by-sa-4.0" => Some("cc-by-sa-4.0"),
        "cc-by-nc-4.0" | "cc-by-nc" => Some("cc-by-nc-4.0"),
        "cc-by-nc-sa-4.0" => Some("cc-by-nc-sa-4.0"),
        "llama3" | "llama-3" | "meta-llama-3" => Some("llama3"),
        "llama3.1" | "llama-3.1" => Some("llama3.1"),
        "llama3.2" | "llama-3.2" => Some("llama3.2"),
        "llama3.3" | "llama-3.3" => Some("llama3.3"),
        "llama4" | "llama-4" => Some("llama4"),
        "gemma" => Some("gemma"),
        "tongyi-qianwen" | "tongyi-qianwen-research" => Some("tongyi-qianwen"),
        "deepseek" => Some("deepseek"),
        "mistral-research" | "mrl" | "other-mrl" => Some("mistral-research"),
        "nvidia-open-model" | "nvidia" => Some("nvidia-open-model"),
        "msr" | "microsoft-research" => Some("msr"),
        "falcon" | "falcon-tii" | "falcon-llm-license" => Some("falcon-tii"),
        "openrail"
        | "openrail++"
        | "creativeml-openrail-m"
        | "bigscience-openrail-m"
        | "rail-m" => Some("rail-m"),
        "rail-nc" => Some("rail-nc"),
        "other" | "custom" | "unknown" | "proprietary" => Some("custom-review"),
        _ => None,
    }
}

/// Infer upstream base-model family license when a quantized GGUF repository or
/// `base_model:*` tag reveals a well-known restricted upstream model lineage.
pub fn infer_family_license_from_text(text: &str) -> Option<&'static str> {
    let low = text.to_ascii_lowercase();
    if low.contains("c4ai-command-r")
        || low.contains("cohereforai/aya")
        || low.contains("coherelabs/aya")
        || low.contains("aya-expanse")
        || low.contains("aya-23")
        || low.contains("command-a")
    {
        return Some("cc-by-nc-4.0");
    }
    if low.contains("mistral-large")
        || low.contains("codestral-22b")
        || low.contains("ministral-3b")
        || low.contains("pixtral-large")
    {
        return Some("mistral-research");
    }
    if low.contains("deepseek-v3")
        || low.contains("deepseek-r1-0528")
        || low.contains("deepseek-ai/deepseek-v")
    {
        return Some("deepseek");
    }
    if low.contains("llama-4") || low.contains("llama4") {
        return Some("llama4");
    }
    if low.contains("llama-3.3") || low.contains("llama3.3") {
        return Some("llama3.3");
    }
    if low.contains("llama-3.2") || low.contains("llama3.2") {
        return Some("llama3.2");
    }
    if low.contains("llama-3.1") || low.contains("llama3.1") {
        return Some("llama3.1");
    }
    if low.contains("llama-3") || low.contains("llama3") {
        return Some("llama3");
    }
    if low.contains("gemma-2")
        || low.contains("gemma-3")
        || low.contains("gemma-4")
        || low.contains("google/gemma")
    {
        return Some("gemma");
    }
    if low.contains("qwen2.5-72b") || low.contains("qwen-72b") {
        return Some("tongyi-qianwen");
    }
    None
}

/// Extract the upstream repository slug from a Hugging Face `base_model:*` tag
/// (stripping optional relation qualifiers like `quantized:`, `finetune:`, `adapter:`, `merge:`).
pub fn strip_base_model_tag(tag: &str) -> Option<&str> {
    let mut rest = tag.trim().strip_prefix("base_model:")?;
    for rel in ["quantized:", "finetune:", "adapter:", "merge:"] {
        if let Some(after) = rest.strip_prefix(rel) {
            rest = after;
            break;
        }
    }
    let clean = rest.trim();
    (!clean.is_empty()).then_some(clean)
}

/// Validate a deserialized `ResolvedModelLicense` (from an HTTP header or disk sidecar)
/// against the compiled-in allowlist and canonical `https://` official URLs.
pub fn is_valid_resolved_license(lic: &ResolvedModelLicense) -> bool {
    let id_ok =
        lic.license_id == "unlisted" || ALLOWED_LICENSE_IDS.contains(&lic.license_id.as_str());
    if !id_ok {
        return false;
    }
    let canonical = canonical_license_meta(&lic.license_id);
    lic.official_url == canonical.official_url
        && lic.official_url.starts_with("https://")
        && !lic.display_name.trim().is_empty()
        && lic.display_name.len() <= 160
        && lic.summary.len() <= 320
        && lic.provenance_sources.len() <= 16
}

/// Intersect profile `licensing`, Hugging Face `cardData.license`, HF `tags`
/// (`license:*` and `base_model:*`), repo name lineage, and `gated` status,
/// choosing the **most restrictive** posture so quantized GGUFs never launder
/// upstream base-model obligations.
pub fn intersect_model_licenses(
    repo_or_name: &str,
    profile_lic: Option<&ModelLicensing>,
    hf_card_license: Option<&str>,
    hf_tags: &[String],
    hf_gated: bool,
) -> ResolvedModelLicense {
    let slice: Vec<&ModelLicensing> = profile_lic.into_iter().collect();
    intersect_model_licenses_multi(repo_or_name, &slice, hf_card_license, hf_tags, hf_gated)
}

pub fn intersect_model_licenses_multi(
    repo_or_name: &str,
    profile_lics: &[&ModelLicensing],
    hf_card_license: Option<&str>,
    hf_tags: &[String],
    hf_gated: bool,
) -> ResolvedModelLicense {
    let mut candidates: Vec<(CanonicalLicenseMeta, String)> = Vec::new();
    let mut seen_sources = BTreeSet::new();

    for plic in profile_lics {
        let mut meta = canonical_license_meta(&plic.license_id);
        if plic.commercial_use > meta.commercial_use {
            meta.commercial_use = plic.commercial_use;
        }
        if plic.redistribution > meta.redistribution {
            meta.redistribution = plic.redistribution;
        }
        if plic.attribution_required {
            meta.attribution_required = true;
        }
        let src = format!("profile:{}", meta.id);
        if seen_sources.insert(src.clone()) {
            candidates.push((meta, src));
        }
    }

    if let Some(raw_card) = hf_card_license.filter(|s| !s.trim().is_empty()) {
        let lid = normalize_hf_license_token(raw_card).unwrap_or("custom-review");
        let meta = canonical_license_meta(lid);
        let src = format!("hf_card:{lid}");
        if seen_sources.insert(src.clone()) {
            candidates.push((meta, src));
        }
    }

    for tag in hf_tags {
        let t = tag.trim();
        if let Some(rest) = t.strip_prefix("license:") {
            let lid = normalize_hf_license_token(rest).unwrap_or("custom-review");
            let meta = canonical_license_meta(lid);
            let src = format!("hf_tag:{lid}");
            if seen_sources.insert(src.clone()) {
                candidates.push((meta, src));
            }
        } else if let Some(base) = t.strip_prefix("base_model:") {
            if let Some(lid) = infer_family_license_from_text(base) {
                let meta = canonical_license_meta(lid);
                let src = format!("base_model:{lid}");
                if seen_sources.insert(src.clone()) {
                    candidates.push((meta, src));
                }
            }
        }
    }

    if let Some(lid) = infer_family_license_from_text(repo_or_name) {
        let meta = canonical_license_meta(lid);
        let src = format!("lineage:{lid}");
        if seen_sources.insert(src.clone()) {
            candidates.push((meta, src));
        }
    }

    let mut winning = candidates
        .iter()
        .max_by_key(|(m, _)| m.restriction_rank)
        .map(|(m, _)| *m)
        .unwrap_or_else(|| {
            let fallback = canonical_license_meta("unlisted");
            seen_sources.insert("unclassified:unlisted".to_string());
            fallback
        });

    for (m, _) in &candidates {
        if m.commercial_use > winning.commercial_use {
            winning.commercial_use = m.commercial_use;
        }
        if m.redistribution > winning.redistribution {
            winning.redistribution = m.redistribution;
        }
        if m.attribution_required {
            winning.attribution_required = true;
        }
        if winning.required_ui_badge.is_none() && m.required_ui_badge.is_some() {
            winning.required_ui_badge = m.required_ui_badge;
        }
    }

    if hf_gated && winning.restriction_rank < 35 {
        winning.commercial_use = CommercialUsePosture::ThresholdOrConditions;
        if winning.redistribution == RedistributionPosture::Permissive {
            winning.redistribution = RedistributionPosture::WithNotice;
        }
        seen_sources.insert("hf_gated:true".to_string());
    }

    let requires_explicit_consent = hf_gated
        || winning.restriction_rank >= 35
        || matches!(
            winning.commercial_use,
            CommercialUsePosture::ThresholdOrConditions
                | CommercialUsePosture::NonCommercial
                | CommercialUsePosture::ProprietaryApi
        )
        || (winning.id != "unlisted"
            && winning.commercial_use == CommercialUsePosture::CustomReview)
        || matches!(
            winning.redistribution,
            RedistributionPosture::Restricted | RedistributionPosture::Prohibited
        );

    ResolvedModelLicense {
        license_id: winning.id.to_string(),
        display_name: winning.display_name.to_string(),
        official_url: winning.official_url.to_string(),
        commercial_use: winning.commercial_use,
        redistribution: winning.redistribution,
        attribution_required: winning.attribution_required,
        required_ui_badge: winning.required_ui_badge.map(str::to_string),
        requires_explicit_consent,
        gated: hf_gated,
        provenance_sources: seen_sources.into_iter().collect(),
        summary: winning.summary.to_string(),
        informational_disclaimer: INFORMATIONAL_DISCLAIMER.to_string(),
    }
}
