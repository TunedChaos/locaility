// gateway/src/facets/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for the open hierarchical capability facet ontology, modality
//! gating, multimodal/MCP request extraction, and model-card/GGUF harvesting.

use std::collections::BTreeMap;

use serde_json::json;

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
