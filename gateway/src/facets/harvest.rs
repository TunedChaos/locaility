// gateway/src/facets/harvest.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Automatic capability facet, modality, and LoRA/fine-tune lineage harvesting
//! from `ModelSpec` config entries, Hugging Face API model cards, and streaming
//! GGUF header metadata.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::catalog::{live_facet_catalog_arc, FacetCatalogEntry};
use super::registry_tags::{
    harvest_unsloth_and_quant_signals, map_hf_pipeline, map_registry_category_or_tag,
};
use super::taxonomy::{contains_token_phrase, resolve_freeform_facet_with_catalog};
use super::{FacetPath, Modality};
use crate::config::ModelSpec;

/// Lightweight model-card / specialty metadata extracted from GGUF KV headers
/// in O(1) streaming memory without touching tensor weights.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GgufModelMeta {
    pub general_name: Option<String>,
    pub basename: Option<String>,
    pub finetune: Option<String>,
    pub description: Option<String>,
    pub quantized_by: Option<String>,
    pub base_model_name: Option<String>,
    pub base_model_org: Option<String>,
    pub tags: Vec<String>,
    pub languages: Vec<String>,
    pub has_vision_projector: bool,
    pub chat_template_supports_tools: bool,
    pub is_adapter: bool,
}

/// Harvested facets, modalities, quantization tier, and optional adapter/base-model lineage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarvestedModelFacets {
    pub facets: Vec<String>,
    pub modalities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_model: Option<String>,
    pub is_lora: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant_quality: Option<String>,
}

fn add_mod(out: &mut Vec<Modality>, m: Modality) {
    if !out.contains(&m) {
        out.push(m);
    }
}

fn add_facet(out: &mut Vec<FacetPath>, fp: FacetPath) {
    if fp.as_str() != "general" && !out.contains(&fp) {
        out.push(fp);
    }
}

pub(crate) fn harvest_free_text(
    text_lower: &str,
    facets: &mut Vec<FacetPath>,
    mods: &mut Vec<Modality>,
) {
    let cat = live_facet_catalog_arc();
    harvest_free_text_with_catalog(text_lower, &cat, facets, mods);
}

/// Infer architecture/family modalities strictly from a model identifier or repository slug
/// (never from free-text `pick`, `description`, or `readme` prose).
pub(crate) fn harvest_model_id_modalities(
    id_lower: &str,
    facets: &mut Vec<FacetPath>,
    mods: &mut Vec<Modality>,
) {
    if id_lower.trim().is_empty() {
        return;
    }
    if contains_token_phrase(id_lower, "vl")
        || contains_token_phrase(id_lower, "vlm")
        || contains_token_phrase(id_lower, "vision")
        || id_lower.contains("-vl-")
        || id_lower.ends_with("-vl")
        || contains_token_phrase(id_lower, "llava")
        || contains_token_phrase(id_lower, "pixtral")
        || contains_token_phrase(id_lower, "internvl")
    {
        add_mod(mods, Modality::ImageIn);
        if let Some(fp) = FacetPath::parse("vision/understanding/vqa") {
            add_facet(facets, fp);
        }
    }
    if contains_token_phrase(id_lower, "embed") || contains_token_phrase(id_lower, "bge") {
        add_mod(mods, Modality::Embeddings);
        if let Some(fp) = FacetPath::parse("retrieval/embeddings/vector") {
            add_facet(facets, fp);
        }
    }
    if contains_token_phrase(id_lower, "rerank") || contains_token_phrase(id_lower, "reranker") {
        add_mod(mods, Modality::Rerank);
    }
    if contains_token_phrase(id_lower, "ui-tars")
        || contains_token_phrase(id_lower, "gui grounding")
        || contains_token_phrase(id_lower, "os-atlas")
    {
        add_mod(mods, Modality::ImageIn);
        add_mod(mods, Modality::GuiGrounding);
        if let Some(fp) = FacetPath::parse("control/gui/desktop") {
            add_facet(facets, fp);
        }
    }
    if contains_token_phrase(id_lower, "whisper") {
        add_mod(mods, Modality::AudioIn);
    }
    if contains_token_phrase(id_lower, "piper") || contains_token_phrase(id_lower, "kokoro") {
        add_mod(mods, Modality::AudioOut);
    }
    if contains_token_phrase(id_lower, "flux")
        || contains_token_phrase(id_lower, "sdxl")
        || contains_token_phrase(id_lower, "stable-diffusion")
    {
        add_mod(mods, Modality::ImageOut);
    }
    if contains_token_phrase(id_lower, "triposr")
        || contains_token_phrase(id_lower, "sf3d")
        || contains_token_phrase(id_lower, "stable-fast-3d")
        || contains_token_phrase(id_lower, "hunyuan3d")
    {
        add_mod(mods, Modality::Mesh3dOut);
    }
    if contains_token_phrase(id_lower, "ltx-video")
        || contains_token_phrase(id_lower, "hunyuanvideo")
    {
        add_mod(mods, Modality::VideoOut);
    }
}

pub(crate) fn harvest_free_text_with_catalog(
    text_lower: &str,
    catalog: &[FacetCatalogEntry],
    facets: &mut Vec<FacetPath>,
    mods: &mut Vec<Modality>,
) {
    if text_lower.trim().is_empty() {
        return;
    }
    for seed in catalog {
        if seed
            .aliases
            .iter()
            .any(|a| contains_token_phrase(text_lower, a))
        {
            if let Some(fp) = FacetPath::parse(&seed.path) {
                add_facet(facets, fp);
            }
            for &m in &seed.required_modalities {
                if !m.is_hard_media_gate()
                    && m != Modality::ToolCalling
                    && m != Modality::GuiGrounding
                {
                    add_mod(mods, m);
                }
            }
        }
    }
    if contains_token_phrase(text_lower, "function calling")
        || contains_token_phrase(text_lower, "tool calling")
        || contains_token_phrase(text_lower, "function-calling")
        || contains_token_phrase(text_lower, "tool-use")
    {
        add_mod(mods, Modality::ToolCalling);
    }
}

pub(crate) fn finalize_harvest_with_quant(
    facets: Vec<FacetPath>,
    mods: Vec<Modality>,
    base_model: Option<String>,
    is_lora: bool,
    quant_quality: Option<String>,
) -> HarvestedModelFacets {
    HarvestedModelFacets {
        facets: facets.into_iter().map(|f| f.as_str().to_string()).collect(),
        modalities: mods.into_iter().map(|m| m.as_str().to_string()).collect(),
        base_model,
        is_lora,
        quant_quality,
    }
}

/// Harvest canonical facets and modalities from a configured `ModelSpec`
/// (combining explicit `facets`/`modalities`, `roles`, `tags`, `capabilities`,
/// `pick` notes, `source` repo naming, and `preset` flags like `no-mmproj`).
pub fn harvest_from_model_spec(name: &str, spec: &ModelSpec) -> HarvestedModelFacets {
    let catalog = live_facet_catalog_arc();
    let mut facets: Vec<FacetPath> = Vec::new();
    let mut mods: Vec<Modality> = Vec::new();

    match spec.runtime.as_deref().map(str::trim) {
        Some("sdcpp") => add_mod(&mut mods, Modality::ImageOut),
        Some("whispercpp") => add_mod(&mut mods, Modality::AudioIn),
        Some("piper") => add_mod(&mut mods, Modality::AudioOut),
        _ => {}
    }

    for raw_m in &spec.modalities {
        if let Some(m) = Modality::parse(raw_m) {
            add_mod(&mut mods, m);
        }
    }
    for raw_f in &spec.facets {
        if let Some((fp, seed)) = resolve_freeform_facet_with_catalog(raw_f, &catalog) {
            add_facet(&mut facets, fp);
            if let Some(s) = seed {
                for &m in &s.required_modalities {
                    if !matches!(
                        m,
                        Modality::ToolCalling
                            | Modality::ImageIn
                            | Modality::GuiGrounding
                            | Modality::AudioIn
                            | Modality::VideoIn
                            | Modality::Mesh3dIn
                    ) {
                        add_mod(&mut mods, m);
                    }
                }
            }
        }
    }

    for token in spec
        .roles
        .iter()
        .chain(spec.tags.iter())
        .chain(spec.capabilities.iter())
    {
        if let Some(m) = Modality::parse(token) {
            add_mod(&mut mods, m);
        }
        if let Some((fp, seed)) = resolve_freeform_facet_with_catalog(token, &catalog) {
            add_facet(&mut facets, fp);
            if let Some(s) = seed {
                for &m in &s.required_modalities {
                    if m != Modality::ToolCalling {
                        add_mod(&mut mods, m);
                    }
                }
            }
        }
    }

    let quant_probe = spec.source.as_deref().unwrap_or(name);
    let quant_quality =
        harvest_unsloth_and_quant_signals(quant_probe, None, &mut facets, &mut mods);
    let mut id_blob = name.to_ascii_lowercase().replace(['/', '_', ':'], " ");
    if let Some(src) = spec.source.as_deref() {
        id_blob.push(' ');
        id_blob.push_str(&src.to_ascii_lowercase().replace(['/', '_', ':'], " "));
    }
    harvest_model_id_modalities(&id_blob, &mut facets, &mut mods);

    let mut combined = id_blob;
    if let Some(pick) = spec.pick.as_deref() {
        combined.push(' ');
        combined.push_str(&pick.to_ascii_lowercase());
    }
    harvest_free_text_with_catalog(&combined, &catalog, &mut facets, &mut mods);

    let mmproj_disabled = spec
        .preset
        .get("no-mmproj")
        .is_some_and(|v| v == &Value::Bool(true) || v.as_str() == Some("true"));
    if mmproj_disabled
        && !spec
            .modalities
            .iter()
            .any(|m| Modality::parse(m) == Some(Modality::ImageIn))
    {
        mods.retain(|m| *m != Modality::ImageIn && *m != Modality::GuiGrounding);
    } else if spec.preset.contains_key("mmproj") {
        add_mod(&mut mods, Modality::ImageIn);
    }

    if mods.is_empty()
        || !mods.iter().any(|m| {
            matches!(
                m,
                Modality::ImageOut
                    | Modality::AudioOut
                    | Modality::VideoOut
                    | Modality::Mesh3dOut
                    | Modality::Embeddings
                    | Modality::Rerank
            )
        })
    {
        add_mod(&mut mods, Modality::Text);
    }

    let is_lora =
        spec.adapter_of.is_some() || spec.tags.iter().any(|t| t.eq_ignore_ascii_case("lora"));
    let base_model = spec.adapter_of.clone().or_else(|| spec.base_model.clone());

    finalize_harvest_with_quant(facets, mods, base_model, is_lora, quant_quality)
}

/// Harvest canonical facets, modalities, and LoRA/base-model metadata from a
/// Hugging Face `/api/models/<repo>` detail JSON payload (`id`, `pipeline_tag`,
/// `library_name`, `tags`, `cardData`, and optional `description`/`readme`).
pub fn harvest_from_hf_detail(detail: &Value) -> HarvestedModelFacets {
    let mut facets: Vec<FacetPath> = Vec::new();
    let mut mods: Vec<Modality> = Vec::new();
    let mut base_model: Option<String> = None;
    let mut is_lora = false;

    if let Some(pipe) = detail.get("pipeline_tag").and_then(Value::as_str) {
        map_hf_pipeline(pipe, &mut facets, &mut mods);
    }
    if let Some(lib) = detail.get("library_name").and_then(Value::as_str) {
        if matches!(
            lib.to_ascii_lowercase().as_str(),
            "peft" | "lora" | "adapter-transformers"
        ) {
            is_lora = true;
        }
    }

    let mut text_blob = String::new();
    let id_raw = detail.get("id").and_then(Value::as_str).unwrap_or("");
    let quant_quality = harvest_unsloth_and_quant_signals(id_raw, None, &mut facets, &mut mods);
    if !id_raw.is_empty() {
        let id_low = id_raw.to_ascii_lowercase().replace(['/', '_'], " ");
        harvest_model_id_modalities(&id_low, &mut facets, &mut mods);
        text_blob.push_str(&id_low);
        text_blob.push(' ');
    }

    if let Some(tags) = detail.get("tags").and_then(Value::as_array) {
        for raw_tag in tags.iter().filter_map(Value::as_str) {
            let trimmed = raw_tag.trim();
            let tl = trimmed.to_ascii_lowercase();
            if tl == "lora" || tl == "peft" {
                is_lora = true;
                continue;
            }
            if let Some(bm_low) = tl.strip_prefix("base_model:") {
                let bm_orig = trimmed.get("base_model:".len()..).unwrap_or("");
                let skip_len = if bm_low.starts_with("finetune:") {
                    "finetune:".len()
                } else if bm_low.starts_with("adapter:") {
                    is_lora = true;
                    "adapter:".len()
                } else if bm_low.starts_with("quantized:") {
                    "quantized:".len()
                } else {
                    0
                };
                let clean = bm_orig.get(skip_len..).unwrap_or("").trim();
                if !clean.is_empty() && base_model.is_none() {
                    base_model = Some(clean.to_string());
                }
                continue;
            }
            if matches!(
                tl.as_str(),
                "gguf"
                    | "safetensors"
                    | "transformers"
                    | "pytorch"
                    | "endpoints_compatible"
                    | "region:us"
            ) || tl.starts_with("license:")
                || tl.starts_with("arxiv:")
                || tl.starts_with("dataset:")
            {
                continue;
            }
            map_registry_category_or_tag(&tl, &mut facets, &mut mods);
            text_blob.push_str(&tl.replace('_', " "));
            text_blob.push(' ');
        }
    }

    if let Some(card) = detail.get("cardData").and_then(Value::as_object) {
        if base_model.is_none() {
            if let Some(bm) = card.get("base_model").and_then(Value::as_str) {
                if !bm.trim().is_empty() {
                    base_model = Some(bm.trim().to_string());
                }
            } else if let Some(arr) = card.get("base_model").and_then(Value::as_array) {
                if let Some(first) = arr.first().and_then(Value::as_str) {
                    if !first.trim().is_empty() {
                        base_model = Some(first.trim().to_string());
                    }
                }
            }
        }
        if let Some(langs) = card.get("language").and_then(Value::as_array) {
            if langs.len() >= 2 {
                if let Some(fp) = FacetPath::parse("writing/localization/translation") {
                    add_facet(&mut facets, fp);
                }
            }
        }
        for key in ["description", "summary", "model_summary"] {
            if let Some(desc) = card.get(key).and_then(Value::as_str) {
                text_blob.push_str(&desc.to_ascii_lowercase());
                text_blob.push(' ');
            }
        }
    }

    for key in ["description", "summary", "readme_excerpt"] {
        if let Some(desc) = detail.get(key).and_then(Value::as_str) {
            text_blob.push_str(&desc.to_ascii_lowercase());
            text_blob.push(' ');
        }
    }

    harvest_free_text(&text_blob, &mut facets, &mut mods);
    if mods.is_empty() {
        add_mod(&mut mods, Modality::Text);
    }

    finalize_harvest_with_quant(facets, mods, base_model, is_lora, quant_quality)
}

/// Harvest canonical facets and modalities from streaming GGUF header metadata.
pub fn harvest_from_gguf_meta(meta: &GgufModelMeta) -> HarvestedModelFacets {
    let mut facets: Vec<FacetPath> = Vec::new();
    let mut mods: Vec<Modality> = vec![Modality::Text];

    if meta.has_vision_projector {
        add_mod(&mut mods, Modality::ImageIn);
        if let Some(fp) = FacetPath::parse("vision/understanding/vqa") {
            add_facet(&mut facets, fp);
        }
    }
    if meta.chat_template_supports_tools {
        add_mod(&mut mods, Modality::ToolCalling);
    }
    if meta.languages.len() >= 2 {
        if let Some(fp) = FacetPath::parse("writing/localization/translation") {
            add_facet(&mut facets, fp);
        }
    }

    let id_probe = meta
        .general_name
        .as_deref()
        .or(meta.basename.as_deref())
        .unwrap_or("");
    let quant_quality = harvest_unsloth_and_quant_signals(
        id_probe,
        meta.quantized_by.as_deref(),
        &mut facets,
        &mut mods,
    );

    let mut id_blob = String::new();
    for opt in [meta.general_name.as_deref(), meta.basename.as_deref()]
        .into_iter()
        .flatten()
    {
        id_blob.push_str(&opt.to_ascii_lowercase().replace(['/', '_'], " "));
        id_blob.push(' ');
    }
    harvest_model_id_modalities(&id_blob, &mut facets, &mut mods);
    let mut blob = String::new();
    for opt in [
        meta.general_name.as_deref(),
        meta.basename.as_deref(),
        meta.finetune.as_deref(),
        meta.description.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        blob.push_str(&opt.to_ascii_lowercase().replace(['/', '_'], " "));
        blob.push(' ');
    }
    for t in &meta.tags {
        map_registry_category_or_tag(t, &mut facets, &mut mods);
        blob.push_str(&t.to_ascii_lowercase().replace('_', " "));
        blob.push(' ');
    }
    harvest_free_text(&blob, &mut facets, &mut mods);

    let base_model = match (
        meta.base_model_org
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        meta.base_model_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (Some(org), Some(nm)) if !nm.contains('/') => Some(format!("{org}/{nm}")),
        (_, Some(nm)) => Some(nm.to_string()),
        _ => None,
    };

    finalize_harvest_with_quant(facets, mods, base_model, meta.is_adapter, quant_quality)
}

/// Return parsed `FacetPath` list for a configured model.
pub fn effective_model_facets(name: &str, spec: &ModelSpec) -> Vec<FacetPath> {
    harvest_from_model_spec(name, spec)
        .facets
        .into_iter()
        .filter_map(|s| FacetPath::parse(&s))
        .collect()
}

/// Return parsed `Modality` list for a configured model.
pub fn effective_model_modalities(name: &str, spec: &ModelSpec) -> Vec<Modality> {
    harvest_from_model_spec(name, spec)
        .modalities
        .into_iter()
        .filter_map(|s| Modality::parse(&s))
        .collect()
}
