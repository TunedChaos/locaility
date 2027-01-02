// crates/locaility-domain/src/facets/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for the open hierarchical capability facet ontology, modality
//! gating, multimodal/MCP request extraction, and model-card/GGUF harvesting.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::catalog::{embedded_facet_catalog, load_facet_catalog_with_dropins};
use super::extract::extract_prompt_facets_with_catalog;
use super::harvest::harvest_from_model_spec;
use super::*;
use crate::config::ModelSpec;
use crate::selector::Tier;

#[test]
fn facet_path_ancestors_and_graded_affinity_work_across_depths() {
    let rust = FacetPath::parse("code/systems/rust").unwrap();
    assert_eq!(rust.root_domain(), "code");
    assert_eq!(rust.depth(), 3);
    assert_eq!(
        rust.ancestors_leaf_to_root()
            .iter()
            .map(FacetPath::as_str)
            .collect::<Vec<_>>(),
        vec!["code/systems/rust", "code/systems", "code"]
    );

    let exact = vec![FacetPath::parse("code/systems/rust").unwrap()];
    let parent = vec![FacetPath::parse("code/systems").unwrap()];
    let root = vec![FacetPath::parse("code").unwrap()];
    let sibling = vec![FacetPath::parse("code/systems/cpp").unwrap()];
    let cousin = vec![FacetPath::parse("code/web/svelte").unwrap()];
    let disjoint = vec![FacetPath::parse("business/accounting/reconciliation").unwrap()];

    assert!((facet_affinity_score(&rust, &exact) - 1.0).abs() < 1e-9);
    assert!((facet_affinity_score(&rust, &parent) - 0.65).abs() < 1e-9);
    assert!((facet_affinity_score(&rust, &root) - 0.45).abs() < 1e-9);
    assert!((facet_affinity_score(&rust, &sibling) - 0.45).abs() < 1e-9);
    assert!((facet_affinity_score(&rust, &cousin) - 0.25).abs() < 1e-9);
    assert!((facet_affinity_score(&rust, &disjoint) - 0.0).abs() < 1e-9);
}

#[test]
fn open_ended_novel_specialties_never_hit_hardcoded_ceiling() {
    let (fp, seed) = resolve_freeform_facet("art-2d/traditional/ukiyo-e").unwrap();
    assert_eq!(fp.as_str(), "art-2d/traditional/ukiyo-e");
    assert!(seed.is_none());

    let (novel, _) = resolve_freeform_facet("actuarial-mortality-tables").unwrap();
    assert_eq!(novel.as_str(), "specialty/actuarial-mortality-tables");
}

#[test]
fn extracts_specialized_domains_from_prompts_fences_and_mcp_tools() {
    let usd = extract_prompt_facets(
        "Author an OpenUSD #usda 1.0 stage with a MaterialX preview surface and Xform prim.",
        None,
        None,
    );
    assert_eq!(usd.primary_facet.as_str(), "spatial-3d/scene/openusd");
    assert_eq!(usd.suggested_tier, Some(Tier::Large));
    assert!(usd.required_modalities.contains(&Modality::ToolCalling));

    let blender_body = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "Bevel the selected cube edges by 0.05m"}],
        "tools": [{"type": "function", "function": {"name": "blender_execute_bpy"}}]
    });
    let blender = extract_request_facets(
        &blender_body,
        "Bevel the selected cube edges by 0.05m",
        None,
        None,
    );
    assert_eq!(blender.primary_facet.as_str(), "spatial-3d/dcc/blender");
    assert!(blender.required_modalities.contains(&Modality::ToolCalling));

    let acct = extract_prompt_facets(
        "Reconcile these double-entry journal entry rows under GAAP deferred revenue rules.",
        None,
        None,
    );
    assert_eq!(
        acct.primary_facet.as_str(),
        "business/accounting/reconciliation"
    );

    let rust = extract_prompt_facets("Optimize this loop:\n```rust\nfn sum() {}\n```", None, None);
    assert_eq!(rust.primary_facet.as_str(), "code/systems/rust");

    let music = extract_prompt_facets(
        "Compose a 4-bar jazz chord progression in Strudel live-coding notation.",
        None,
        None,
    );
    assert_eq!(music.primary_facet.as_str(), "music/symbolic/composition");
}

#[test]
fn multimodal_image_and_gui_control_requests_set_strict_modality_gate() {
    let vlm_body = json!({
        "model": "auto",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "Click the Submit button in this Wayland window"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
            ]
        }],
        "tools": [{"type": "function", "function": {"name": "kwin_pointer_click"}}]
    });
    let res = extract_request_facets(
        &vlm_body,
        "Click the Submit button in this Wayland window",
        None,
        None,
    );
    assert!(res.strict_modality_gate);
    assert!(res.required_modalities.contains(&Modality::ImageIn));
    assert!(res.required_modalities.contains(&Modality::ToolCalling));
    assert_eq!(res.primary_facet.as_str(), "control/gui/desktop");

    let text_only = vec![Modality::Text];
    let vlm_caps = vec![Modality::Text, Modality::ImageIn, Modality::ToolCalling];
    assert!(!model_satisfies_modalities(
        &text_only,
        &res.required_modalities
    ));
    assert!(model_satisfies_modalities(
        &vlm_caps,
        &res.required_modalities
    ));
}

#[test]
fn harvests_facets_modalities_and_lora_lineage_from_hf_and_model_spec() {
    let hf_lora = json!({
        "id": "studio/flux-pixel-art-spritesheet-lora",
        "pipeline_tag": "text-to-image",
        "library_name": "peft",
        "tags": ["lora", "pixel-art", "base_model:adapter:black-forest-labs/FLUX.1-dev"],
        "cardData": {
            "description": "16-bit pixel art spritesheet and tileset generator LoRA"
        }
    });
    let harvested = harvest_from_hf_detail(&hf_lora);
    assert!(harvested.is_lora);
    assert_eq!(
        harvested.base_model.as_deref(),
        Some("black-forest-labs/FLUX.1-dev")
    );
    assert!(harvested.modalities.contains(&"image_out".to_string()));
    assert!(harvested
        .facets
        .contains(&"art-2d/raster/pixel-art".to_string()));

    let spec_no_mmproj = ModelSpec {
        source: Some("unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS".into()),
        tags: vec!["vision".into(), "code".into()],
        preset: BTreeMap::from([("no-mmproj".into(), json!("true"))]),
        ..ModelSpec::default()
    };
    let h_disabled = harvest_from_model_spec("qwen4", &spec_no_mmproj);
    assert!(!h_disabled.modalities.contains(&"image_in".to_string()));
    assert_eq!(
        h_disabled.quant_quality.as_deref(),
        Some("unsloth_dynamic_2")
    );

    let spec_vlm = ModelSpec {
        source: Some("unsloth/Qwen3.8-27B-GGUF:Q4_K_M".into()),
        tags: vec!["vision".into(), "reasoning".into()],
        pick: Some("Multimodal critic for Rust and OpenUSD scenes".into()),
        ..ModelSpec::default()
    };
    let h_vlm = harvest_from_model_spec("qwen", &spec_vlm);
    assert!(h_vlm.modalities.contains(&"image_in".to_string()));
    assert!(h_vlm.facets.contains(&"code/systems/rust".to_string()));
    assert!(h_vlm
        .facets
        .contains(&"spatial-3d/scene/openusd".to_string()));
}

#[test]
fn harvests_openrouter_categories_ollama_badges_and_gguf_base_model_lineage() {
    let or_entry = json!({
        "id": "google/medgemma-27b-it",
        "name": "MedGemma 27B Multimodal",
        "categories": ["health", "science", "marketing/seo"],
        "architecture": {
            "modality": "text+image->text",
            "input_modalities": ["text", "image"],
            "output_modalities": ["text"]
        },
        "supported_parameters": ["tools", "structured_outputs", "reasoning"]
    });
    let h_or = harvest_from_openrouter_entry(&or_entry);
    assert!(h_or.facets.iter().any(|f| f == "research/medical/clinical"));
    assert!(h_or.facets.iter().any(|f| f == "research/science/domain"));
    assert!(h_or
        .facets
        .iter()
        .any(|f| f == "writing/commercial/seo-marketing"));
    assert!(h_or.modalities.iter().any(|m| m == "image_in"));
    assert!(h_or.modalities.iter().any(|m| m == "tool_calling"));
    assert!(h_or.modalities.iter().any(|m| m == "structured_json"));

    let ollama_entry = json!({
        "name": "qwen2.5-coder:7b",
        "capabilities": ["tools", "insert"],
        "tags": ["code", "sql"],
        "details": {
            "family": "qwen2",
            "families": ["qwen2"]
        }
    });
    let h_ol = harvest_from_ollama_entry(&ollama_entry);
    assert!(h_ol.facets.iter().any(|f| f == "code/completion/fim"));
    assert!(h_ol.facets.iter().any(|f| f == "code/query/sql"));
    assert!(h_ol.modalities.iter().any(|m| m == "tool_calling"));

    let gguf_meta = GgufModelMeta {
        general_name: Some("UI-TARS-7B-DPO".into()),
        quantized_by: Some("Unsloth".into()),
        base_model_org: Some("Qwen".into()),
        base_model_name: Some("Qwen2.5-VL-7B-Instruct".into()),
        has_vision_projector: true,
        chat_template_supports_tools: true,
        is_adapter: true,
        ..GgufModelMeta::default()
    };
    let h_gguf = harvest_from_gguf_meta(&gguf_meta);
    assert!(h_gguf.is_lora);
    assert_eq!(
        h_gguf.base_model.as_deref(),
        Some("Qwen/Qwen2.5-VL-7B-Instruct")
    );
    assert!(h_gguf.facets.iter().any(|f| f == "control/gui/desktop"));
    assert!(h_gguf.modalities.iter().any(|m| m == "gui_grounding"));
    assert!(h_gguf.modalities.iter().any(|m| m == "image_in"));
    assert!(h_gguf.modalities.iter().any(|m| m == "tool_calling"));
}

#[test]
fn mesh_3d_in_and_action_out_modalities_enforce_hard_gates_and_32_profile_facets() {
    let m3d_in = Modality::parse("mesh_3d_in").expect("mesh_3d_in modality");
    let act_out = Modality::parse("action_out").expect("action_out modality");
    assert_eq!(m3d_in.as_str(), "mesh_3d_in");
    assert_eq!(act_out.as_str(), "action_out");
    assert!(m3d_in.is_hard_media_gate());
    assert!(act_out.is_hard_media_gate());

    let text_only = vec![Modality::Text, Modality::ToolCalling];
    assert!(!model_satisfies_modalities(&text_only, &[m3d_in]));
    assert!(!model_satisfies_modalities(&text_only, &[act_out]));
    assert!(model_satisfies_modalities(
        &[Modality::Text, m3d_in],
        &[m3d_in]
    ));
    assert!(model_satisfies_modalities(
        &[Modality::Text, act_out],
        &[act_out]
    ));

    let twenty_facets: Vec<Value> = (0..20)
        .map(|i| json!(format!("spatial-3d/dcc/tool-{i}")))
        .collect();
    let parsed_facets =
        crate::profiles::sanitize::parse_profile_facets(&Value::Array(twenty_facets), "facets")
            .expect("20 facets within 32-item limit");
    assert_eq!(parsed_facets.len(), 20);

    let mods_val = json!(["text", "mesh_3d_in", "action_out", "mesh_3d_out"]);
    let parsed_mods = crate::profiles::sanitize::parse_profile_modalities(&mods_val, "modalities")
        .expect("mesh_3d_in and action_out allowlisted in profiles");
    assert_eq!(parsed_mods.len(), 4);
}

#[test]
fn universal_catalog_covers_200_plus_facets_3d_dccs_renderers_and_all_macro_domains() {
    use std::collections::BTreeSet;

    let cat = embedded_facet_catalog();
    assert!(
        cat.len() >= 200,
        "expected >= 200 canonical universal computing facets, got {}",
        cat.len()
    );
    let roots: BTreeSet<&str> = cat
        .iter()
        .map(|e| e.path.split('/').next().unwrap_or(e.path.as_str()))
        .collect();
    for expected_root in [
        "spatial-3d",
        "engineering",
        "code",
        "art-2d",
        "vision",
        "video",
        "audio",
        "music",
        "control",
        "research",
        "analytics",
        "office",
        "business",
        "writing",
        "triage",
        "retrieval",
        "safety",
        "multimodal",
    ] {
        assert!(
            roots.contains(expected_root),
            "missing macro-domain root '{expected_root}' in universal catalog"
        );
    }

    // 1. Autodesk Maya: Python API, MEL fence, .ma/.mb files, and maya_* MCP tool.
    let maya_api = extract_prompt_facets(
        "Write a Maya Python IK/FK limb rig using maya.cmds and maya.api.OpenMaya for hero_rig.ma",
        None,
        None,
    );
    assert_eq!(maya_api.primary_facet.as_str(), "spatial-3d/dcc/maya");
    assert!(maya_api.bridge_hints.iter().any(|b| b == "maya-mcp"));
    assert!(maya_api.prefers_vlm_critic);

    let maya_mel = extract_prompt_facets(
        "Fix this shelf command:\n```mel\npolyCube -w 2 -h 2 -d 2;\n```",
        None,
        None,
    );
    assert_eq!(maya_mel.primary_facet.as_str(), "spatial-3d/dcc/maya");

    let maya_tool_body = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "Freeze transforms on the selected group"}],
        "tools": [{"type": "function", "function": {"name": "maya_execute_mel"}}]
    });
    let maya_tool = extract_request_facets(
        &maya_tool_body,
        "Freeze transforms on the selected group",
        None,
        None,
    );
    assert_eq!(maya_tool.primary_facet.as_str(), "spatial-3d/dcc/maya");

    // 2. Autodesk 3ds Max: MAXScript fence, pymxs, 3dsmaxbatch, .ms/.max files.
    let max_mxs = extract_prompt_facets(
        "Batch export LOD meshes in 3ds Max using pymxs and 3dsmaxbatch:\n```maxscript\nexportFile \"prop.fbx\" #noPrompt\n```",
        None,
        None,
    );
    assert_eq!(max_mxs.primary_facet.as_str(), "spatial-3d/dcc/3dsmax");
    assert!(max_mxs.bridge_hints.iter().any(|b| b == "3dsmax-bridge"));
    assert!(max_mxs.prefers_vlm_critic);

    // 3. SideFX Houdini: VEX fence, hou HOM, hython, Solaris/SOPs, .hip files.
    let houdini = extract_prompt_facets(
        "Create a Houdini Solaris SOP point wrangle for explosion.hip:\n```vex\n@P.y += noise(@P * 2.0);\n```",
        None,
        None,
    );
    assert_eq!(houdini.primary_facet.as_str(), "spatial-3d/dcc/houdini");
    assert!(houdini.bridge_hints.iter().any(|b| b == "houdini-mcp"));

    // 4. Other 3D DCCs, Rendering Engines & OSL Shaders.
    assert_eq!(
        extract_prompt_facets(
            "Automate Cinema 4D MoGraph cloners with c4d.BaseObject",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "spatial-3d/dcc/cinema4d"
    );
    assert_eq!(
        extract_prompt_facets(
            "Write a ZBrush ZScript macro to DynaMesh and ZRemesh subtools",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "spatial-3d/dcc/zbrush"
    );
    assert_eq!(
        extract_prompt_facets(
            "Export procedural weathering parameters from Substance 3D Designer .sbsar",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "spatial-3d/dcc/substance"
    );
    assert_eq!(
        extract_prompt_facets(
            "Configure Arnold AOV beauty and cryptomatte passes with OpenColorIO ACEScg",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "spatial-3d/render/engines"
    );
    assert_eq!(
        extract_prompt_facets(
            "Author an Open Shading Language surface shader:\n```osl\nshader thin_film() {}\n```",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "spatial-3d/render/shaders"
    );

    // 5. Engineering CAD/BIM/CAE/EDA, Game Engines, VFX, Audio DSP, Science/GIS/Quantum, RE, Office.
    assert_eq!(
        extract_prompt_facets(
            "Model a planetary gear carrier in Onshape FeatureScript and SolidWorks",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "engineering/cad/mcad-pro"
    );
    assert_eq!(
        extract_prompt_facets(
            "Route differential pairs on main_board.kicad_pcb and export Gerbers",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "engineering/eda/pcb"
    );
    assert_eq!(
        extract_prompt_facets(
            "Implement a Unity MonoBehaviour character controller with DOTS Physics",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "code/game/unity"
    );
    assert_eq!(
        extract_prompt_facets(
            "Expose a UPROPERTY GameplayAbility in Unreal Engine 5 Niagara C++",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "code/game/unreal"
    );
    assert_eq!(
        extract_prompt_facets(
            "Build a Nuke BlinkScript lens distortion node for compositing",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "video/vfx/compositing"
    );
    assert_eq!(
        extract_prompt_facets(
            "Synthesize a polyphonic synth DSP effect:\n```faust\nprocess = _ : * (0.5);\n```",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "audio/dsp/synthesis"
    );
    assert_eq!(
        extract_prompt_facets(
            "Run a PostGIS ST_Intersects spatial join over GeoJSON parcels in QGIS",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "research/science/gis-earth"
    );
    assert_eq!(
        extract_prompt_facets(
            "Compile a Bell-state circuit in Qiskit and OpenQASM:\n```qasm\nOPENQASM 3.0;\n```",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "research/science/physics-quantum"
    );
    assert_eq!(
        extract_prompt_facets(
            "Decompile the ELF binary in Ghidra headless and write a YARA detection rule",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "code/security/reverse-engineering"
    );
    assert_eq!(
        extract_prompt_facets(
            "Populate pivot tables in quarterly_forecast.xlsx using openpyxl OOXML",
            None,
            None
        )
        .primary_facet
        .as_str(),
        "office/document/automation"
    );
}

#[test]
fn ambiguous_short_english_words_do_not_false_trigger_dcc_or_language_facets() {
    let generic = extract_prompt_facets(
        "Please set max tokens to 500, cap the cost at 2 USD, and go ahead with option R or C.",
        None,
        None,
    );
    assert_eq!(
        generic.primary_facet.as_str(),
        "general",
        "short words ('max', 'USD', 'go', 'R', 'C') must not misclassify generic text: got {}",
        generic.primary_facet
    );

    // Review fixes #1, #4, #5, #7:
    // (a) Short 1-2 char extensions inside dotted identifiers/units/domains must NOT misclassify.
    let dotted = extract_prompt_facets(
        "Track p99.ms latency and rss.mb memory on self.s via aka.ms and bit.ly",
        None,
        None,
    );
    assert_eq!(
        dotted.primary_facet.as_str(),
        "general",
        "dotted metrics/fields/domains must not match .ms/.mb/.s/.ly: got {}",
        dotted.primary_facet
    );
    // Real path-qualified or backticked filenames with 2-char extensions DO match!
    assert_eq!(
        extract_prompt_facets("Inspect scenes/hero_rig.ma hierarchy", None, None)
            .primary_facet
            .as_str(),
        "spatial-3d/dcc/maya"
    );
    assert_eq!(
        extract_prompt_facets("Execute `batch_export.ms` headless", None, None)
            .primary_facet
            .as_str(),
        "spatial-3d/dcc/3dsmax"
    );
    assert_eq!(
        extract_prompt_facets("Load dataset/climate_era5.nc variables", None, None)
            .primary_facet
            .as_str(),
        "research/science/gis-earth"
    );

    // (b) Parametric CAD prompts (OpenSCAD, Build123d, CadQuery, FreeCAD) unify onto `engineering/cad/parametric`.
    for cad_prompt in [
        "Write an OpenSCAD helical gear module in gear.scad",
        "Create a Build123d parametric mounting bracket",
        "Inspect part.fcstd in FreeCAD",
    ] {
        assert_eq!(
            extract_prompt_facets(cad_prompt, None, None)
                .primary_facet
                .as_str(),
            "engineering/cad/parametric",
            "parametric CAD prompt '{cad_prompt}' must route to engineering/cad/parametric"
        );
    }

    // (c) Pure text coder model mentioning 3D mesh generation / PBR albedo / video generation in `pick`
    // or OpenRouter `text->text` prose must NOT acquire hard media I/O modalities!
    let coder_spec = ModelSpec {
        pick: Some(
            "Writes Blender scripts for 3D mesh generation, PBR albedo normal map shaders, and video generation pipelines"
                .to_string(),
        ),
        ..ModelSpec::default()
    };
    let coder_mods = effective_model_modalities("qwen3-coder-32b", &coder_spec);
    assert!(
        !coder_mods.contains(&Modality::Mesh3dOut),
        "text coder acquired mesh_3d_out: {coder_mods:?}"
    );
    assert!(
        !coder_mods.contains(&Modality::ImageOut),
        "text coder acquired image_out: {coder_mods:?}"
    );
    assert!(
        !coder_mods.contains(&Modality::VideoOut),
        "text coder acquired video_out: {coder_mods:?}"
    );

    let or_coder = super::registry_tags::harvest_from_openrouter_entry(&json!({
        "id": "qwen/qwen3-coder",
        "name": "Qwen3 Coder",
        "description": "Strong coding LLM for 3D mesh generation scripts, PBR texture shaders, and TTS tooling.",
        "architecture": {"modality": "text->text"}
    }));
    assert!(!or_coder.modalities.contains(&"mesh_3d_out".to_string()));
    assert!(!or_coder.modalities.contains(&"image_out".to_string()));
    assert!(!or_coder.modalities.contains(&"audio_out".to_string()));

    // (d) `live_facet_catalog_arc` caches the resolved slice across repeated hot-path calls.
    let c1 = super::catalog::live_facet_catalog_arc();
    let c2 = super::catalog::live_facet_catalog_arc();
    assert!(
        std::sync::Arc::ptr_eq(&c1, &c2),
        "live_facet_catalog_arc must return cached Arc"
    );
}

#[test]
fn custom_facets_d_dropins_merge_cleanly_and_isolate_malformed_or_traversal_files() {
    let dir = crate::kit::test_env::unique_temp_dir("locaility-facets-dropin");
    std::fs::write(
        dir.join("01-studio.json"),
        serde_json::to_string_pretty(&json!({
            "facets": [
                {
                    "path": "spatial-3d/dcc/studio-rig",
                    "default_tier": "large",
                    "required_modalities": ["text", "tool_calling"],
                    "aliases": ["studio hyperrig", "hyperrigging"],
                    "file_extensions": [".hrig"],
                    "tool_prefixes": ["hyperrig_"],
                    "execution_needs": {
                        "requires_mcp": true,
                        "prefers_vlm_critic": true,
                        "companion_bridges": ["hyperrig-mcp"]
                    }
                },
                {
                    "path": "../evil/traversal",
                    "default_tier": "small",
                    "aliases": ["evil traversal"]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("02-broken.json"), b"{ not valid json").unwrap();

    let merged = load_facet_catalog_with_dropins(Some(&dir));
    assert!(merged.iter().any(|e| e.path == "spatial-3d/dcc/studio-rig"));
    assert!(!merged.iter().any(|e| e.path.contains("evil")));

    let hit = extract_prompt_facets_with_catalog(
        "Export hero_char.hrig using studio hyperrig constraints",
        None,
        None,
        &merged,
    );
    assert_eq!(hit.primary_facet.as_str(), "spatial-3d/dcc/studio-rig");
    assert_eq!(hit.bridge_hints, vec!["hyperrig-mcp".to_string()]);
    assert!(hit.prefers_vlm_critic);

    let _ = std::fs::remove_dir_all(&dir);
}
