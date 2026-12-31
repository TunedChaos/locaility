// gateway/src/licensing/registry.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical allowlisted model license registry, restriction ranking, and
//! multi-source intersection (model profile + HF cardData + base_model tags).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub const INFORMATIONAL_DISCLAIMER: &str =
    "Informational metadata only (not legal advice). Upstream publisher license agreements and Terms of Service govern; Tuned Chaos LLC does not host, bundle, or sublicense third-party weights or harnesses.";

pub const ALLOWED_LICENSE_IDS: &[&str] = &[
    "apache-2.0",
    "mit",
    "bsd-2-clause",
    "bsd-3-clause",
    "cc0-1.0",
    "unlicense",
    "zlib",
    "cc-by-4.0",
    "cc-by-sa-4.0",
    "cc-by-nc-4.0",
    "cc-by-nc-sa-4.0",
    "llama3",
    "llama3.1",
    "llama3.2",
    "llama3.3",
    "llama4",
    "gemma",
    "tongyi-qianwen",
    "deepseek",
    "mistral-research",
    "nvidia-open-model",
    "msr",
    "falcon-tii",
    "rail-m",
    "rail-nc",
    "proprietary-api",
    "custom-review",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CommercialUsePosture {
    #[default]
    Allowed,
    ThresholdOrConditions,
    CustomReview,
    NonCommercial,
    ProprietaryApi,
}

impl CommercialUsePosture {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allowed" => Some(Self::Allowed),
            "threshold_or_conditions" => Some(Self::ThresholdOrConditions),
            "custom_review" => Some(Self::CustomReview),
            "non_commercial" => Some(Self::NonCommercial),
            "proprietary_api" => Some(Self::ProprietaryApi),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::ThresholdOrConditions => "threshold_or_conditions",
            Self::CustomReview => "custom_review",
            Self::NonCommercial => "non_commercial",
            Self::ProprietaryApi => "proprietary_api",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RedistributionPosture {
    #[default]
    Permissive,
    WithNotice,
    Restricted,
    Prohibited,
}

impl RedistributionPosture {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "permissive" => Some(Self::Permissive),
            "with_notice" => Some(Self::WithNotice),
            "restricted" => Some(Self::Restricted),
            "prohibited" => Some(Self::Prohibited),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permissive => "permissive",
            Self::WithNotice => "with_notice",
            Self::Restricted => "restricted",
            Self::Prohibited => "prohibited",
        }
    }
}

/// Structured model licensing block stored on `ModelProfileSpec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLicensing {
    pub license_id: String,
    pub commercial_use: CommercialUsePosture,
    pub redistribution: RedistributionPosture,
    pub attribution_required: bool,
}

/// Optional per-model harness pairing and open-source boundary hints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelHarnessHints {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred_edit_format: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recommended_harnesses: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub avoid_harnesses: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_source_harnesses_only: Option<bool>,
}

impl ModelHarnessHints {
    pub fn is_empty(&self) -> bool {
        self.preferred_edit_format.is_none()
            && self.recommended_harnesses.is_empty()
            && self.avoid_harnesses.is_empty()
            && self.open_source_harnesses_only.is_none()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CanonicalLicenseMeta {
    pub id: &'static str,
    pub display_name: &'static str,
    pub official_url: &'static str,
    pub commercial_use: CommercialUsePosture,
    pub redistribution: RedistributionPosture,
    pub attribution_required: bool,
    pub required_ui_badge: Option<&'static str>,
    pub restriction_rank: u8,
    pub summary: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedModelLicense {
    pub license_id: String,
    pub display_name: String,
    pub official_url: String,
    pub commercial_use: CommercialUsePosture,
    pub redistribution: RedistributionPosture,
    pub attribution_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_ui_badge: Option<String>,
    pub requires_explicit_consent: bool,
    pub gated: bool,
    pub provenance_sources: Vec<String>,
    pub summary: String,
    pub informational_disclaimer: String,
}

pub fn canonical_license_meta(id: &str) -> CanonicalLicenseMeta {
    match id.trim().to_ascii_lowercase().as_str() {
        "cc0-1.0" => CanonicalLicenseMeta {
            id: "cc0-1.0",
            display_name: "CC0 1.0 Universal",
            official_url: "https://spdx.org/licenses/CC0-1.0.html",
            commercial_use: CommercialUsePosture::Allowed,
            redistribution: RedistributionPosture::Permissive,
            attribution_required: false,
            required_ui_badge: None,
            restriction_rank: 5,
            summary: "Public domain dedication; commercial use and redistribution permitted.",
        },
        "unlicense" => CanonicalLicenseMeta {
            id: "unlicense",
            display_name: "The Unlicense",
            official_url: "https://spdx.org/licenses/Unlicense.html",
            commercial_use: CommercialUsePosture::Allowed,
            redistribution: RedistributionPosture::Permissive,
            attribution_required: false,
            required_ui_badge: None,
            restriction_rank: 5,
            summary: "Public domain dedication; commercial use and redistribution permitted.",
        },
        "mit" => CanonicalLicenseMeta {
            id: "mit",
            display_name: "MIT License",
            official_url: "https://spdx.org/licenses/MIT.html",
            commercial_use: CommercialUsePosture::Allowed,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 10,
            summary: "Permissive open-source license; preserve copyright and MIT notice on redistribution.",
        },
        "apache-2.0" => CanonicalLicenseMeta {
            id: "apache-2.0",
            display_name: "Apache License 2.0",
            official_url: "https://spdx.org/licenses/Apache-2.0.html",
            commercial_use: CommercialUsePosture::Allowed,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 12,
            summary: "Permissive open-source license with patent grant; preserve LICENSE and NOTICE on redistribution.",
        },
        "bsd-2-clause" => CanonicalLicenseMeta {
            id: "bsd-2-clause",
            display_name: "BSD 2-Clause License",
            official_url: "https://spdx.org/licenses/BSD-2-Clause.html",
            commercial_use: CommercialUsePosture::Allowed,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 12,
            summary: "Permissive BSD license; preserve copyright notice and disclaimer.",
        },
        "bsd-3-clause" => CanonicalLicenseMeta {
            id: "bsd-3-clause",
            display_name: "BSD 3-Clause License",
            official_url: "https://spdx.org/licenses/BSD-3-Clause.html",
            commercial_use: CommercialUsePosture::Allowed,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 12,
            summary: "Permissive BSD license; preserve copyright notice and non-endorsement clause.",
        },
        "zlib" => CanonicalLicenseMeta {
            id: "zlib",
            display_name: "zlib License",
            official_url: "https://spdx.org/licenses/Zlib.html",
            commercial_use: CommercialUsePosture::Allowed,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 10,
            summary: "Permissive license; mark altered source versions.",
        },
        "cc-by-4.0" => CanonicalLicenseMeta {
            id: "cc-by-4.0",
            display_name: "CC BY 4.0",
            official_url: "https://creativecommons.org/licenses/by/4.0/",
            commercial_use: CommercialUsePosture::Allowed,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 18,
            summary: "Creative Commons Attribution 4.0; commercial use allowed with TASL attribution.",
        },
        "cc-by-sa-4.0" => CanonicalLicenseMeta {
            id: "cc-by-sa-4.0",
            display_name: "CC BY-SA 4.0",
            official_url: "https://creativecommons.org/licenses/by-sa/4.0/",
            commercial_use: CommercialUsePosture::ThresholdOrConditions,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 35,
            summary: "Creative Commons Attribution-ShareAlike 4.0; adaptations must share alike under CC-BY-SA-4.0.",
        },
        "falcon-tii" => CanonicalLicenseMeta {
            id: "falcon-tii",
            display_name: "TII Falcon License",
            official_url: "https://falconllm.tii.ae/falcon-terms-and-conditions.html",
            commercial_use: CommercialUsePosture::ThresholdOrConditions,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 38,
            summary: "TII Falcon Model License; review attribution and commercial terms.",
        },
        "nvidia-open-model" => CanonicalLicenseMeta {
            id: "nvidia-open-model",
            display_name: "NVIDIA Open Model License",
            official_url: "https://www.nvidia.com/en-us/agreements/enterprise-software/nvidia-open-model-license/",
            commercial_use: CommercialUsePosture::ThresholdOrConditions,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 40,
            summary: "NVIDIA Open Model License Agreement; preserve notice and review safety/guardrail terms.",
        },
        "deepseek" => CanonicalLicenseMeta {
            id: "deepseek",
            display_name: "DeepSeek Model License",
            official_url: "https://github.com/deepseek-ai/DeepSeek-V3/blob/main/LICENSE-MODEL",
            commercial_use: CommercialUsePosture::ThresholdOrConditions,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 42,
            summary: "DeepSeek Model License Agreement; commercial use subject to Attachment A use restrictions.",
        },
        "rail-m" => CanonicalLicenseMeta {
            id: "rail-m",
            display_name: "OpenRAIL-M License",
            official_url: "https://www.licenses.ai/blog/2022/8/18/naming-convention-of-responsible-ai-licenses",
            commercial_use: CommercialUsePosture::ThresholdOrConditions,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 44,
            summary: "Responsible AI Model License with behavioral use restrictions that carry onto redistributions.",
        },
        "tongyi-qianwen" => CanonicalLicenseMeta {
            id: "tongyi-qianwen",
            display_name: "Tongyi Qianwen License",
            official_url: "https://huggingface.co/Qwen/Qwen2.5-72B-Instruct/blob/main/LICENSE",
            commercial_use: CommercialUsePosture::ThresholdOrConditions,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 46,
            summary: "Alibaba Tongyi Qianwen License; commercial applications exceeding 100M MAU require a separate license.",
        },
        "gemma" => CanonicalLicenseMeta {
            id: "gemma",
            display_name: "Google Gemma Terms of Use",
            official_url: "https://ai.google.dev/gemma/terms",
            commercial_use: CommercialUsePosture::ThresholdOrConditions,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: None,
            restriction_rank: 50,
            summary: "Google Gemma Terms of Use; subject to Gemma Prohibited Use Policy and redistribution notice requirements.",
        },
        "llama3" | "llama3.1" | "llama3.2" | "llama3.3" | "llama4" => {
            let norm = match id.trim().to_ascii_lowercase().as_str() {
                "llama3.1" => ("llama3.1", "Meta Llama 3.1 Community License"),
                "llama3.2" => ("llama3.2", "Meta Llama 3.2 Community License"),
                "llama3.3" => ("llama3.3", "Meta Llama 3.3 Community License"),
                "llama4" => ("llama4", "Meta Llama 4 Community License"),
                _ => ("llama3", "Meta Llama 3 Community License"),
            };
            CanonicalLicenseMeta {
                id: norm.0,
                display_name: norm.1,
                official_url: "https://www.llama.com/llama-downloads/",
                commercial_use: CommercialUsePosture::ThresholdOrConditions,
                redistribution: RedistributionPosture::WithNotice,
                attribution_required: true,
                required_ui_badge: Some("Built with Llama"),
                restriction_rank: 55,
                summary: "Meta Llama Community License (<700M MAU threshold, Acceptable Use Policy, and required \"Built with Llama\" attribution).",
            }
        }
        "cc-by-nc-4.0" => CanonicalLicenseMeta {
            id: "cc-by-nc-4.0",
            display_name: "CC BY-NC 4.0 (Non-Commercial)",
            official_url: "https://creativecommons.org/licenses/by-nc/4.0/",
            commercial_use: CommercialUsePosture::NonCommercial,
            redistribution: RedistributionPosture::Restricted,
            attribution_required: true,
            required_ui_badge: Some("Non-Commercial (CC-BY-NC-4.0)"),
            restriction_rank: 75,
            summary: "Non-commercial use only; commercial deployment prohibited without a separate publisher agreement.",
        },
        "cc-by-nc-sa-4.0" => CanonicalLicenseMeta {
            id: "cc-by-nc-sa-4.0",
            display_name: "CC BY-NC-SA 4.0 (Non-Commercial)",
            official_url: "https://creativecommons.org/licenses/by-nc-sa/4.0/",
            commercial_use: CommercialUsePosture::NonCommercial,
            redistribution: RedistributionPosture::Restricted,
            attribution_required: true,
            required_ui_badge: Some("Non-Commercial (CC-BY-NC-SA-4.0)"),
            restriction_rank: 78,
            summary: "Non-commercial ShareAlike license; commercial use prohibited.",
        },
        "mistral-research" => CanonicalLicenseMeta {
            id: "mistral-research",
            display_name: "Mistral Research License (Non-Commercial)",
            official_url: "https://mistral.ai/terms",
            commercial_use: CommercialUsePosture::NonCommercial,
            redistribution: RedistributionPosture::Restricted,
            attribution_required: true,
            required_ui_badge: Some("Non-Commercial (Mistral Research)"),
            restriction_rank: 80,
            summary: "Personal, research, or non-production testing only; commercial use and third-party redistribution prohibited.",
        },
        "msr" => CanonicalLicenseMeta {
            id: "msr",
            display_name: "Microsoft Research License (Non-Commercial)",
            official_url: "https://huggingface.co/microsoft",
            commercial_use: CommercialUsePosture::NonCommercial,
            redistribution: RedistributionPosture::Restricted,
            attribution_required: true,
            required_ui_badge: Some("Non-Commercial (MSR)"),
            restriction_rank: 80,
            summary: "Academic and non-commercial research use only.",
        },
        "rail-nc" => CanonicalLicenseMeta {
            id: "rail-nc",
            display_name: "RAIL Non-Commercial License",
            official_url: "https://www.licenses.ai/",
            commercial_use: CommercialUsePosture::NonCommercial,
            redistribution: RedistributionPosture::Restricted,
            attribution_required: true,
            required_ui_badge: Some("Non-Commercial (RAIL-NC)"),
            restriction_rank: 80,
            summary: "Responsible AI Non-Commercial License; commercial deployment prohibited.",
        },
        "proprietary-api" => CanonicalLicenseMeta {
            id: "proprietary-api",
            display_name: "Proprietary Cloud API Terms",
            official_url: "https://github.com/TunedChaos/locaility/blob/main/DISCLAIMER.md",
            commercial_use: CommercialUsePosture::ProprietaryApi,
            redistribution: RedistributionPosture::Prohibited,
            attribution_required: false,
            required_ui_badge: None,
            restriction_rank: 90,
            summary: "Hosted cloud endpoint governed by the API provider's Terms of Service.",
        },
        "unlisted" => CanonicalLicenseMeta {
            id: "unlisted",
            display_name: "Unlisted Upstream License (User Verification Required)",
            official_url: "https://huggingface.co/docs/hub/repositories-licenses",
            commercial_use: CommercialUsePosture::CustomReview,
            redistribution: RedistributionPosture::WithNotice,
            attribution_required: true,
            required_ui_badge: Some("Verify Upstream License"),
            restriction_rank: 20,
            summary: "No explicit license tag was declared in repository metadata; verify the upstream repository LICENSE file before commercial use or redistribution.",
        },
        _ => CanonicalLicenseMeta {
            id: "custom-review",
            display_name: "Custom / Unverified Upstream License",
            official_url: "https://huggingface.co/docs/hub/repositories-licenses",
            commercial_use: CommercialUsePosture::CustomReview,
            redistribution: RedistributionPosture::Restricted,
            attribution_required: true,
            required_ui_badge: Some("Custom License Review"),
            restriction_rank: 65,
            summary: "Custom or unverified upstream repository license; inspect the upstream repository LICENSE file before commercial use or LAN staging.",
        },
    }
}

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
