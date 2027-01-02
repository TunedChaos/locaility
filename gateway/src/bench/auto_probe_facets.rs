// gateway/src/bench/auto_probe_facets.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Specialty facet role-to-ontology mapping and cooperative idle micro-probe
//! arm discovery across `rules/bench_suites.json` specialty domains.

use std::path::Path;

use crate::bench::ladder::order_models_ascending;
use crate::config::Config;
use crate::facets::harvest::harvest_from_model_spec;
use crate::facets::{
    facet_affinity_score, model_satisfies_modalities, resolve_freeform_facet, FacetPath, Modality,
};
use crate::scorecard::cache::snapshot_cached;
use crate::scorecard::fingerprint::local_hardware_fingerprint;
use crate::selector::{infer_tier, SlotSnapshot, Tier};

const M_TEXT_ONLY: &[Modality] = &[Modality::Text];
const M_VISION_VQA: &[Modality] = &[Modality::Text, Modality::ImageIn];
const M_AUDIO_IN_ONLY: &[Modality] = &[Modality::AudioIn];
const M_AUDIO_OUT_ONLY: &[Modality] = &[Modality::AudioOut];
const M_IMAGE_OUT_ONLY: &[Modality] = &[Modality::ImageOut];
const M_MESH_3D_OUT_ONLY: &[Modality] = &[Modality::Mesh3dOut];
const M_VIDEO_OUT_ONLY: &[Modality] = &[Modality::VideoOut];

/// Built-in specialty verification roles from `rules/bench_suites.json`:
/// `(suite_role, canonical_facet_path, target_tier)`.
pub const SPECIALTY_BENCH_ROLES: &[(&str, &str, Tier)] = &[
    ("openusd-3d", "spatial-3d/scene/openusd", Tier::Large),
    ("gui-control", "control/gui/desktop", Tier::Medium),
    ("vector-2d", "art-2d/vector/svg", Tier::Medium),
    ("analytics", "analytics/data/statistics", Tier::Medium),
    (
        "accounting",
        "business/accounting/reconciliation",
        Tier::Medium,
    ),
    ("reasoning", "research/math/symbolic", Tier::Large),
    ("code-rust", "code/systems/rust", Tier::Large),
    ("code-typescript", "code/web/typescript", Tier::Large),
    (
        "research-synthesis",
        "research/synthesis/literature",
        Tier::Large,
    ),
    ("vision-vqa", "vision/understanding/vqa", Tier::Medium),
    ("audio-speech", "audio/speech/postprocess", Tier::Medium),
    ("audio-stt", "audio/speech/stt", Tier::Small),
    ("audio-tts", "audio/speech/tts", Tier::Small),
    ("image-gen", "art-2d/raster/illustration", Tier::Medium),
    ("3d-gen", "spatial-3d/mesh/generation", Tier::Medium),
    ("video-gen", "video/generative/clip", Tier::Large),
    ("dcc-3d", "spatial-3d/dcc", Tier::Large),
    ("shaders-render", "spatial-3d/render/shaders", Tier::Large),
    ("cad-eda", "engineering/cad/parametric", Tier::Large),
    ("game-engines", "code/game", Tier::Large),
    (
        "science-gis-quantum",
        "research/science/domain",
        Tier::Large,
    ),
    (
        "systems-security-re",
        "code/security/reverse-engineering",
        Tier::Large,
    ),
    ("office-data", "office/document/automation", Tier::Medium),
];

/// Map a benchmark suite or role identifier (`"openusd-3d"`, `"openusd-3d-v1"`,
/// `"accounting"`, `"code"`, etc.) to its canonical `FacetPath` string.
pub fn bench_role_to_canonical_facet(role: &str) -> Option<String> {
    let trimmed = role.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    let base = trimmed.strip_suffix("-v1").unwrap_or(trimmed.as_str());
    let mapped = match base {
        "triage" => Some("triage".to_string()),
        "writing" => Some("writing".to_string()),
        "code" | "coding" => Some("code".to_string()),
        "reasoning" => Some("research/math/symbolic".to_string()),
        "code-rust" => Some("code/systems/rust".to_string()),
        "code-typescript" => Some("code/web/typescript".to_string()),
        "research-synthesis" => Some("research/synthesis/literature".to_string()),
        "openusd-3d" | "openusd" => Some("spatial-3d/scene/openusd".to_string()),
        "gui-control" | "gui" => Some("control/gui/desktop".to_string()),
        "vector-2d" | "svg" => Some("art-2d/vector/svg".to_string()),
        "analytics" => Some("analytics/data/statistics".to_string()),
        "accounting" => Some("business/accounting/reconciliation".to_string()),
        "vision" | "vqa" | "vision-vqa" => Some("vision/understanding/vqa".to_string()),
        "ocr" => Some("vision/document/ocr-vqa".to_string()),
        "audio-speech" => Some("audio/speech/postprocess".to_string()),
        "audio-stt" => Some("audio/speech/stt".to_string()),
        "audio-tts" => Some("audio/speech/tts".to_string()),
        "image-gen" => Some("art-2d/raster/illustration".to_string()),
        "3d-gen" => Some("spatial-3d/mesh/generation".to_string()),
        "video-gen" => Some("video/generative/clip".to_string()),
        "dcc-3d" => Some("spatial-3d/dcc".to_string()),
        "shaders-render" => Some("spatial-3d/render/shaders".to_string()),
        "cad-eda" => Some("engineering/cad/parametric".to_string()),
        "game-engines" => Some("code/game".to_string()),
        "science-gis-quantum" => Some("research/science/domain".to_string()),
        "systems-security-re" => Some("code/security/reverse-engineering".to_string()),
        "office-data" => Some("office/document/automation".to_string()),
        other => resolve_freeform_facet(other).map(|(fp, _)| fp.as_str().to_string()),
    }?;
    (mapped != "general").then_some(mapped)
}

/// Required input modalities to execute a benchmark suite's verification cases.
pub fn bench_role_required_modalities(role: &str) -> &'static [Modality] {
    let low = role.trim().to_ascii_lowercase();
    let base = low.strip_suffix("-v1").unwrap_or(low.as_str());
    match base {
        "vision" | "vqa" | "ocr" | "vision-vqa" => M_VISION_VQA,
        "audio-stt" => M_AUDIO_IN_ONLY,
        "audio-tts" => M_AUDIO_OUT_ONLY,
        "image-gen" => M_IMAGE_OUT_ONLY,
        "3d-gen" => M_MESH_3D_OUT_ONLY,
        "video-gen" => M_VIDEO_OUT_ONLY,
        _ => M_TEXT_ONLY,
    }
}

pub(crate) fn runtime_matches_specialty_role(runtime: Option<&str>, role: &str) -> bool {
    let low = role.trim().to_ascii_lowercase();
    let base = low.strip_suffix("-v1").unwrap_or(low.as_str());
    match runtime.and_then(crate::runtime::engines::canonical_runtime) {
        Some("whispercpp") => base == "audio-stt",
        Some("piper") => base == "audio-tts",
        Some("sdcpp") => base == "image-gen",
        Some("tool_venv") => matches!(base, "3d-gen" | "video-gen"),
        _ => !matches!(base, "audio-stt" | "audio-tts" | "image-gen"),
    }
}

/// `(model_name, suite_role, canonical_facet, target_tier)`.
pub type SpecialtyProbeArm = (String, String, String, Tier);

/// Discover `(calibrated_count, total_specialty_arms, uncalibrated_quads)` across
/// installed models and [`SPECIALTY_BENCH_ROLES`]. Each uncalibrated item is
/// `(model_name, suite_role, canonical_facet, target_tier)`.
///
/// Prioritizes:
/// 1. Already-warm models in VRAM/RAM (`0` swap cost).
/// 2. Models with positive harvested facet affinity (`> 0.0`) for the specialty.
/// 3. Capable `Medium`/`Large` models ordered ascending by memory footprint.
///
/// Skips `Small`-tier triage-only models unless they explicitly declare affinity
/// for that specialty, and enforces modality gates for vision/OCR suites.
pub fn find_uncalibrated_specialty_arms(
    cfg: &Config,
    slots: &[SlotSnapshot],
    state_dir: &Path,
) -> (usize, usize, Vec<SpecialtyProbeArm>) {
    let installed_names: Vec<String> = cfg
        .models
        .iter()
        .filter(|(_, m)| {
            cfg.runtime == "static" || m.url.is_some() || crate::runtime::is_downloaded(m)
        })
        .map(|(n, _)| n.clone())
        .collect();
    if installed_names.is_empty() {
        return (0, 0, Vec::new());
    }

    let asc = order_models_ascending(cfg, slots, &installed_names);
    let sc_snap = snapshot_cached(state_dir).ok().flatten();
    let hw_fp = local_hardware_fingerprint(cfg, slots);
    let fp_prefix = format!("{hw_fp}:");

    let mut calibrated = 0usize;
    let mut total = 0usize;
    // `(is_warm, has_affinity, asc_idx, model, role, facet, tier)`
    let mut candidates: Vec<(bool, bool, usize, String, String, String, Tier)> = Vec::new();

    for (asc_idx, model) in asc.iter().enumerate() {
        let Some(spec) = cfg.models.get(model) else {
            continue;
        };
        let is_warm = slots
            .iter()
            .any(|s| s.ready && s.model.as_deref() == Some(model.as_str()));
        let m_tier = infer_tier(model, spec);
        let harvested = harvest_from_model_spec(model, spec);
        let model_mods: Vec<Modality> = harvested
            .modalities
            .iter()
            .filter_map(|m| Modality::parse(m))
            .collect();
        let model_facets: Vec<FacetPath> = harvested
            .facets
            .iter()
            .filter_map(|f| FacetPath::parse(f))
            .collect();
        let node = crate::bench::energy_window::resolve_target_node(cfg, model);

        for &(role, facet_str, tier) in SPECIALTY_BENCH_ROLES {
            if !runtime_matches_specialty_role(spec.runtime.as_deref(), role) {
                continue;
            }
            let req_mods = bench_role_required_modalities(role);
            if !model_satisfies_modalities(&model_mods, req_mods) {
                continue;
            }
            let Some(target_fp) = FacetPath::parse(facet_str) else {
                continue;
            };
            let affinity = facet_affinity_score(&target_fp, &model_facets);
            let is_dedicated_media = matches!(
                role,
                "audio-stt" | "audio-tts" | "image-gen" | "3d-gen" | "video-gen"
            );
            // Skip tiny triage-only models for Medium/Large specialties unless
            // the model explicitly claims affinity in that domain or is a dedicated media model.
            if !is_dedicated_media && m_tier == Tier::Small && tier > Tier::Small && affinity <= 0.0
            {
                continue;
            }
            total += 1;
            let has_empirical = sc_snap.as_ref().is_some_and(|snap| {
                snap.facet_cards().values().any(|fc| {
                    fc.key.node_id == node
                        && fc.key.model_id == *model
                        && fc.key.facet == facet_str
                        && fc.total_runs > 0
                        && (fc.key.hardware_fingerprint == hw_fp
                            || fc.key.hardware_fingerprint.starts_with(&fp_prefix)
                            || node != "local")
                })
            });
            if has_empirical {
                calibrated += 1;
            } else {
                candidates.push((
                    is_warm,
                    affinity > 0.0,
                    asc_idx,
                    model.clone(),
                    role.to_string(),
                    facet_str.to_string(),
                    tier,
                ));
            }
        }
    }

    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let uncalibrated = candidates
        .into_iter()
        .map(|(_, _, _, m, r, f, t)| (m, r, f, t))
        .collect();
    (calibrated, total, uncalibrated)
}
