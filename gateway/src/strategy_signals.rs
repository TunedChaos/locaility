// gateway/src/strategy_signals.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Prompt complexity, domain, and context-window signal analysis for automatic
//! local model and strategy selection (issue #30).

use serde::Serialize;
use serde_json::Value;

use crate::selector::Tier;

pub(crate) const OVERHEAD_TOKENS: usize = 32;
const DEFAULT_MAX_TOKENS: usize = 1024;
const LONG_CONTEXT_TOKENS: usize = 4096;

fn estimate_tokens(text: &str) -> usize {
    (text.chars().count() / 4).saturating_add(OVERHEAD_TOKENS)
}

fn contains_any(hay: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| hay.contains(n))
}

/// Workload signals extracted from a prompt, request body, or task metadata.
#[derive(Debug, Clone, Serialize)]
pub struct PromptSignalAnalysis {
    pub input_tokens: usize,
    pub min_context_tokens: usize,
    pub signals: Vec<String>,
    pub inferred_task: String,
    pub inferred_tier: Tier,
    pub step: Option<i64>,
    pub steps_declared: Option<i64>,
    #[serde(default)]
    pub inferred_facet: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_modalities: Vec<String>,
    #[serde(default)]
    pub strict_modality_gate: bool,
}

impl PromptSignalAnalysis {
    pub fn has_signal(&self, name: &str) -> bool {
        self.signals.iter().any(|s| s == name)
    }

    pub fn is_complex(&self) -> bool {
        matches!(
            self.inferred_task.as_str(),
            "coding" | "reasoning" | "review"
        ) || self.has_signal("architecture")
            || self.has_signal("long_context")
            || self.has_signal("critique")
    }
}

/// Extract complexity, domain, and context-window signals from a prompt.
pub fn analyze_prompt(
    prompt: &str,
    system: Option<&str>,
    task_hint: Option<&str>,
    step: Option<i64>,
    steps_declared: Option<i64>,
    max_tokens: Option<usize>,
) -> PromptSignalAnalysis {
    let mut text = String::new();
    if let Some(s) = system {
        text.push_str(s);
        text.push('\n');
    }
    if let Some(h) = task_hint {
        text.push_str(h);
        text.push('\n');
    }
    text.push_str(prompt);
    let lower = text.to_ascii_lowercase();

    let input_tokens = estimate_tokens(&text);
    let min_context_tokens = input_tokens.saturating_add(max_tokens.unwrap_or(DEFAULT_MAX_TOKENS));

    let mut signals: Vec<String> = Vec::new();
    let mut push = |name: &str| {
        if !signals.iter().any(|s| s == name) {
            signals.push(name.to_string());
        }
    };

    let has_code_keywords = contains_any(
        &lower,
        &[
            "fn ",
            "def ",
            "class ",
            "impl ",
            "struct ",
            "interface ",
            "refactor",
            "compile error",
            "segfault",
        ],
    );
    let has_code_lang_fence = contains_any(
        &lower,
        &[
            "```rust",
            "```python",
            "```py\n",
            "```py\r",
            "```typescript",
            "```ts\n",
            "```ts\r",
            "```javascript",
            "```js\n",
            "```js\r",
            "```go\n",
            "```go\r",
            "```cpp",
            "```c++",
            "```c\n",
            "```c\r",
            "```java\n",
            "```java\r",
            "```sql",
            "```sh\n",
            "```sh\r",
            "```bash",
            "```svelte",
        ],
    );
    let has_data_or_doc_fence = contains_any(
        &lower,
        &[
            "```json",
            "```yaml",
            "```yml",
            "```toml",
            "```xml",
            "```csv",
            "```log",
            "```txt",
            "```text",
            "```md",
            "```markdown",
        ],
    );
    let is_light_fence_only = prompt.contains("```")
        && input_tokens < 1200
        && !has_code_keywords
        && !has_code_lang_fence
        && (has_data_or_doc_fence
            || contains_any(
                &lower,
                &[
                    "triage",
                    "classify",
                    "extract ",
                    "format json",
                    "summarize",
                    "label ",
                    "docstring",
                    "write ",
                    "draft ",
                    "documentation",
                    "readme",
                ],
            ));
    if has_code_keywords || has_code_lang_fence || (prompt.contains("```") && !is_light_fence_only)
    {
        push("code");
    } else if prompt.contains("```") {
        push("structured_snippet");
    }
    if contains_any(&lower, &["@@ -", "diff --git", "+++ b/", "--- a/"]) {
        push("diff");
    }
    if contains_any(
        &lower,
        &["traceback", "stack trace", "panic", "exception", "stderr"],
    ) {
        push("log");
    }
    if contains_any(
        &lower,
        &[
            "triage",
            "classify",
            "extract ",
            "format json",
            "summarize",
            "label ",
        ],
    ) {
        push("triage");
    }
    if contains_any(
        &lower,
        &[
            "step by step",
            "prove ",
            "derive ",
            "root cause",
            "diagnose",
            "algorithm",
            "complexity",
        ],
    ) {
        push("reasoning");
    }
    if contains_any(
        &lower,
        &[
            "critique",
            "flaws",
            "weaknesses",
            "improve this",
            "counterargument",
            "tradeoff",
        ],
    ) {
        push("critique");
    }
    if contains_any(&lower, &["code review", "review ", "audit ", "security "]) {
        push("review");
    }
    if contains_any(
        &lower,
        &[
            "architecture",
            "design doc",
            "system design",
            "migration plan",
        ],
    ) {
        push("architecture");
    }
    if contains_any(
        &lower,
        &[
            "write ",
            "draft ",
            "essay",
            "article",
            "documentation",
            "readme",
        ],
    ) {
        push("writing");
    }
    if input_tokens >= LONG_CONTEXT_TOKENS {
        push("long_context");
    }
    if steps_declared.is_some_and(|n| n > 1) || step.is_some_and(|s| s > 0) {
        push("multi_step");
    }

    let hinted = task_hint.map(str::to_ascii_lowercase).unwrap_or_default();
    let inferred_task = if contains_any(&hinted, &["coding", "code", "debug", "fix", "implement"])
        || signals
            .iter()
            .any(|s| s == "code" || s == "diff" || s == "architecture")
    {
        "coding"
    } else if contains_any(&hinted, &["review", "audit"]) || signals.iter().any(|s| s == "review") {
        "review"
    } else if contains_any(&hinted, &["reason", "logic", "math", "architect"])
        || signals.iter().any(|s| s == "reasoning" || s == "critique")
    {
        "reasoning"
    } else if contains_any(
        &hinted,
        &["triage", "extract", "classify", "lint", "summary"],
    ) || signals.iter().any(|s| s == "triage" || s == "log")
    {
        "triage"
    } else if contains_any(&hinted, &["writing", "docs", "edit", "prose"])
        || signals.iter().any(|s| s == "writing")
    {
        "writing"
    } else {
        "general"
    };

    let inferred_tier = if matches!(inferred_task, "coding" | "reasoning" | "review")
        || signals.iter().any(|s| s == "architecture")
    {
        Tier::Large
    } else if inferred_task == "triage" && input_tokens < LONG_CONTEXT_TOKENS {
        Tier::Small
    } else if inferred_task == "writing"
        || input_tokens >= LONG_CONTEXT_TOKENS
        || signals.iter().any(|s| s == "structured_snippet")
    {
        Tier::Medium
    } else {
        Tier::Small
    };

    let facet_info = crate::facets::extract_prompt_facets(prompt, system, task_hint);
    let mut final_task = inferred_task.to_string();
    let mut final_tier = inferred_tier;
    if final_task == "general" && facet_info.primary_facet.as_str() != "general" {
        final_task = facet_info.primary_facet.as_str().to_string();
        if let Some(ft) = facet_info.suggested_tier {
            final_tier = final_tier.max(ft);
        }
    }

    PromptSignalAnalysis {
        input_tokens,
        min_context_tokens,
        signals,
        inferred_task: final_task,
        inferred_tier: final_tier,
        step,
        steps_declared,
        inferred_facet: facet_info.primary_facet.as_str().to_string(),
        required_modalities: facet_info
            .required_modalities
            .iter()
            .map(|m| m.as_str().to_string())
            .collect(),
        strict_modality_gate: facet_info.strict_modality_gate,
    }
}

fn json_text_parts(value: &Value, out: &mut String) {
    match value {
        Value::String(s) => {
            out.push_str(s);
            out.push('\n');
        }
        Value::Array(items) => {
            for item in items {
                json_text_parts(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                out.push_str(text);
                out.push('\n');
            } else if let Some(content) = map.get("content") {
                json_text_parts(content, out);
            }
        }
        _ => {}
    }
}

/// Extract prompt signals and token budget from an OpenAI/Anthropic/Responses
/// JSON request body.
pub fn analyze_request_body(
    body: &Value,
    task_hint: Option<&str>,
    step: Option<i64>,
    steps_declared: Option<i64>,
) -> PromptSignalAnalysis {
    let mut system = body
        .get("system")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut text = String::new();
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            let mut part = String::new();
            json_text_parts(msg.get("content").unwrap_or(&Value::Null), &mut part);
            if role == "system" {
                match &mut system {
                    Some(s) => s.push_str(&part),
                    None => system = Some(part),
                }
            } else {
                text.push_str(&part);
            }
        }
    } else {
        if let Some(p) = body.get("prompt") {
            json_text_parts(p, &mut text);
        }
        if let Some(i) = body.get("input") {
            json_text_parts(i, &mut text);
        }
    }
    let max_tokens = body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .and_then(Value::as_u64)
        .map(|v| v as usize);
    let mut base = analyze_prompt(
        &text,
        system.as_deref(),
        task_hint,
        step,
        steps_declared,
        max_tokens,
    );
    let req_facets =
        crate::facets::extract_request_facets(body, &text, system.as_deref(), task_hint);
    base.inferred_facet = req_facets.primary_facet.as_str().to_string();
    base.required_modalities = req_facets
        .required_modalities
        .iter()
        .map(|m| m.as_str().to_string())
        .collect();
    base.strict_modality_gate = req_facets.strict_modality_gate;
    if req_facets.strict_modality_gate {
        if let Some(ft) = req_facets.suggested_tier {
            base.inferred_tier = ft;
        }
    }
    if base.inferred_task == "general" && base.inferred_facet != "general" {
        base.inferred_task = base.inferred_facet.clone();
        if !req_facets.strict_modality_gate {
            if let Some(ft) = req_facets.suggested_tier {
                base.inferred_tier = base.inferred_tier.max(ft);
            }
        }
    }
    base
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_json_and_markdown_fences_do_not_jump_to_large_tier() {
        let triage = analyze_prompt(
            "Extract the category from this snippet:\n```json\n{\"status\": 200}\n```",
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(triage.inferred_task, "triage");
        assert_eq!(triage.inferred_tier, Tier::Small);

        let snippet = analyze_prompt(
            "Format this config block:\n```yaml\nport: 8080\n```",
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(snippet.inferred_tier, Tier::Medium);

        let rust_code = analyze_prompt(
            "Implement parser:\n```rust\nfn parse() {}\n```",
            None,
            None,
            None,
            None,
            None,
        );
        assert_eq!(rust_code.inferred_task, "coding");
        assert_eq!(rust_code.inferred_tier, Tier::Large);
    }
}
