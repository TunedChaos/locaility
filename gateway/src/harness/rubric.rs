// gateway/src/harness/rubric.rs
//! Multi-axis selection rubric, wire/MCP format declarations, pairing hints,
//! and graveyard exclusion schema for the LocAIlity harness catalog.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HarnessTier {
    Recommended,
    #[default]
    Verified,
    Community,
    Utility,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WireStrategy {
    #[default]
    Auto,
    JsonOpencode,
    JsonGoose,
    JsonCrush,
    JsonNanocoder,
    JsonCodePuppy,
    JsoncOctofriend,
    TomlCodex,
    TomlKimi,
    TomlVibe,
    TomlCodewhale,
    YamlAider,
    YamlPiModels,
    YamlContinue,
    YamlAichat,
    YamlLlm,
    EnvProfile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpFormat {
    JsonOpencode,
    JsonMcpServers,
    TomlMcpServers,
    YamlGoose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ComplexityTier {
    SuperSimple,
    #[default]
    MostlySimple,
    SlightlyComplex,
    Complex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyTier {
    StepGated,
    #[default]
    CheckpointGated,
    Bounded,
    Headless,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryTier {
    None,
    #[default]
    Retry,
    Resumable,
    Durable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RubricRating {
    #[default]
    Unknown,
    None,
    Basic,
    Strong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HookRating {
    #[default]
    Unknown,
    None,
    Partial,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PromptOptRating {
    #[default]
    Unknown,
    None,
    Configurable,
    Native,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LicenseClass {
    #[default]
    OpenSource,
    SourceAvailable,
    Proprietary,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct HarnessRubric {
    pub complexity: ComplexityTier,
    pub autonomy: AutonomyTier,
    pub recovery: RecoveryTier,
    pub sandboxing: RubricRating,
    pub context_memory: RubricRating,
    pub lifecycle_hooks: HookRating,
    pub prompt_optimization: PromptOptRating,
    pub license_class: LicenseClass,
}

fn default_edit_format() -> String {
    "tool_call".to_string()
}

fn default_min_context() -> usize {
    16384
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct PairingHints {
    pub min_params_b: Option<f64>,
    #[serde(default = "default_edit_format")]
    pub edit_format: String,
    #[serde(default = "default_min_context")]
    pub min_context_tokens: usize,
    #[serde(default)]
    pub low_ram_friendly: bool,
}

impl Default for PairingHints {
    fn default() -> Self {
        Self {
            min_params_b: None,
            edit_format: default_edit_format(),
            min_context_tokens: default_min_context(),
            low_ram_friendly: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct GraveyardEntry {
    pub id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub github_id: Option<String>,
    pub status: String,
    pub reason: String,
    #[serde(default)]
    pub replacement_id: Option<String>,
}

impl GraveyardEntry {
    pub fn matches_query(&self, q: &str) -> bool {
        let needle = q.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return false;
        }
        self.id.eq_ignore_ascii_case(&needle)
            || self
                .github_id
                .as_deref()
                .is_some_and(|g| g.eq_ignore_ascii_case(&needle))
            || self
                .aliases
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&needle))
    }
}
