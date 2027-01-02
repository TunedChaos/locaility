// crates/locaility-cli/src/bench/submit_suites.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical SHA-256 digests, specialty facet mappings, and schema allowlists
//! for `locaility bench submit` (`TunedChaos/locaility-benchmarks` parity).

pub const CANONICAL_AB_TASKS_SHA256: &str =
    "7c137ebd0a95e339dcc0757461de4683777b26acd12c8e69229c97760f3612c8";

/// Return `(tasks_sha256, default_facet)` for known deterministic benchmark suites.
pub fn canonical_suite_meta(suite_version: &str) -> (&'static str, Option<&'static str>) {
    const TABLE: &[(&str, &str, &str)] = &[
        (
            "openusd-3d-v1",
            "1a0d541c6ef7a5c8bb5d28e23b9e0ca5306e846ae6e1707d72bc53dd31c081f4",
            "spatial-3d/scene/openusd",
        ),
        (
            "gui-control-v1",
            "76e68621962050486e45ba9adb6f411c7d23c4a2b32ad6eddaa322fe40634d51",
            "control/gui/desktop",
        ),
        (
            "vector-2d-v1",
            "cc4062bb2c7e2d45a0865a57cebf4b913f6b3eafa0140d75adf0a53f8e6dbf90",
            "art-2d/vector/svg",
        ),
        (
            "analytics-v1",
            "1684ab7852e7998e9522c18110a71303fc0fbce0616b1ba4c780ba9a5a6f02c8",
            "analytics/data/statistics",
        ),
        (
            "accounting-v1",
            "61a2e28b1fac9b5b38e4e438caa5d0b39362b099170df3e3a2edc7d03a47737c",
            "business/accounting/reconciliation",
        ),
        (
            "code-rust-v1",
            "cdb1fe59c8361f57c4826040fdaae32894f8373d92ece9ebaf6bc342cfb285ba",
            "code/systems/rust",
        ),
        (
            "code-typescript-v1",
            "5bcbf37683e1c1a35023a8e7119cf563e2ec69add0834a765345f093f3d3a95d",
            "code/web/typescript",
        ),
        (
            "research-synthesis-v1",
            "b1a1bf5da55a3d31c59dcbf38bbb38d8b5863fe54d429695eebcd9d23b7f935d",
            "research/synthesis/literature",
        ),
        (
            "vision-vqa-v1",
            "28ea7a349ac485e657c041311d00df6567ff8964a33d39750ffefb864fb88940",
            "vision/understanding/vqa",
        ),
        (
            "audio-speech-v1",
            "c39099b1f8d9490ab3a1e33b12dad423ef80a7d84e784cdfb9e5711765dc92e7",
            "audio/speech/stt",
        ),
        (
            "audio-stt-v1",
            "4fd2361f0e38c2b9358c09ea38a5e0ef5a730b78a4e935f39dc20f22a09b3f11",
            "audio/speech/stt",
        ),
        (
            "audio-tts-v1",
            "9d771a83e0c259b201948cf94c1258e9b71e1650f2964018b3c4602875e3c1a2",
            "audio/speech/tts",
        ),
        (
            "image-gen-v1",
            "6e19b385a204d912f7384c05e82a16b30f92c8415d07a39b4816c2f05e9a37d4",
            "art-2d/raster/illustration",
        ),
        (
            "dcc-3d-v1",
            "fd6e23e38406010184e3e60f21945fb5ec72a61277cf153a616beb6fb770e148",
            "spatial-3d/dcc",
        ),
        (
            "shaders-render-v1",
            "403cfaa08e29f2b0f7dd1b33e314f3410809a5e7b8cf3c914fe47f55cbb6eece",
            "spatial-3d/render/shaders",
        ),
        (
            "cad-eda-v1",
            "954bfcfb0962ccbe3ce49e23783557cee784868358ade5b0eb7414405af7120e",
            "engineering/cad/parametric",
        ),
        (
            "game-engines-v1",
            "bb159a58c6500bd7bffcfee00c8c9c5c7590aab5056021b5266120f00808bbee",
            "code/game",
        ),
        (
            "science-gis-quantum-v1",
            "2fe9cc61c982692707d08f62fd25b8075dd38efeb70f37ac654e723d15d15f4b",
            "research/science/domain",
        ),
        (
            "systems-security-re-v1",
            "fe492522f29d3ea301c4e5084b03b866ebca4d8ff4e24b1a8c232920c87b2116",
            "code/security/reverse-engineering",
        ),
        (
            "office-data-v1",
            "823df2d5034b0b43f640ddc11e8eb0c920d5ab903accd1c7e05c03536cddfaf9",
            "office/document/automation",
        ),
    ];
    TABLE
        .iter()
        .find(|(id, _, _)| *id == suite_version)
        .map_or((CANONICAL_AB_TASKS_SHA256, None), |(_, sha, facet)| {
            (*sha, Some(*facet))
        })
}

pub(super) const ALLOWED_PROVIDERS: &[&str] = &[
    "local",
    "anthropic",
    "openai",
    "gemini",
    "openrouter",
    "deepseek",
    "mistral",
    "xai",
    "cohere",
    "groq",
    "together",
    "fireworks",
    "bedrock",
    "vertex",
    "azure",
    "perplexity",
];

pub(super) const ALLOWED_BACKENDS: &[&str] =
    &["vulkan", "cuda", "metal", "rocm", "sycl", "cpu", "cloud"];
pub(super) const ALLOWED_RUNTIMES: &[&str] = &["llamacpp", "vllm", "ollama", "mlx", "cloud"];
