// crates/locaility-domain/src/facets/extract.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic hierarchical facet, modality, and companion-bridge extraction
//! from prompts, code fences, file extensions, MCP tool schemas, and
//! OpenAI/Anthropic/Responses payloads.

use serde::Serialize;
use serde_json::Value;

use super::catalog::{live_facet_catalog_arc, FacetCatalogEntry};
use super::taxonomy::{
    contains_token_phrase, lookup_catalog_facet, resolve_freeform_facet_with_catalog,
};
use super::{FacetPath, Modality};
use crate::selector::Tier;

/// Facet, modality, and companion-bridge classification extracted from a request or prompt.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RequestFacetAnalysis {
    pub primary_facet: FacetPath,
    pub secondary_facets: Vec<FacetPath>,
    pub required_modalities: Vec<Modality>,
    /// True when the request carries actual multimodal/binary blocks (e.g. `image_url`
    /// or `input_audio`) or targets a dedicated media/embedding endpoint, so models
    /// lacking those modalities must be hard-filtered rather than softly deprioritized.
    pub strict_modality_gate: bool,
    pub suggested_tier: Option<Tier>,
    #[serde(default)]
    pub bridge_hints: Vec<String>,
    #[serde(default)]
    pub prefers_vlm_critic: bool,
}

fn push_unique_mod(list: &mut Vec<Modality>, m: Modality) {
    if !list.contains(&m) {
        list.push(m);
    }
}

fn push_unique_facet(list: &mut Vec<FacetPath>, fp: FacetPath) {
    if !list.contains(&fp) {
        list.push(fp);
    }
}

fn push_unique_str(list: &mut Vec<String>, val: &str) {
    if !val.is_empty() && !list.iter().any(|s| s == val) {
        list.push(val.to_string());
    }
}

fn contains_code_fence(haystack_lower: &str, fence_lang: &str) -> bool {
    if fence_lang.is_empty() {
        return false;
    }
    let pattern = format!("```{fence_lang}");
    let hb = haystack_lower.as_bytes();
    let pb = pattern.as_bytes();
    let mut start = 0;
    while let Some(offset) = haystack_lower[start..].find(&pattern) {
        let idx = start + offset;
        let end = idx + pb.len();
        let right_ok = end == hb.len() || {
            let ch = hb[end];
            !ch.is_ascii_alphanumeric() && ch != b'+' && ch != b'#' && ch != b'-' && ch != b'_'
        };
        if right_ok {
            return true;
        }
        start = idx + 3;
        if start >= hb.len() {
            break;
        }
    }
    false
}

fn token_looks_like_url_host(haystack_lower: &str, dot_idx: usize) -> bool {
    let hb = haystack_lower.as_bytes();
    let mut tok_start = dot_idx;
    while tok_start > 0 && !hb[tok_start - 1].is_ascii_whitespace() {
        tok_start -= 1;
    }
    let prefix = &haystack_lower[tok_start..dot_idx];
    prefix.starts_with("http://") || prefix.starts_with("https://") || prefix.starts_with("www.")
}

const AMBIGUOUS_SHORT_EXTS: &[&str] = &[
    ".ms", ".ma", ".mb", ".s", ".c", ".r", ".h", ".m", ".ly", ".pl", ".nc", ".sp",
];

fn token_has_explicit_filename_context(
    haystack_lower: &str,
    dot_idx: usize,
    end_idx: usize,
) -> bool {
    let hb = haystack_lower.as_bytes();
    let mut tok_start = dot_idx;
    let mut saw_path_sep = false;
    while tok_start > 0 && !hb[tok_start - 1].is_ascii_whitespace() {
        let prev = hb[tok_start - 1];
        if prev == b'/' || prev == b'\\' {
            saw_path_sep = true;
        }
        if matches!(prev, b'`' | b'"' | b'\'' | b'(' | b'[' | b'{') {
            break;
        }
        tok_start -= 1;
    }
    if saw_path_sep {
        return true;
    }
    let left_delim = tok_start > 0 && matches!(hb[tok_start - 1], b'`' | b'"' | b'\'');
    let right_delim = end_idx < hb.len() && matches!(hb[end_idx], b'`' | b'"' | b'\'');
    left_delim && right_delim
}

fn contains_file_extension(haystack_lower: &str, ext: &str, corroborated: bool) -> bool {
    if ext.len() < 2 || !ext.starts_with('.') || ext.len() > haystack_lower.len() {
        return false;
    }
    let is_ambiguous_short = AMBIGUOUS_SHORT_EXTS.contains(&ext);
    let hb = haystack_lower.as_bytes();
    let eb = ext.as_bytes();
    let mut start = 0;
    while let Some(offset) = haystack_lower[start..].find(ext) {
        let idx = start + offset;
        let end = idx + eb.len();
        let right_ok = end == hb.len() || {
            let ch = hb[end];
            !ch.is_ascii_alphanumeric() && ch != b'_' && ch != b'/' && ch != b'.'
        };
        if right_ok {
            let has_filename_stem = idx > 0
                && (hb[idx - 1].is_ascii_alphanumeric()
                    || hb[idx - 1] == b'_'
                    || hb[idx - 1] == b'-')
                && !token_looks_like_url_host(haystack_lower, idx);
            let standalone_long_ext =
                ext.len() >= 4 && (idx == 0 || !hb[idx - 1].is_ascii_alphanumeric());
            let short_ctx_ok = !is_ambiguous_short
                || corroborated
                || token_has_explicit_filename_context(haystack_lower, idx, end);
            if (has_filename_stem || standalone_long_ext) && short_ctx_ok {
                return true;
            }
        }
        start = idx + 1;
        if start >= hb.len() {
            break;
        }
    }
    false
}

fn populate_execution_hints(analysis: &mut RequestFacetAnalysis, catalog: &[FacetCatalogEntry]) {
    analysis.bridge_hints.clear();
    if let Some(primary_entry) = lookup_catalog_facet(analysis.primary_facet.as_str(), catalog) {
        for b in &primary_entry.execution_needs.companion_bridges {
            push_unique_str(&mut analysis.bridge_hints, b);
        }
        if primary_entry.execution_needs.prefers_vlm_critic {
            analysis.prefers_vlm_critic = true;
        }
        for &m in &primary_entry.required_modalities {
            push_unique_mod(&mut analysis.required_modalities, m);
        }
        if analysis.suggested_tier.is_none() {
            analysis.suggested_tier = Some(primary_entry.default_tier);
        }
    }
    for sec in &analysis.secondary_facets {
        if let Some(sec_entry) = lookup_catalog_facet(sec.as_str(), catalog) {
            for b in &sec_entry.execution_needs.companion_bridges {
                push_unique_str(&mut analysis.bridge_hints, b);
            }
            if sec_entry.execution_needs.prefers_vlm_critic {
                analysis.prefers_vlm_critic = true;
            }
        }
    }
}

/// Extract hierarchical capability facets and required modalities against an explicit catalog.
pub fn extract_prompt_facets_with_catalog(
    prompt: &str,
    system: Option<&str>,
    facet_or_task_hint: Option<&str>,
    catalog: &[FacetCatalogEntry],
) -> RequestFacetAnalysis {
    let mut mods = vec![Modality::Text];
    let mut candidates: Vec<(FacetPath, bool, usize, Option<Tier>)> = Vec::new();

    // 1. Explicit facet or task hint takes highest priority when non-generic.
    if let Some(hint) = facet_or_task_hint.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((fp, seed)) = resolve_freeform_facet_with_catalog(hint, catalog) {
            if fp.as_str() != "general" {
                if let Some(s) = seed {
                    for &m in &s.required_modalities {
                        push_unique_mod(&mut mods, m);
                    }
                }
                candidates.push((fp, true, 1_000, seed.map(|s| s.default_tier)));
            }
        }
    }

    let mut combined = String::new();
    if let Some(sys) = system {
        combined.push_str(sys);
        combined.push('\n');
    }
    combined.push_str(prompt);
    let lower = combined.to_ascii_lowercase();

    // 2. OpenUSD inline stage header detection (`#usda 1.0`, `def Xform`, `over "Prim"`).
    if lower.contains("#usda ")
        || (lower.contains("def xform ") && lower.contains("prepend references"))
    {
        if let Some(fp) = FacetPath::parse("spatial-3d/scene/openusd") {
            candidates.push((fp, true, 650, Some(Tier::Large)));
        }
    }

    // 3. Scan declarative catalog for code fences, file extensions, and unambiguous aliases.
    for entry in catalog {
        let Some(fp) = FacetPath::parse(&entry.path) else {
            continue;
        };
        let mut entry_score = 0usize;

        if lower.contains("```")
            && entry
                .code_fences
                .iter()
                .any(|f| contains_code_fence(&lower, f))
        {
            entry_score = entry_score.max(620);
        }

        let mut matched_len = 0usize;
        let mut hit_count = 0usize;
        for alias in &entry.aliases {
            if contains_token_phrase(&lower, alias) {
                hit_count += 1;
                matched_len = matched_len.max(alias.len());
            }
        }

        if lower.contains('.')
            && entry
                .file_extensions
                .iter()
                .any(|ext| contains_file_extension(&lower, ext, entry_score > 0 || hit_count > 0))
        {
            entry_score = entry_score.max(560);
        }

        if hit_count > 0 {
            let depth_bonus = fp.depth() * 40;
            let alias_score = 100 + depth_bonus + matched_len * 8 + hit_count * 15;
            entry_score = if entry_score > 0 {
                entry_score + hit_count * 20 + matched_len * 2
            } else {
                alias_score
            };
        }

        if entry_score > 0 {
            let text_capable = entry.required_modalities.contains(&Modality::Text);
            candidates.push((fp, text_capable, entry_score, Some(entry.default_tier)));
        }
    }

    let any_text_candidate = candidates.iter().any(|(_, text_ok, _, _)| *text_ok);
    candidates.sort_by(|a, b| {
        let a_pri = !any_text_candidate || a.1;
        let b_pri = !any_text_candidate || b.1;
        b_pri
            .cmp(&a_pri)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.0.depth().cmp(&a.0.depth()))
    });

    let (primary, suggested_tier) = match candidates.first() {
        Some((fp, _, _, tier)) => (fp.clone(), *tier),
        None => (FacetPath::parse("general").expect("general facet"), None),
    };

    let mut secondary = Vec::new();
    for (fp, _, _, _) in candidates.into_iter().skip(1) {
        if fp != primary && secondary.len() < 4 {
            push_unique_facet(&mut secondary, fp);
        }
    }

    let mut analysis = RequestFacetAnalysis {
        primary_facet: primary,
        secondary_facets: secondary,
        required_modalities: mods,
        strict_modality_gate: false,
        suggested_tier,
        bridge_hints: Vec::new(),
        prefers_vlm_critic: false,
    };
    populate_execution_hints(&mut analysis, catalog);
    analysis.strict_modality_gate = analysis
        .required_modalities
        .iter()
        .copied()
        .any(Modality::is_hard_media_gate)
        && facet_or_task_hint.is_some();
    analysis
}

/// Extract hierarchical capability facets and required modalities from plain prompt text.
pub fn extract_prompt_facets(
    prompt: &str,
    system: Option<&str>,
    facet_or_task_hint: Option<&str>,
) -> RequestFacetAnalysis {
    let cat = live_facet_catalog_arc();
    extract_prompt_facets_with_catalog(prompt, system, facet_or_task_hint, &cat)
}

fn scan_content_modalities(val: &Value, mods: &mut Vec<Modality>, strict: &mut bool) {
    match val {
        Value::Array(items) => {
            for item in items {
                scan_content_modalities(item, mods, strict);
            }
        }
        Value::Object(map) => {
            if let Some(ty) = map.get("type").and_then(Value::as_str) {
                match ty {
                    "image_url" | "input_image" | "image" => {
                        push_unique_mod(mods, Modality::ImageIn);
                        *strict = true;
                    }
                    "input_audio" | "audio" | "audio_url" => {
                        push_unique_mod(mods, Modality::AudioIn);
                        *strict = true;
                    }
                    "video_url" | "input_video" | "video" => {
                        push_unique_mod(mods, Modality::VideoIn);
                        *strict = true;
                    }
                    "mesh_url" | "input_mesh" | "mesh_3d" | "point_cloud" => {
                        push_unique_mod(mods, Modality::Mesh3dIn);
                        *strict = true;
                    }
                    _ => {}
                }
            }
            if map.contains_key("image_url") {
                push_unique_mod(mods, Modality::ImageIn);
                *strict = true;
            }
            if map.contains_key("input_audio") {
                push_unique_mod(mods, Modality::AudioIn);
                *strict = true;
            }
            if map.contains_key("mesh_url") || map.contains_key("point_cloud") {
                push_unique_mod(mods, Modality::Mesh3dIn);
                *strict = true;
            }
            if let Some(c) = map.get("content") {
                scan_content_modalities(c, mods, strict);
            }
        }
        _ => {}
    }
}

fn detect_tool_facets(body: &Value, catalog: &[FacetCatalogEntry]) -> (bool, Vec<FacetPath>) {
    let Some(tools) = body.get("tools").and_then(Value::as_array) else {
        return (false, Vec::new());
    };
    if tools.is_empty() {
        return (false, Vec::new());
    }
    let mut tool_names: Vec<String> = Vec::with_capacity(tools.len());
    for t in tools {
        let name = t
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .or_else(|| t.get("name").and_then(Value::as_str))
            .unwrap_or("");
        if !name.is_empty() {
            tool_names.push(name.to_ascii_lowercase());
        }
    }
    let mut facets = Vec::new();
    for entry in catalog {
        if entry.tool_prefixes.is_empty() {
            continue;
        }
        let matched = entry.tool_prefixes.iter().any(|pref| {
            tool_names
                .iter()
                .any(|tn| tn.starts_with(pref) || tn.contains(pref))
        });
        if matched {
            if let Some(fp) = FacetPath::parse(&entry.path) {
                push_unique_facet(&mut facets, fp);
            }
        }
    }
    (true, facets)
}

/// Extract hierarchical facets and required modalities from a full JSON request body
/// (OpenAI chat/responses, Anthropic `/v1/messages`, embeddings, media, and MCP tool payloads).
pub fn extract_request_facets(
    body: &Value,
    prompt_text: &str,
    system_text: Option<&str>,
    facet_or_task_hint: Option<&str>,
) -> RequestFacetAnalysis {
    let catalog = live_facet_catalog_arc();
    let mut analysis =
        extract_prompt_facets_with_catalog(prompt_text, system_text, facet_or_task_hint, &catalog);
    let mut strict = analysis.strict_modality_gate;

    if let Some(media_tok) = body
        .get("__locaility_media_modality")
        .and_then(Value::as_str)
        .and_then(Modality::parse)
    {
        analysis.required_modalities = vec![media_tok];
        strict = true;
        let default_facet = match media_tok {
            Modality::ImageOut => Some("art-2d/raster/illustration"),
            Modality::AudioIn => Some("audio/speech/stt"),
            Modality::AudioOut => Some("audio/speech/tts"),
            Modality::VideoOut => Some("video/generative/clip"),
            Modality::Mesh3dOut => Some("spatial-3d/mesh/generation"),
            Modality::ActionOut => Some("control/hardware/vla"),
            _ => None,
        };
        if let Some(df) = default_facet {
            let keep_specific = match media_tok {
                Modality::ImageOut => analysis.primary_facet.root_domain() == "art-2d",
                Modality::AudioOut => {
                    matches!(analysis.primary_facet.root_domain(), "audio" | "music")
                }
                Modality::Mesh3dOut => analysis
                    .primary_facet
                    .as_str()
                    .starts_with("spatial-3d/mesh"),
                Modality::VideoOut => analysis
                    .primary_facet
                    .as_str()
                    .starts_with("video/generative"),
                _ => false,
            };
            if !keep_specific {
                if let Some(fp) = FacetPath::parse(df) {
                    analysis.primary_facet = fp;
                }
            }
            analysis.suggested_tier =
                super::taxonomy::lookup_seed_facet(analysis.primary_facet.as_str())
                    .map(|s| s.default_tier);
        }
    }

    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for m in messages {
            if let Some(c) = m.get("content") {
                scan_content_modalities(c, &mut analysis.required_modalities, &mut strict);
            }
        }
    }
    if let Some(inp) = body.get("input") {
        scan_content_modalities(inp, &mut analysis.required_modalities, &mut strict);
    }

    if let Some(rf_type) = body
        .get("response_format")
        .and_then(|rf| rf.get("type"))
        .and_then(Value::as_str)
    {
        if matches!(rf_type, "json_object" | "json_schema") {
            push_unique_mod(&mut analysis.required_modalities, Modality::StructuredJson);
        }
    }

    let (has_tools, tool_facets) = detect_tool_facets(body, &catalog);
    if has_tools {
        push_unique_mod(&mut analysis.required_modalities, Modality::ToolCalling);
        for tf in tool_facets {
            if analysis.primary_facet.as_str() == "general"
                || (analysis.primary_facet.as_str() == "code" && tf.root_domain() != "code")
            {
                let prev = std::mem::replace(&mut analysis.primary_facet, tf);
                if prev.as_str() != "general" {
                    push_unique_facet(&mut analysis.secondary_facets, prev);
                }
            } else if tf != analysis.primary_facet {
                push_unique_facet(&mut analysis.secondary_facets, tf);
            }
        }
    }

    // Upgrade generic prompt facet to vision VQA or GUI control when an image block is attached.
    if analysis.required_modalities.contains(&Modality::ImageIn)
        && analysis.primary_facet.as_str() == "general"
    {
        let target = if has_tools {
            "control/gui/desktop"
        } else {
            "vision/understanding/vqa"
        };
        if let Some(fp) = FacetPath::parse(target) {
            analysis.primary_facet = fp;
        }
    }
    if analysis.required_modalities.contains(&Modality::AudioIn)
        && analysis.primary_facet.as_str() == "general"
    {
        if let Some(fp) = FacetPath::parse("audio/speech/stt") {
            analysis.primary_facet = fp;
        }
    }
    if analysis.required_modalities.contains(&Modality::Mesh3dIn)
        && analysis.primary_facet.as_str() == "general"
    {
        if let Some(fp) = FacetPath::parse("spatial-3d/understanding/point-cloud") {
            analysis.primary_facet = fp;
        }
    }

    let saved_mods = analysis.required_modalities.clone();
    populate_execution_hints(&mut analysis, &catalog);
    if body.get("__locaility_media_modality").is_some() {
        analysis.required_modalities = saved_mods;
    }
    analysis.strict_modality_gate = strict;
    analysis
}
