// gateway/src/facets/extract.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deterministic hierarchical facet and modality extraction from prompts,
//! code fences, MCP tool schemas, and OpenAI/Anthropic/Responses payloads.

use serde::Serialize;
use serde_json::Value;

use super::taxonomy::{all_seed_facets, contains_token_phrase, resolve_freeform_facet};
use super::{FacetPath, Modality};
use crate::selector::Tier;

/// Facet and modality classification extracted from a request or prompt.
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
}

const CODE_FENCE_FACETS: &[(&str, &str)] = &[
    ("```rust", "code/systems/rust"),
    ("```rs\n", "code/systems/rust"),
    ("```rs\r", "code/systems/rust"),
    ("```cpp", "code/systems/cpp"),
    ("```c++", "code/systems/cpp"),
    ("```cuda", "code/systems/cpp"),
    ("```zig", "code/systems/c-zig"),
    ("```c\n", "code/systems/c-zig"),
    ("```c\r", "code/systems/c-zig"),
    ("```svelte", "code/web/svelte"),
    ("```typescript", "code/web/typescript"),
    ("```tsx", "code/web/typescript"),
    ("```ts\n", "code/web/typescript"),
    ("```ts\r", "code/web/typescript"),
    ("```javascript", "code/web/typescript"),
    ("```jsx", "code/web/typescript"),
    ("```js\n", "code/web/typescript"),
    ("```js\r", "code/web/typescript"),
    ("```dart", "code/app/mobile"),
    ("```swift", "code/app/mobile"),
    ("```kotlin", "code/app/mobile"),
    ("```python", "code/backend/python"),
    ("```py\n", "code/backend/python"),
    ("```py\r", "code/backend/python"),
    ("```go\n", "code/backend/go"),
    ("```golang", "code/backend/go"),
    ("```sql", "code/query/sql"),
    ("```hcl", "code/infra/devops"),
    ("```terraform", "code/infra/devops"),
    ("```dockerfile", "code/infra/devops"),
    ("```nix", "code/infra/devops"),
    ("```gdscript", "code/game/gdscript"),
    ("```glsl", "code/shader/graphics"),
    ("```wgsl", "code/shader/graphics"),
    ("```hlsl", "code/shader/graphics"),
    ("```verilog", "code/hardware/hdl"),
    ("```systemverilog", "code/hardware/hdl"),
    ("```vhdl", "code/hardware/hdl"),
    ("```lean", "code/formal/proof"),
    ("```coq", "code/formal/proof"),
    ("```solidity", "code/security/audit"),
    ("```usda", "spatial-3d/scene/openusd"),
    ("```usd", "spatial-3d/scene/openusd"),
    ("```openscad", "spatial-3d/cad/parametric"),
    ("```svg", "art-2d/vector/svg"),
    ("```mermaid", "art-2d/vector/svg"),
    ("```latex", "writing/academic/scientific"),
    ("```tex\n", "writing/academic/scientific"),
    ("```lilypond", "music/symbolic/composition"),
];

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

/// Extract hierarchical capability facets and required modalities from plain prompt text.
pub fn extract_prompt_facets(
    prompt: &str,
    system: Option<&str>,
    facet_or_task_hint: Option<&str>,
) -> RequestFacetAnalysis {
    let mut mods = vec![Modality::Text];
    let mut candidates: Vec<(FacetPath, usize, Option<Tier>)> = Vec::new();

    // 1. Explicit facet or task hint takes highest priority when non-generic.
    if let Some(hint) = facet_or_task_hint.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((fp, seed)) = resolve_freeform_facet(hint) {
            if fp.as_str() != "general" {
                if let Some(s) = seed {
                    for &m in s.required_modalities {
                        push_unique_mod(&mut mods, m);
                    }
                }
                candidates.push((fp, 1_000, seed.map(|s| s.default_tier)));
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

    // 2. Explicit code/DSL fence detection.
    for &(fence, target_path) in CODE_FENCE_FACETS {
        if lower.contains(fence) {
            if let Some(fp) = FacetPath::parse(target_path) {
                let tier = super::taxonomy::lookup_seed_facet(target_path).map(|s| s.default_tier);
                candidates.push((fp, 600, tier));
            }
        }
    }

    // 3. OpenUSD inline stage header detection (`#usda 1.0`, `def Xform`, `over "Prim"`).
    if lower.contains("#usda ")
        || (lower.contains("def xform ") && lower.contains("prepend references"))
    {
        if let Some(fp) = FacetPath::parse("spatial-3d/scene/openusd") {
            candidates.push((fp, 650, Some(Tier::Large)));
        }
    }

    // 4. Scan seed ontology aliases across the prompt text, preferring specific deep leaves.
    for seed in all_seed_facets() {
        let mut matched_len = 0usize;
        let mut hit_count = 0usize;
        for &alias in seed.aliases {
            if contains_token_phrase(&lower, alias) {
                hit_count += 1;
                matched_len = matched_len.max(alias.len());
            }
        }
        if hit_count > 0 {
            if let Some(fp) = FacetPath::parse(seed.path) {
                let depth_bonus = fp.depth() * 40;
                let score = 100 + depth_bonus + matched_len * 8 + hit_count * 15;
                candidates.push((fp, score, Some(seed.default_tier)));
            }
        }
    }

    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.depth().cmp(&a.0.depth())));

    let (primary, suggested_tier) = match candidates.first() {
        Some((fp, _, tier)) => (fp.clone(), *tier),
        None => (FacetPath::parse("general").expect("general facet"), None),
    };

    if let Some(seed) = super::taxonomy::lookup_seed_facet(primary.as_str()) {
        for &m in seed.required_modalities {
            push_unique_mod(&mut mods, m);
        }
    }

    let mut secondary = Vec::new();
    for (fp, _, _) in candidates.into_iter().skip(1) {
        if fp != primary && secondary.len() < 4 {
            push_unique_facet(&mut secondary, fp);
        }
    }

    let strict_gate =
        mods.iter().copied().any(Modality::is_hard_media_gate) && facet_or_task_hint.is_some();

    RequestFacetAnalysis {
        primary_facet: primary,
        secondary_facets: secondary,
        required_modalities: mods,
        strict_modality_gate: strict_gate,
        suggested_tier,
    }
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
            if let Some(c) = map.get("content") {
                scan_content_modalities(c, mods, strict);
            }
        }
        _ => {}
    }
}

fn detect_tool_facets(body: &Value) -> (bool, Vec<FacetPath>) {
    let Some(tools) = body.get("tools").and_then(Value::as_array) else {
        return (false, Vec::new());
    };
    if tools.is_empty() {
        return (false, Vec::new());
    }
    let mut tool_names = String::new();
    for t in tools {
        let name = t
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .or_else(|| t.get("name").and_then(Value::as_str))
            .unwrap_or("");
        if !name.is_empty() {
            tool_names.push_str(&name.to_ascii_lowercase());
            tool_names.push(' ');
        }
    }
    let mut facets = Vec::new();
    for (needles, target) in [
        (
            &["blender", "bpy", "geometry_node", "mesh_"][..],
            "spatial-3d/dcc/blender",
        ),
        (
            &["openusd", "usd_", "usda", "prim_", "stage_"][..],
            "spatial-3d/scene/openusd",
        ),
        (
            &[
                "kwin",
                "wayland",
                "window_",
                "pointer_click",
                "screen_capture",
            ][..],
            "control/gui/desktop",
        ),
        (
            &["browser_", "navigate_page", "playwright", "dom_snapshot"][..],
            "control/gui/browser",
        ),
        (&["godot", "gdscript"][..], "code/game/gdscript"),
        (
            &["openscad", "cad_", "kicad", "pcb_"][..],
            "spatial-3d/cad/parametric",
        ),
        (&["rdkit", "smiles", "chem"][..], "research/science/domain"),
        (
            &["ledger", "journal_entry", "reconcil", "invoice"][..],
            "business/accounting/reconciliation",
        ),
    ] {
        if needles.iter().any(|n| tool_names.contains(n)) {
            if let Some(fp) = FacetPath::parse(target) {
                push_unique_facet(&mut facets, fp);
            }
        }
    }
    (true, facets)
}

/// Extract hierarchical facets and required modalities from a full JSON request body
/// (OpenAI chat/responses, Anthropic `/v1/messages`, embeddings, and MCP tool payloads).
pub fn extract_request_facets(
    body: &Value,
    prompt_text: &str,
    system_text: Option<&str>,
    facet_or_task_hint: Option<&str>,
) -> RequestFacetAnalysis {
    let mut analysis = extract_prompt_facets(prompt_text, system_text, facet_or_task_hint);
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
            Modality::VideoOut => Some("video/generation/synthesis"),
            Modality::Mesh3dOut => Some("spatial-3d/scene/openusd"),
            _ => None,
        };
        if let Some(df) = default_facet {
            let keep_specific = match media_tok {
                Modality::ImageOut => analysis.primary_facet.root_domain() == "art-2d",
                Modality::AudioOut => {
                    matches!(analysis.primary_facet.root_domain(), "audio" | "music")
                }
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

    let (has_tools, tool_facets) = detect_tool_facets(body);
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

    analysis.strict_modality_gate = strict;
    analysis
}
