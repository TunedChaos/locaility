// gateway/src/facets/taxonomy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Seed hierarchical capability taxonomy spanning software languages, writing
//! registers, 2D visual art, 3D/OpenUSD/Blender/CAD/animation, music/audio,
//! video, GUI/system/robotics control, research/science/analytics, and
//! accounting/finance/legal operations, paired with open-ended facet resolution.

use super::{sanitize_slug, FacetPath, Modality};
use crate::selector::Tier;

/// Built-in metadata for a well-known facet in the seed ontology.
#[derive(Debug, Clone, Copy)]
pub struct SeedFacet {
    pub path: &'static str,
    pub default_tier: Tier,
    pub required_modalities: &'static [Modality],
    pub hf_pipeline: &'static str,
    pub aliases: &'static [&'static str],
}

pub const SEED_FACETS: &[SeedFacet] = &[
    // --- 1. Software, Programming Languages & Formal Verification (code/*) ---
    SeedFacet {
        path: "code",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["coding", "programming", "software", "developer"],
    },
    SeedFacet {
        path: "code/systems/rust",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "rust",
            "cargo",
            "borrow checker",
            "clippy",
            "rusqlite",
            "tokio",
        ],
    },
    SeedFacet {
        path: "code/systems/cpp",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["c++", "cpp", "cmake", "clang++", "cuda", "rocm", "vulkan"],
    },
    SeedFacet {
        path: "code/systems/c-zig",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["zig", "ansi c", "embedded c", "firmware", "rtos"],
    },
    SeedFacet {
        path: "code/web/typescript",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["typescript", "javascript", "nextjs", "react", "nodejs"],
    },
    SeedFacet {
        path: "code/web/svelte",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["svelte", "sveltekit", "runes"],
    },
    SeedFacet {
        path: "code/app/mobile",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "flutter",
            "dart",
            "swift",
            "swiftui",
            "kotlin",
            "jetpack compose",
        ],
    },
    SeedFacet {
        path: "code/backend/python",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["python", "fastapi", "pytest", "pydantic", "asyncio"],
    },
    SeedFacet {
        path: "code/backend/go",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["golang", "goroutine"],
    },
    SeedFacet {
        path: "code/query/sql",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "sql",
            "postgresql",
            "postgres",
            "sqlite",
            "duckdb",
            "bigquery",
        ],
    },
    SeedFacet {
        path: "code/infra/devops",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "terraform",
            "kubernetes",
            "k8s",
            "docker",
            "dockerfile",
            "github actions",
            "gitlab ci",
            "nixos",
        ],
    },
    SeedFacet {
        path: "code/game/gdscript",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["gdscript", "gdext", "gdextension"],
    },
    SeedFacet {
        path: "code/shader/graphics",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "glsl",
            "wgsl",
            "hlsl",
            "spirv",
            "fragment shader",
            "compute shader",
        ],
    },
    SeedFacet {
        path: "code/hardware/hdl",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["verilog", "systemverilog", "vhdl", "fpga", "rtl"],
    },
    SeedFacet {
        path: "code/formal/proof",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "lean4",
            "coq",
            "tla+",
            "isabelle",
            "formal verification",
            "smt",
            "z3",
        ],
    },
    SeedFacet {
        path: "code/security/audit",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "security audit",
            "vulnerability",
            "fuzzing",
            "reverse engineering",
            "solidity",
        ],
    },
    // --- 2. Writing Registers, Styles & Localization (writing/*) ---
    SeedFacet {
        path: "writing",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["prose", "drafting", "editing"],
    },
    SeedFacet {
        path: "writing/technical/docs",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "technical documentation",
            "rfc",
            "adr",
            "runbook",
            "api reference",
            "changelog",
        ],
    },
    SeedFacet {
        path: "writing/creative/fiction",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "creative writing",
            "fiction",
            "storytelling",
            "worldbuilding",
            "roleplay",
            "npc dialogue",
            "poetry",
        ],
    },
    SeedFacet {
        path: "writing/creative/screenplay",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &["screenplay", "scriptwriting", "fountain", "stage script"],
    },
    SeedFacet {
        path: "writing/commercial/copywriting",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "copywriting",
            "ux copy",
            "microcopy",
            "landing page",
            "outreach",
            "press release",
        ],
    },
    SeedFacet {
        path: "writing/academic/scientific",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "academic writing",
            "latex paper",
            "manuscript",
            "grant proposal",
        ],
    },
    SeedFacet {
        path: "writing/localization/translation",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "translation",
        aliases: &[
            "translation",
            "translate",
            "localization",
            "i18n",
            "paraglide",
        ],
    },
    // --- 3. Triage & Fast Structured Extraction (triage/*) ---
    SeedFacet {
        path: "triage",
        default_tier: Tier::Small,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "classify",
            "classification",
            "intent",
            "sentiment",
            "routing",
        ],
    },
    SeedFacet {
        path: "triage/extract/structured",
        default_tier: Tier::Small,
        required_modalities: &[Modality::Text, Modality::StructuredJson],
        hf_pipeline: "text-generation",
        aliases: &[
            "json extraction",
            "entity extraction",
            "ner",
            "schema extraction",
        ],
    },
    // --- 4. 2D Art, Illustration, Design & Vision (art-2d/*, vision/*) ---
    SeedFacet {
        path: "vision/understanding/vqa",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::ImageIn, Modality::Text],
        hf_pipeline: "image-text-to-text",
        aliases: &[
            "vision",
            "vlm",
            "image understanding",
            "screenshot analysis",
            "ocr",
            "document scan",
        ],
    },
    SeedFacet {
        path: "art-2d/raster/pixel-art",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::ImageOut],
        hf_pipeline: "text-to-image",
        aliases: &[
            "pixel art",
            "pixel-art",
            "spritesheet",
            "tileset",
            "16-bit sprite",
        ],
    },
    SeedFacet {
        path: "art-2d/raster/illustration",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::ImageOut],
        hf_pipeline: "text-to-image",
        aliases: &[
            "image generation",
            "concept art",
            "anime",
            "cel shaded",
            "watercolor",
            "matte painting",
            "photorealistic",
        ],
    },
    SeedFacet {
        path: "art-2d/texture/pbr",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::ImageOut],
        hf_pipeline: "text-to-image",
        aliases: &[
            "pbr texture",
            "normal map",
            "roughness map",
            "albedo",
            "seamless texture",
        ],
    },
    SeedFacet {
        path: "art-2d/editing/inpaint",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::ImageIn, Modality::ImageOut],
        hf_pipeline: "image-to-image",
        aliases: &[
            "inpaint",
            "inpainting",
            "upscale",
            "background removal",
            "image edit",
        ],
    },
    SeedFacet {
        path: "art-2d/vector/svg",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "svg",
            "vector art",
            "vector icon",
            "mermaid diagram",
            "graphviz",
        ],
    },
    // --- 5. 3D, OpenUSD, Blender, CAD & Animation (spatial-3d/*) ---
    SeedFacet {
        path: "spatial-3d/scene/openusd",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text, Modality::ToolCalling],
        hf_pipeline: "text-generation",
        aliases: &[
            "openusd",
            "usda",
            "usdc",
            "usdz",
            "pxr",
            "materialx",
            "omniverse",
        ],
    },
    SeedFacet {
        path: "spatial-3d/dcc/blender",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text, Modality::ToolCalling],
        hf_pipeline: "text-generation",
        aliases: &["blender", "bpy", "geometry nodes", "bmesh", "blender mcp"],
    },
    SeedFacet {
        path: "spatial-3d/cad/parametric",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "openscad",
            "cadquery",
            "build123d",
            "freecad",
            "step file",
            "kicad",
            "pcb",
        ],
    },
    SeedFacet {
        path: "spatial-3d/motion/animation",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "rigging",
            "skeletal animation",
            "keyframe",
            "armature",
            "mocap",
            "blendshape",
        ],
    },
    SeedFacet {
        path: "spatial-3d/mesh/generation",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Mesh3dOut],
        hf_pipeline: "image-to-3d",
        aliases: &[
            "image to 3d",
            "text to 3d",
            "3d mesh generation",
            "trellis",
            "hunyuan3d",
            "gaussian splatting",
        ],
    },
    // --- 6. Music, Audio & Speech (music/*, audio/*) ---
    SeedFacet {
        path: "music/symbolic/composition",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "midi",
            "musicxml",
            "lilypond",
            "abc notation",
            "strudel",
            "tidalcycles",
            "chord progression",
        ],
    },
    SeedFacet {
        path: "music/waveform/generation",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::AudioOut],
        hf_pipeline: "text-to-audio",
        aliases: &[
            "music generation",
            "generate music",
            "soundtrack",
            "sound effect",
            "foley",
            "ace-step",
            "musicgen",
        ],
    },
    SeedFacet {
        path: "audio/processing/stems",
        default_tier: Tier::Small,
        required_modalities: &[Modality::AudioIn, Modality::AudioOut],
        hf_pipeline: "audio-to-audio",
        aliases: &["stem separation", "demucs", "denoise", "speech enhancement"],
    },
    SeedFacet {
        path: "audio/speech/stt",
        default_tier: Tier::Small,
        required_modalities: &[Modality::AudioIn, Modality::Text],
        hf_pipeline: "automatic-speech-recognition",
        aliases: &[
            "speech to text",
            "transcribe",
            "transcription",
            "whisper",
            "diarization",
        ],
    },
    SeedFacet {
        path: "audio/speech/tts",
        default_tier: Tier::Small,
        required_modalities: &[Modality::AudioOut],
        hf_pipeline: "text-to-speech",
        aliases: &[
            "text to speech",
            "tts",
            "voiceover",
            "voice synthesis",
            "piper",
            "kokoro",
        ],
    },
    // --- 7. Video & Motion Graphics (video/*) ---
    SeedFacet {
        path: "video/generative/clip",
        default_tier: Tier::Large,
        required_modalities: &[Modality::VideoOut],
        hf_pipeline: "text-to-video",
        aliases: &[
            "video generation",
            "generate video",
            "text to video",
            "image to video",
            "ltx-video",
            "hunyuanvideo",
        ],
    },
    SeedFacet {
        path: "video/programmatic/motion",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "manim",
            "remotion",
            "ffmpeg",
            "filtergraph",
            "edl",
            "lottie",
        ],
    },
    // --- 8. System, GUI, Browser & Hardware Control (control/*) ---
    SeedFacet {
        path: "control/gui/desktop",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::GuiGrounding, Modality::ToolCalling],
        hf_pipeline: "image-text-to-text",
        aliases: &[
            "gui control",
            "computer use",
            "desktop control",
            "wayland",
            "kwin",
            "ui-tars",
            "click coordinate",
        ],
    },
    SeedFacet {
        path: "control/gui/browser",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::ToolCalling],
        hf_pipeline: "text-generation",
        aliases: &[
            "browser automation",
            "playwright",
            "dom snapshot",
            "web automation",
        ],
    },
    SeedFacet {
        path: "control/hardware/robotics",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text, Modality::ToolCalling],
        hf_pipeline: "text-generation",
        aliases: &[
            "ros2",
            "robotics",
            "inverse kinematics",
            "gcode",
            "cnc",
            "home assistant",
            "mqtt",
        ],
    },
    // --- 9. Research, Science, Analytics & Retrieval (research/*, analytics/*) ---
    SeedFacet {
        path: "research/synthesis/literature",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "literature review",
            "deep research",
            "citation check",
            "systematic review",
            "prior art",
        ],
    },
    SeedFacet {
        path: "research/science/domain",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "cheminformatics",
            "rdkit",
            "smiles",
            "bioinformatics",
            "genomics",
            "symbolic math",
        ],
    },
    SeedFacet {
        path: "analytics/data/statistics",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "analytics",
            "statistical analysis",
            "hypothesis test",
            "regression",
            "anomaly detection",
            "cohort",
        ],
    },
    SeedFacet {
        path: "analytics/data/time-series",
        default_tier: Tier::Medium,
        required_modalities: &[Modality::Text],
        hf_pipeline: "time-series-forecasting",
        aliases: &["time series", "forecasting", "arima", "seasonality"],
    },
    SeedFacet {
        path: "retrieval/embeddings/vector",
        default_tier: Tier::Small,
        required_modalities: &[Modality::Embeddings],
        hf_pipeline: "feature-extraction",
        aliases: &["embeddings", "semantic search", "vector index"],
    },
    // --- 10. Accounting, Finance, Legal & Business Operations (business/*) ---
    SeedFacet {
        path: "business/accounting/reconciliation",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "accounting",
            "bookkeeping",
            "double-entry",
            "double entry",
            "journal entry",
            "gaap",
            "ifrs",
            "reconciliation",
            "general ledger",
            "accounts payable",
            "accounts receivable",
            "trial balance",
            "tax categorization",
        ],
    },
    SeedFacet {
        path: "business/finance/modeling",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "financial model",
            "cash flow",
            "dcf",
            "variance analysis",
            "unit economics",
            "balance sheet",
        ],
    },
    SeedFacet {
        path: "business/legal/compliance",
        default_tier: Tier::Large,
        required_modalities: &[Modality::Text],
        hf_pipeline: "text-generation",
        aliases: &[
            "contract review",
            "redline",
            "nda",
            "soc2",
            "gdpr",
            "hipaa",
            "pci compliance",
        ],
    },
];

/// Look up an exact seed facet by its canonical path.
pub fn lookup_seed_facet(path: &str) -> Option<&'static SeedFacet> {
    let norm = path.trim().to_ascii_lowercase();
    SEED_FACETS.iter().find(|f| f.path == norm)
}

/// Resolve an arbitrary free-form task, role, tag, or user specialty string into
/// a canonical `FacetPath` (matching a known seed path/alias first, or preserving
/// open-ended slash paths / `specialty/<slug>` paths so new niches never hit a wall).
pub fn resolve_freeform_facet(raw: &str) -> Option<(FacetPath, Option<&'static SeedFacet>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // 1. Exact path match in seed ontology.
    if let Some(seed) = lookup_seed_facet(&lower) {
        if let Some(fp) = FacetPath::parse(seed.path) {
            return Some((fp, Some(seed)));
        }
    }

    // 2. Explicit hierarchical path supplied by caller (e.g. "code/lang/elixir" or "art-2d/style/ukiyo-e").
    if lower.contains('/') || lower.contains(':') {
        if let Some(fp) = FacetPath::parse(&lower) {
            let seed =
                lookup_seed_facet(fp.as_str()).or_else(|| lookup_seed_facet(fp.root_domain()));
            return Some((fp, seed));
        }
    }

    // 3. Alias or phrase match (prefer longest matching alias so specific leaves beat generic roots).
    let mut best_match: Option<(&'static SeedFacet, usize)> = None;
    for seed in SEED_FACETS {
        for &alias in seed.aliases {
            if lower == alias || contains_token_phrase(&lower, alias) {
                let weight = alias.len() * 2 + if lower == alias { 100 } else { 0 };
                if best_match.is_none_or(|(_, b)| weight > b) {
                    best_match = Some((seed, weight));
                }
            }
        }
    }
    if let Some((seed, _)) = best_match {
        if let Some(fp) = FacetPath::parse(seed.path) {
            return Some((fp, Some(seed)));
        }
    }

    // 4. Open-ended specialty slug: keep novel single-token/phrase specialties addressable!
    let slug = sanitize_slug(&lower);
    if slug.is_empty() {
        return None;
    }
    if matches!(
        slug.as_str(),
        "small" | "medium" | "large" | "auto" | "general"
    ) {
        return FacetPath::parse("general").map(|fp| (fp, None));
    }
    FacetPath::parse(&format!("specialty/{slug}")).map(|fp| (fp, None))
}

pub(crate) fn contains_token_phrase(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() || needle_lower.len() > haystack_lower.len() {
        return false;
    }
    let hb = haystack_lower.as_bytes();
    let nb = needle_lower.as_bytes();
    let mut start = 0;
    while let Some(offset) = haystack_lower[start..].find(needle_lower) {
        let idx = start + offset;
        let end = idx + nb.len();
        let left_ok = idx == 0 || !hb[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == hb.len() || !hb[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
        if start >= hb.len() {
            break;
        }
    }
    false
}
