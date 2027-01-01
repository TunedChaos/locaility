// gateway/src/facets/taxonomy_seeds_ext.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Additional multi-registry seed facets derived from Hugging Face `pipeline_tag`s,
//! Ollama capability badges, OpenRouter domain categories, and Unsloth model families.

use super::taxonomy::SeedFacet;
use super::Modality;
use crate::selector::Tier;

const fn sf(
    path: &'static str,
    default_tier: Tier,
    required_modalities: &'static [Modality],
    hf_pipeline: &'static str,
    aliases: &'static [&'static str],
) -> SeedFacet {
    SeedFacet {
        path,
        default_tier,
        required_modalities,
        hf_pipeline,
        aliases,
    }
}

const M_TEXT: &[Modality] = &[Modality::Text];
const M_VLM: &[Modality] = &[Modality::ImageIn, Modality::Text];
const M_VID_IN: &[Modality] = &[Modality::VideoIn, Modality::Text];
const M_AUD_IN: &[Modality] = &[Modality::AudioIn, Modality::Text];
const M_OMNI: &[Modality] = &[Modality::ImageIn, Modality::AudioIn, Modality::Text];

pub const EXTENDED_SEED_FACETS: &[SeedFacet] = &[
    // Code Fill-In-The-Middle & Verifier/Judge models (Ollama `insert`, Unsloth `-PRM`/`-Judge`)
    sf(
        "code/completion/fim",
        Tier::Small,
        M_TEXT,
        "text-generation",
        &[
            "fim",
            "fill-in-the-middle",
            "fill in the middle",
            "code completion",
            "autocomplete",
            "infill",
        ],
    ),
    sf(
        "code/review/judge",
        Tier::Medium,
        M_TEXT,
        "text-classification",
        &[
            "llm-as-a-judge",
            "reward model",
            "reward-model",
            "process reward",
            "prm",
            "verifier model",
            "critique judge",
        ],
    ),
    // Safety, Moderation & Guardrails (HF/Ollama/Unsloth `-Guard`, `-Shield`)
    sf(
        "safety/moderation/guardrail",
        Tier::Small,
        M_TEXT,
        "text-classification",
        &[
            "llama-guard",
            "llamaguard",
            "shieldgemma",
            "prompt-guard",
            "guardrail",
            "content moderation",
            "safety classifier",
        ],
    ),
    // Document OCR, Depth/Spatial Vision, Video VQA & Audio/Omni Chat
    sf(
        "vision/document/ocr-vqa",
        Tier::Medium,
        M_VLM,
        "document-question-answering",
        &[
            "document-question-answering",
            "docvqa",
            "got-ocr",
            "paddleocr",
            "rolmocr",
            "olmocr",
            "nougat",
            "invoice ocr",
            "pdf ocr",
        ],
    ),
    sf(
        "spatial-3d/vision/depth",
        Tier::Medium,
        M_VLM,
        "depth-estimation",
        &[
            "depth-estimation",
            "depth anything",
            "monocular depth",
            "point cloud",
            "keypoint-detection",
            "mask-generation",
        ],
    ),
    sf(
        "video/understanding/vqa",
        Tier::Large,
        M_VID_IN,
        "video-text-to-text",
        &[
            "video-text-to-text",
            "video understanding",
            "video qa",
            "video-classification",
            "action recognition",
        ],
    ),
    sf(
        "audio/understanding/chat",
        Tier::Medium,
        M_AUD_IN,
        "audio-text-to-text",
        &[
            "audio-text-to-text",
            "audio chat",
            "audio-classification",
            "voice-activity-detection",
            "qwen2-audio",
        ],
    ),
    sf(
        "multimodal/omni/any-to-any",
        Tier::Large,
        M_OMNI,
        "any-to-any",
        &[
            "any-to-any",
            "qwen2.5-omni",
            "qwen3-omni",
            "minicpm-o",
            "omni-modal",
        ],
    ),
    // Writing & OpenRouter Categories (`roleplay`, `marketing/seo`, `summarization`, `customer-support`)
    sf(
        "writing/dialogue/roleplay",
        Tier::Medium,
        M_TEXT,
        "text-generation",
        &[
            "interactive dialogue",
            "character chat",
            "persona chat",
            "conversational roleplay",
        ],
    ),
    sf(
        "writing/commercial/seo-marketing",
        Tier::Medium,
        M_TEXT,
        "text-generation",
        &[
            "marketing/seo",
            "seo copy",
            "ad campaign",
            "customer-support",
            "customer support",
            "helpdesk",
        ],
    ),
    sf(
        "writing/synthesis/summarization",
        Tier::Small,
        M_TEXT,
        "summarization",
        &[
            "summarization",
            "summarize",
            "meeting summary",
            "executive brief",
            "digest",
        ],
    ),
    // Science, Math, Medical/Clinical, Education & Tabular ML (OpenRouter/Ollama/HF/Unsloth)
    sf(
        "research/math/symbolic",
        Tier::Large,
        M_TEXT,
        "text-generation",
        &[
            "olympiad math",
            "qwen2.5-math",
            "deepseek-math",
            "theorem proving",
            "aime",
            "math-500",
        ],
    ),
    sf(
        "research/medical/clinical",
        Tier::Large,
        M_TEXT,
        "text-generation",
        &[
            "medical",
            "clinical",
            "biomedical",
            "healthcare",
            "medgemma",
            "medqa",
            "radiology",
            "pharmacology",
        ],
    ),
    sf(
        "research/education/tutoring",
        Tier::Medium,
        M_TEXT,
        "text-generation",
        &[
            "academia",
            "tutoring",
            "pedagogy",
            "curriculum",
            "exam prep",
            "socratic tutor",
        ],
    ),
    sf(
        "analytics/tabular/modeling",
        Tier::Medium,
        M_TEXT,
        "table-question-answering",
        &[
            "table-question-answering",
            "tabular-classification",
            "tabular-regression",
            "spreadsheet qa",
            "dataframe analysis",
        ],
    ),
];
