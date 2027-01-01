// gateway/src/facets/mod.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Open hierarchical capability facet ontology (`domain/subdomain/specialty`),
//! input/output modality and protocol gates, prompt/request facet extraction,
//! and automatic model-card / GGUF metadata facet harvesting.

pub mod catalog;
pub mod extract;
pub mod harvest;
pub mod registry_tags;
pub mod taxonomy;

#[cfg(test)]
mod tests;

use std::fmt;

use serde::{Deserialize, Serialize};

pub use extract::{extract_prompt_facets, extract_request_facets};
pub use harvest::{
    effective_model_facets, effective_model_modalities, harvest_from_gguf_meta,
    harvest_from_hf_detail, GgufModelMeta,
};
pub use registry_tags::{harvest_from_ollama_entry, harvest_from_openrouter_entry};
pub use taxonomy::{lookup_seed_facet, resolve_freeform_facet};

/// Maximum segment depth of a canonical hierarchical facet path.
pub const MAX_FACET_DEPTH: usize = 4;

/// Canonical input/output modality or execution protocol capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Text,
    ImageIn,
    AudioIn,
    VideoIn,
    #[serde(rename = "mesh_3d_in", alias = "mesh3d_in")]
    Mesh3dIn,
    ImageOut,
    AudioOut,
    VideoOut,
    #[serde(rename = "mesh_3d_out", alias = "mesh3d_out")]
    Mesh3dOut,
    ActionOut,
    ToolCalling,
    GuiGrounding,
    StructuredJson,
    Embeddings,
    Rerank,
}

impl Modality {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::ImageIn => "image_in",
            Self::AudioIn => "audio_in",
            Self::VideoIn => "video_in",
            Self::Mesh3dIn => "mesh_3d_in",
            Self::ImageOut => "image_out",
            Self::AudioOut => "audio_out",
            Self::VideoOut => "video_out",
            Self::Mesh3dOut => "mesh_3d_out",
            Self::ActionOut => "action_out",
            Self::ToolCalling => "tool_calling",
            Self::GuiGrounding => "gui_grounding",
            Self::StructuredJson => "structured_json",
            Self::Embeddings => "embeddings",
            Self::Rerank => "rerank",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase().replace('-', "_");
        match norm.as_str() {
            "text" | "chat" | "llm" | "text_generation" => Some(Self::Text),
            "image_in" | "vision" | "vlm" | "image" | "multimodal" | "image_text_to_text"
            | "ocr" => Some(Self::ImageIn),
            "audio_in" | "stt" | "asr" | "speech_to_text" | "audio_understanding" => {
                Some(Self::AudioIn)
            }
            "video_in" | "video_understanding" => Some(Self::VideoIn),
            "mesh_3d_in" | "3d_in" | "point_cloud_in" | "point_cloud" | "3d_understanding" => {
                Some(Self::Mesh3dIn)
            }
            "image_out" | "image_gen" | "image_generation" | "text_to_image" | "image_to_image" => {
                Some(Self::ImageOut)
            }
            "audio_out" | "tts" | "text_to_speech" | "music_out" | "music_generation"
            | "text_to_audio" | "audio_to_audio" => Some(Self::AudioOut),
            "video_out" | "video_gen" | "video_generation" | "text_to_video" | "image_to_video" => {
                Some(Self::VideoOut)
            }
            "mesh_3d_out" | "3d_out" | "image_to_3d" | "text_to_3d" | "mesh_gen" => {
                Some(Self::Mesh3dOut)
            }
            "action_out" | "vla" | "robot_action" | "embodied_action" => Some(Self::ActionOut),
            "tool_calling" | "tools" | "tool_use" | "function_calling" | "mcp" => {
                Some(Self::ToolCalling)
            }
            "gui_grounding" | "computer_use" | "gui_control" | "ui_grounding" => {
                Some(Self::GuiGrounding)
            }
            "structured_json" | "json" | "json_schema" | "strict_json" => {
                Some(Self::StructuredJson)
            }
            "embeddings" | "embedding" | "feature_extraction" => Some(Self::Embeddings),
            "rerank" | "reranker" | "text_ranking" => Some(Self::Rerank),
            _ => None,
        }
    }

    /// True when missing this modality makes an incoming binary/media payload
    /// impossible for a pure text LLM to process meaningfully.
    pub fn is_hard_media_gate(self) -> bool {
        matches!(
            self,
            Self::ImageIn
                | Self::AudioIn
                | Self::VideoIn
                | Self::Mesh3dIn
                | Self::ImageOut
                | Self::AudioOut
                | Self::VideoOut
                | Self::Mesh3dOut
                | Self::ActionOut
                | Self::Embeddings
                | Self::Rerank
        )
    }
}

/// True when `model_modalities` satisfies every required modality in `required`.
/// `Text`, `StructuredJson`, and `ToolCalling` are assumed available on standard
/// chat models unless explicitly contradicted elsewhere (`avoid_tasks`), whereas
/// non-text media inputs/outputs (`ImageIn`, `AudioIn`, `ImageOut`, etc.) require
/// explicit model declaration.
pub fn model_satisfies_modalities(model_modalities: &[Modality], required: &[Modality]) -> bool {
    for req in required {
        match req {
            Modality::Text | Modality::StructuredJson | Modality::ToolCalling => continue,
            Modality::GuiGrounding => {
                if !model_modalities.contains(&Modality::GuiGrounding)
                    && !model_modalities.contains(&Modality::ImageIn)
                {
                    return false;
                }
            }
            other => {
                if !model_modalities.contains(other) {
                    return false;
                }
            }
        }
    }
    true
}

/// Actionable `llm-find` provisioning hint when a strict media modality gate has zero eligible models.
pub fn modality_provisioning_hint(required: &[Modality]) -> &'static str {
    for m in required {
        match m {
            Modality::Mesh3dOut => {
                return " (hint: run 'llm-find need 3d' or configure a mesh_3d_out model endpoint)"
            }
            Modality::VideoOut => {
                return " (hint: run 'llm-find need video-generation' or configure a video_out model endpoint)"
            }
            Modality::ImageOut => {
                return " (hint: run 'llm-find need image-generation' or configure an sdcpp / image_out model)"
            }
            Modality::AudioIn => {
                return " (hint: run 'llm-find need speech-to-text' or configure a whispercpp / audio_in model)"
            }
            Modality::AudioOut => {
                return " (hint: run 'llm-find need text-to-speech' or configure a piper / audio_out model)"
            }
            Modality::Mesh3dIn => {
                return " (hint: configure a mesh_3d_in point-cloud/3D understanding model)"
            }
            Modality::ActionOut => {
                return " (hint: configure an action_out VLA embodied control model)"
            }
            _ => {}
        }
    }
    ""
}

/// Normalized open hierarchical capability path (`1..=4` lowercase slug segments,
/// e.g. `"code/systems/rust"`, `"spatial-3d/scene/openusd"`, `"business/accounting/gaap"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FacetPath(String);

impl FacetPath {
    /// Normalize a slash- or colon-delimited facet path into `1..=4` safe slug segments.
    /// Returns `None` when no alphanumeric characters exist.
    pub fn parse(raw: &str) -> Option<Self> {
        let cleaned = raw.trim();
        if cleaned.is_empty() {
            return None;
        }
        let mut segments: Vec<String> = Vec::new();
        for part in cleaned.split(['/', ':']) {
            let slug = sanitize_slug(part);
            if !slug.is_empty() {
                segments.push(slug);
                if segments.len() >= MAX_FACET_DEPTH {
                    break;
                }
            }
        }
        if segments.is_empty() {
            None
        } else {
            Some(Self(segments.join("/")))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn depth(&self) -> usize {
        self.0.split('/').count()
    }

    pub fn root_domain(&self) -> &str {
        self.0.split('/').next().unwrap_or(&self.0)
    }

    pub fn segments(&self) -> Vec<&str> {
        self.0.split('/').collect()
    }

    /// Return the ordered lineage from most specific leaf to broadest root domain:
    /// e.g. `"code/systems/rust"` -> `["code/systems/rust", "code/systems", "code"]`.
    pub fn ancestors_leaf_to_root(&self) -> Vec<FacetPath> {
        let segs: Vec<&str> = self.0.split('/').collect();
        let mut out = Vec::with_capacity(segs.len());
        for end in (1..=segs.len()).rev() {
            out.push(FacetPath(segs[..end].join("/")));
        }
        out
    }

    /// Return the ordered lineage from broadest root domain down to the leaf:
    /// e.g. `"code/systems/rust"` -> `["code", "code/systems", "code/systems/rust"]`.
    pub fn ancestors_root_to_leaf(&self) -> Vec<FacetPath> {
        let mut v = self.ancestors_leaf_to_root();
        v.reverse();
        v
    }
}

impl fmt::Display for FacetPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_dash = false;
        } else if (c == '-' || c == '_' || c == ' ' || c == '+') && !out.is_empty() && !prev_dash {
            if c == '+' && out.ends_with('c') {
                out.push_str("pp");
            } else {
                out.push('-');
                prev_dash = true;
            }
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > 48 {
        out.truncate(48);
        while out.ends_with('-') {
            out.pop();
        }
    }
    out
}

/// Graded hierarchical affinity in `[0.0, 1.0]` between a request's `target` facet
/// and a model's declared/harvested `model_facets`:
/// - `1.00`: exact leaf match (`code/systems/rust` == `code/systems/rust`)
/// - `0.85`: model specializes in a child of a broader target (`code/systems/rust` for `code/systems`)
/// - `0.65`: model covers the immediate parent (`code/systems` for `code/systems/rust`)
/// - `0.45`: model covers a higher ancestor (`code` for `code/systems/rust`) or sibling under same 2-level subdomain
/// - `0.25`: model shares only the root macro-domain (`code/web/svelte` for `code/systems/rust`)
/// - `0.00`: disjoint domains
pub fn facet_affinity_score(target: &FacetPath, model_facets: &[FacetPath]) -> f64 {
    let t_segs = target.segments();
    let mut best = 0.0_f64;
    for mf in model_facets {
        if mf == target {
            return 1.0;
        }
        let m_segs = mf.segments();
        let common = t_segs
            .iter()
            .zip(m_segs.iter())
            .take_while(|(a, b)| a == b)
            .count();
        if common == 0 {
            continue;
        }
        let score = if common == t_segs.len() && m_segs.len() > t_segs.len() {
            0.85
        } else if common == m_segs.len() && t_segs.len() == m_segs.len() + 1 {
            0.65
        } else if (common == m_segs.len() && t_segs.len() > m_segs.len() + 1) || common >= 2 {
            0.45
        } else {
            0.25
        };
        if score > best {
            best = score;
        }
    }
    best
}
