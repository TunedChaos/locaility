// crates/locaility-core/src/licensing/registry.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical allowlisted model license registry, restriction ranking, and
//! multi-source intersection (model profile + HF cardData + base_model tags).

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

#[path = "intersect.rs"]
mod intersect;
pub use intersect::*;
