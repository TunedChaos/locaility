// crates/locaility-domain/src/facets/registry_tags.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Multi-registry capability, category, tag, and quantizer normalizers for
//! Hugging Face (`pipeline_tag` + tags), Ollama (`capabilities` + tags/families),
//! OpenRouter (`categories` + `architecture` + `supported_parameters`), and
//! Unsloth / vetted GGUF quantizer naming conventions.

use serde_json::Value;

use super::harvest::{finalize_harvest_with_quant, harvest_free_text, HarvestedModelFacets};
use super::taxonomy::resolve_freeform_facet;
use super::{FacetPath, Modality};

fn push_mod(out: &mut Vec<Modality>, m: Modality) {
    if !out.contains(&m) {
        out.push(m);
    }
}

fn push_facet_str(out: &mut Vec<FacetPath>, raw: &str) {
    if let Some(fp) = FacetPath::parse(raw) {
        if fp.as_str() != "general" && !out.contains(&fp) {
            out.push(fp);
        }
    }
}

/// Map official Hugging Face `pipeline_tag` values (35+ pipelines across NLP,
/// vision, OCR, depth, audio, video, 3D, tabular, and robotics) to modalities and facets.
pub fn map_hf_pipeline(pipeline: &str, facets: &mut Vec<FacetPath>, mods: &mut Vec<Modality>) {
    match pipeline.trim().to_ascii_lowercase().as_str() {
        "text-generation" | "text2text-generation" | "question-answering" | "conversational" => {
            push_mod(mods, Modality::Text);
        }
        "fill-mask" => {
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "code/completion/fim");
        }
        "summarization" => {
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "writing/synthesis/summarization");
        }
        "translation" => {
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "writing/localization/translation");
        }
        "text-classification" | "zero-shot-classification" => {
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "triage");
        }
        "token-classification" => {
            push_mod(mods, Modality::Text);
            push_mod(mods, Modality::StructuredJson);
            push_facet_str(facets, "triage/extract/structured");
        }
        "table-question-answering" | "tabular-classification" | "tabular-regression" => {
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "analytics/tabular/modeling");
        }
        "time-series-forecasting" => {
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "analytics/data/time-series");
        }
        "document-question-answering" | "visual-document-retrieval" => {
            push_mod(mods, Modality::Text);
            push_mod(mods, Modality::ImageIn);
            push_facet_str(facets, "vision/document/ocr-vqa");
        }
        "image-text-to-text"
        | "visual-question-answering"
        | "image-to-text"
        | "image-classification"
        | "zero-shot-image-classification"
        | "object-detection"
        | "image-segmentation" => {
            push_mod(mods, Modality::Text);
            push_mod(mods, Modality::ImageIn);
            push_facet_str(facets, "vision/understanding/vqa");
        }
        "depth-estimation" | "keypoint-detection" | "mask-generation" => {
            push_mod(mods, Modality::ImageIn);
            push_facet_str(facets, "spatial-3d/vision/depth");
        }
        "text-to-image" | "unconditional-image-generation" => {
            push_mod(mods, Modality::ImageOut);
            push_facet_str(facets, "art-2d/raster/illustration");
        }
        "image-to-image" => {
            push_mod(mods, Modality::ImageIn);
            push_mod(mods, Modality::ImageOut);
            push_facet_str(facets, "art-2d/editing/inpaint");
        }
        "automatic-speech-recognition" => {
            push_mod(mods, Modality::AudioIn);
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "audio/speech/stt");
        }
        "audio-text-to-text"
        | "audio-classification"
        | "zero-shot-audio-classification"
        | "voice-activity-detection" => {
            push_mod(mods, Modality::AudioIn);
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "audio/understanding/chat");
        }
        "text-to-speech" => {
            push_mod(mods, Modality::AudioOut);
            push_facet_str(facets, "audio/speech/tts");
        }
        "text-to-audio" => {
            push_mod(mods, Modality::AudioOut);
            push_facet_str(facets, "music/waveform/generation");
        }
        "audio-to-audio" => {
            push_mod(mods, Modality::AudioIn);
            push_mod(mods, Modality::AudioOut);
            push_facet_str(facets, "audio/processing/stems");
        }
        "video-text-to-text" | "video-classification" => {
            push_mod(mods, Modality::VideoIn);
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "video/understanding/vqa");
        }
        "text-to-video" | "image-to-video" => {
            push_mod(mods, Modality::VideoOut);
            push_facet_str(facets, "video/generative/clip");
        }
        "image-to-3d" | "text-to-3d" => {
            push_mod(mods, Modality::Mesh3dOut);
            push_facet_str(facets, "spatial-3d/mesh/generation");
        }
        "feature-extraction" | "sentence-similarity" => {
            push_mod(mods, Modality::Embeddings);
            push_facet_str(facets, "retrieval/embeddings/vector");
        }
        "text-ranking" => {
            push_mod(mods, Modality::Rerank);
        }
        "robotics" | "reinforcement-learning" => {
            push_mod(mods, Modality::Text);
            push_mod(mods, Modality::ToolCalling);
            push_facet_str(facets, "control/hardware/robotics");
        }
        "graph-ml" => {
            push_mod(mods, Modality::Text);
            push_facet_str(facets, "research/science/domain");
        }
        "any-to-any" => {
            push_mod(mods, Modality::Text);
            push_mod(mods, Modality::ImageIn);
            push_mod(mods, Modality::AudioIn);
            push_facet_str(facets, "multimodal/omni/any-to-any");
        }
        _ => {}
    }
}

/// Map normalized registry/community tags, Ollama badges, and OpenRouter category
/// slugs into canonical `FacetPath`s and `Modality` contracts.
pub fn map_registry_category_or_tag(
    raw_token: &str,
    facets: &mut Vec<FacetPath>,
    mods: &mut Vec<Modality>,
) {
    let tok = raw_token.trim().to_ascii_lowercase().replace('_', "-");
    match tok.as_str() {
        // OpenRouter categories + Ollama / HF high-signal tags
        "programming" | "code" | "coding" | "software-engineering" => {
            push_facet_str(facets, "code");
        }
        "insert" | "fim" | "fill-in-the-middle" | "code-completion" => {
            push_facet_str(facets, "code/completion/fim");
        }
        "text-to-sql" | "sql" => {
            push_facet_str(facets, "code/query/sql");
        }
        "cybersecurity" | "security" | "vulnerability" => {
            push_facet_str(facets, "code/security/audit");
        }
        "judge" | "reward-model" | "prm" | "orm" | "llm-as-a-judge" => {
            push_facet_str(facets, "code/review/judge");
        }
        "guardrail" | "moderation" | "safety" | "content-safety" | "llama-guard" => {
            push_facet_str(facets, "safety/moderation/guardrail");
        }
        "roleplay" | "character" | "conversational-roleplay" => {
            push_facet_str(facets, "writing/dialogue/roleplay");
        }
        "creative-writing" | "storywriting" | "fiction" => {
            push_facet_str(facets, "writing/creative/fiction");
        }
        "marketing" | "marketing/seo" | "seo" | "customer-support" => {
            push_facet_str(facets, "writing/commercial/seo-marketing");
        }
        "copywriting" => {
            push_facet_str(facets, "writing/commercial/copywriting");
        }
        "summarization" => {
            push_facet_str(facets, "writing/synthesis/summarization");
        }
        "translation" | "multilingual" | "i18n" => {
            push_facet_str(facets, "writing/localization/translation");
        }
        "legal" | "law" | "compliance" => {
            push_facet_str(facets, "business/legal/compliance");
        }
        "finance" | "financial" | "fintech" | "economics" => {
            push_facet_str(facets, "business/finance/modeling");
        }
        "accounting" | "bookkeeping" | "tax" | "gaap" | "ifrs" => {
            push_facet_str(facets, "business/accounting/reconciliation");
        }
        "health" | "medical" | "clinical" | "biomedical" | "healthcare" | "medicine" => {
            push_facet_str(facets, "research/medical/clinical");
        }
        "science" | "biology" | "chemistry" | "physics" | "climate" | "bioinformatics" => {
            push_facet_str(facets, "research/science/domain");
        }
        "math" | "mathematics" | "theorem-proving" => {
            push_facet_str(facets, "research/math/symbolic");
        }
        "thinking" | "reasoning" | "cot" | "chain-of-thought" => {
            push_facet_str(facets, "research/synthesis/literature");
        }
        "academia" | "trivia" | "education" | "tutoring" => {
            push_facet_str(facets, "research/education/tutoring");
        }
        "data-analysis" | "analytics" | "statistics" => {
            push_facet_str(facets, "analytics/data/statistics");
        }
        "tabular" | "spreadsheet" => {
            push_facet_str(facets, "analytics/tabular/modeling");
        }
        "tools" | "tool-use" | "tool-calling" | "function-calling" | "mcp" | "agent" | "agents" => {
            push_mod(mods, Modality::ToolCalling);
        }
        "structured-outputs" | "json-mode" | "json-schema" => {
            push_mod(mods, Modality::StructuredJson);
        }
        "vision" | "vlm" | "multimodal" => {
            push_mod(mods, Modality::ImageIn);
            push_facet_str(facets, "vision/understanding/vqa");
        }
        "ocr" | "docvqa" | "document-ai" => {
            push_mod(mods, Modality::ImageIn);
            push_facet_str(facets, "vision/document/ocr-vqa");
        }
        "gui" | "computer-use" | "gui-grounding" | "desktop-control" => {
            push_mod(mods, Modality::ImageIn);
            push_mod(mods, Modality::GuiGrounding);
            push_mod(mods, Modality::ToolCalling);
            push_facet_str(facets, "control/gui/desktop");
        }
        "browser-use" | "web-agent" => {
            push_mod(mods, Modality::ToolCalling);
            push_facet_str(facets, "control/gui/browser");
        }
        "robotics" | "ros2" => {
            push_mod(mods, Modality::ToolCalling);
            push_facet_str(facets, "control/hardware/robotics");
        }
        "vla" | "openvla" | "vision-language-action" => {
            push_mod(mods, Modality::ImageIn);
            push_mod(mods, Modality::ActionOut);
            push_facet_str(facets, "control/hardware/vla");
        }
        "point-cloud" | "3d-understanding" | "pointllm" | "shapellm" => {
            push_mod(mods, Modality::Mesh3dIn);
            push_facet_str(facets, "spatial-3d/understanding/point-cloud");
        }
        "embedding" | "embeddings" | "rag" => {
            push_mod(mods, Modality::Embeddings);
            push_facet_str(facets, "retrieval/embeddings/vector");
        }
        "rerank" | "reranker" => {
            push_mod(mods, Modality::Rerank);
        }
        "audio" | "speech" => {
            push_mod(mods, Modality::AudioIn);
            push_facet_str(facets, "audio/understanding/chat");
        }
        "music" => {
            push_facet_str(facets, "music/symbolic/composition");
        }
        "video" => {
            push_mod(mods, Modality::VideoIn);
            push_facet_str(facets, "video/understanding/vqa");
        }
        "3d" | "openusd" | "blender" => {
            push_facet_str(facets, "spatial-3d/scene/openusd");
        }
        "omni" => {
            push_mod(mods, Modality::ImageIn);
            push_mod(mods, Modality::AudioIn);
            push_facet_str(facets, "multimodal/omni/any-to-any");
        }
        _ => {
            if let Some(m) = Modality::parse(&tok) {
                push_mod(mods, m);
            }
            if let Some((fp, _)) = resolve_freeform_facet(&tok) {
                if !fp.as_str().starts_with("specialty/") && !facets.contains(&fp) {
                    facets.push(fp);
                }
            }
        }
    }
}

/// Detect Unsloth / vetted quantizer model-family suffixes and quantization tier
/// (`"unsloth_dynamic_2"`, `"imatrix"`, `"ternary_bitnet"`, `"fp16_bf16"`).
pub fn harvest_unsloth_and_quant_signals(
    identifier: &str,
    quantized_by: Option<&str>,
    facets: &mut Vec<FacetPath>,
    mods: &mut Vec<Modality>,
) -> Option<String> {
    let low = identifier.to_ascii_lowercase();
    let qb_low = quantized_by.unwrap_or("").to_ascii_lowercase();

    // Family suffix signals common across Unsloth, Qwen, Llama, Gemma, DeepSeek, Mistral
    if low.contains("-coder") || low.contains("codestral") || low.contains("devstral") {
        push_facet_str(facets, "code");
    }
    if low.contains("-math") || low.contains("mathstral") {
        push_facet_str(facets, "research/math/symbolic");
    }
    if low.contains("-r1")
        || low.contains("-thinking")
        || low.contains("qwq")
        || low.contains("-reasoning")
    {
        push_facet_str(facets, "research/synthesis/literature");
    }
    if low.contains("-ocr") || low.contains("got-ocr") || low.contains("olmocr") {
        push_mod(mods, Modality::ImageIn);
        push_facet_str(facets, "vision/document/ocr-vqa");
    }
    if low.contains("-omni") || low.contains("minicpm-o") {
        push_mod(mods, Modality::ImageIn);
        push_mod(mods, Modality::AudioIn);
        push_facet_str(facets, "multimodal/omni/any-to-any");
    }
    if low.contains("ui-tars")
        || low.contains("os-atlas")
        || low.contains("showui")
        || low.contains("holo1")
    {
        push_mod(mods, Modality::ImageIn);
        push_mod(mods, Modality::GuiGrounding);
        push_mod(mods, Modality::ToolCalling);
        push_facet_str(facets, "control/gui/desktop");
    }
    if low.contains("-med")
        || low.contains("medgemma")
        || low.contains("biomed")
        || low.contains("clinical")
    {
        push_facet_str(facets, "research/medical/clinical");
    }
    if low.contains("text2sql") || low.contains("xiyansql") || low.contains("sqlcoder") {
        push_facet_str(facets, "code/query/sql");
    }
    if low.contains("llama-guard")
        || low.contains("llamaguard")
        || low.contains("shieldgemma")
        || low.contains("prompt-guard")
    {
        push_facet_str(facets, "safety/moderation/guardrail");
    }
    if low.contains("-prm") || low.contains("-reward") || low.contains("-judge") {
        push_facet_str(facets, "code/review/judge");
    }

    // Quantization quality tier
    if low.contains("ud-q")
        || low.contains("ud-iq")
        || low.contains("unsloth-dynamic")
        || ((low.starts_with("unsloth/") || qb_low.contains("unsloth")) && low.contains("ud_"))
    {
        Some("unsloth_dynamic_2".to_string())
    } else if low.contains("bitnet") || low.contains("tq1_0") || low.contains("1.58bit") {
        Some("ternary_bitnet".to_string())
    } else if low.contains("bf16") || low.contains("fp16") || low.ends_with(":f16") {
        Some("fp16_bf16".to_string())
    } else if low.contains("imatrix") || qb_low.contains("bartowski") || low.starts_with("unsloth/")
    {
        Some("imatrix".to_string())
    } else {
        None
    }
}

/// Harvest facets and modalities from an Ollama `/api/tags` or library catalog object.
pub fn harvest_from_ollama_entry(entry: &Value) -> HarvestedModelFacets {
    let mut facets: Vec<FacetPath> = Vec::new();
    let mut mods: Vec<Modality> = vec![Modality::Text];

    let name = entry
        .get("name")
        .or_else(|| entry.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let quant_quality = harvest_unsloth_and_quant_signals(name, None, &mut facets, &mut mods);

    for arr_key in ["capabilities", "tags", "badges"] {
        if let Some(arr) = entry.get(arr_key).and_then(Value::as_array) {
            for t in arr.iter().filter_map(Value::as_str) {
                map_registry_category_or_tag(t, &mut facets, &mut mods);
            }
        }
    }
    if let Some(details) = entry.get("details").and_then(Value::as_object) {
        if let Some(fam) = details.get("family").and_then(Value::as_str) {
            if fam.contains("clip") || fam.contains("vl") || fam.contains("mllama") {
                push_mod(&mut mods, Modality::ImageIn);
                push_facet_str(&mut facets, "vision/understanding/vqa");
            }
        }
        if let Some(fams) = details.get("families").and_then(Value::as_array) {
            for fam in fams.iter().filter_map(Value::as_str) {
                if fam.contains("clip") || fam.contains("vl") || fam.contains("vision") {
                    push_mod(&mut mods, Modality::ImageIn);
                    push_facet_str(&mut facets, "vision/understanding/vqa");
                }
            }
        }
    }

    let id_low = name.to_ascii_lowercase().replace(['/', '_', ':'], " ");
    super::harvest::harvest_model_id_modalities(&id_low, &mut facets, &mut mods);
    let mut blob = id_low;
    if let Some(desc) = entry.get("description").and_then(Value::as_str) {
        blob.push(' ');
        blob.push_str(&desc.to_ascii_lowercase());
    }
    harvest_free_text(&blob, &mut facets, &mut mods);

    finalize_harvest_with_quant(facets, mods, None, false, quant_quality)
}

/// Harvest facets and modalities from an OpenRouter `/api/v1/models` object
/// (`categories`, `category`, `architecture`, `supported_parameters`, `description`).
pub fn harvest_from_openrouter_entry(entry: &Value) -> HarvestedModelFacets {
    let mut facets: Vec<FacetPath> = Vec::new();
    let mut mods: Vec<Modality> = vec![Modality::Text];

    let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
    let _ = harvest_unsloth_and_quant_signals(id, None, &mut facets, &mut mods);

    if let Some(cat) = entry.get("category").and_then(Value::as_str) {
        map_registry_category_or_tag(cat, &mut facets, &mut mods);
    }
    if let Some(cats) = entry.get("categories").and_then(Value::as_array) {
        for c in cats.iter().filter_map(Value::as_str) {
            map_registry_category_or_tag(c, &mut facets, &mut mods);
        }
    }

    if let Some(arch) = entry.get("architecture").and_then(Value::as_object) {
        if let Some(mod_str) = arch.get("modality").and_then(Value::as_str) {
            let ml = mod_str.to_ascii_lowercase();
            let (ins, outs) = ml.split_once("->").unwrap_or((ml.as_str(), "text"));
            if ins.contains("image") {
                push_mod(&mut mods, Modality::ImageIn);
                push_facet_str(&mut facets, "vision/understanding/vqa");
            }
            if ins.contains("audio") {
                push_mod(&mut mods, Modality::AudioIn);
                push_facet_str(&mut facets, "audio/understanding/chat");
            }
            if ins.contains("video") {
                push_mod(&mut mods, Modality::VideoIn);
                push_facet_str(&mut facets, "video/understanding/vqa");
            }
            if outs.contains("image") {
                push_mod(&mut mods, Modality::ImageOut);
                push_facet_str(&mut facets, "art-2d/raster/illustration");
            }
            if outs.contains("audio") {
                push_mod(&mut mods, Modality::AudioOut);
            }
        }
        if let Some(in_mods) = arch.get("input_modalities").and_then(Value::as_array) {
            for im in in_mods.iter().filter_map(Value::as_str) {
                match im.to_ascii_lowercase().as_str() {
                    "image" => {
                        push_mod(&mut mods, Modality::ImageIn);
                        push_facet_str(&mut facets, "vision/understanding/vqa");
                    }
                    "audio" => {
                        push_mod(&mut mods, Modality::AudioIn);
                        push_facet_str(&mut facets, "audio/understanding/chat");
                    }
                    "video" => {
                        push_mod(&mut mods, Modality::VideoIn);
                        push_facet_str(&mut facets, "video/understanding/vqa");
                    }
                    "3d" | "mesh" | "point_cloud" => {
                        push_mod(&mut mods, Modality::Mesh3dIn);
                        push_facet_str(&mut facets, "spatial-3d/understanding/point-cloud");
                    }
                    _ => {}
                }
            }
        }
        if let Some(out_mods) = arch.get("output_modalities").and_then(Value::as_array) {
            for om in out_mods.iter().filter_map(Value::as_str) {
                match om.to_ascii_lowercase().as_str() {
                    "image" => {
                        push_mod(&mut mods, Modality::ImageOut);
                        push_facet_str(&mut facets, "art-2d/raster/illustration");
                    }
                    "audio" => push_mod(&mut mods, Modality::AudioOut),
                    "video" => {
                        push_mod(&mut mods, Modality::VideoOut);
                        push_facet_str(&mut facets, "video/generative/clip");
                    }
                    "3d" | "mesh" => {
                        push_mod(&mut mods, Modality::Mesh3dOut);
                        push_facet_str(&mut facets, "spatial-3d/mesh/generation");
                    }
                    "action" => {
                        push_mod(&mut mods, Modality::ActionOut);
                        push_facet_str(&mut facets, "control/hardware/vla");
                    }
                    "embeddings" => {
                        push_mod(&mut mods, Modality::Embeddings);
                        push_facet_str(&mut facets, "retrieval/embeddings/vector");
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(params) = entry.get("supported_parameters").and_then(Value::as_array) {
        for p in params.iter().filter_map(Value::as_str) {
            match p.to_ascii_lowercase().as_str() {
                "tools" | "tool_choice" => push_mod(&mut mods, Modality::ToolCalling),
                "structured_outputs" | "response_format" => {
                    push_mod(&mut mods, Modality::StructuredJson);
                }
                "reasoning" | "include_reasoning" => {
                    push_facet_str(&mut facets, "research/synthesis/literature");
                }
                _ => {}
            }
        }
    }

    let has_explicit_arch = entry
        .get("architecture")
        .and_then(Value::as_object)
        .is_some_and(|a| {
            a.contains_key("modality")
                || a.contains_key("input_modalities")
                || a.contains_key("output_modalities")
        });
    let id_low = id.to_ascii_lowercase().replace(['/', '_', ':'], " ");
    if !has_explicit_arch {
        super::harvest::harvest_model_id_modalities(&id_low, &mut facets, &mut mods);
    }
    let mut blob = id_low;
    if let Some(name) = entry.get("name").and_then(Value::as_str) {
        blob.push(' ');
        blob.push_str(&name.to_ascii_lowercase());
    }
    if let Some(desc) = entry.get("description").and_then(Value::as_str) {
        blob.push(' ');
        blob.push_str(&desc.to_ascii_lowercase());
    }
    harvest_free_text(&blob, &mut facets, &mut mods);

    finalize_harvest_with_quant(facets, mods, None, false, None)
}
