// crates/locaility-domain/src/bandit/strategy_signals.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Prompt complexity, domain, and context-window signal analysis for automatic
//! local model and strategy selection (issue #30).

use serde::Serialize;
use serde_json::Value;

use crate::selector::Tier;

pub const OVERHEAD_TOKENS: usize = 32;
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

const BLAST_RADIUS_FILES_THRESHOLD: usize = 4;
const LARGE_DIFF_LINES_THRESHOLD: usize = 180;
const LARGE_DIFF_MIN_FILES: usize = 2;

/// Structured high-risk signal evaluation shared by up-front strategy planning
/// and post-edit `locaility review-packet` cross-model audit gating.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AuditRiskAssessment {
    pub high_risk: bool,
    pub reasons: Vec<String>,
    pub code_files_changed: usize,
    pub added_code_lines: usize,
}

fn push_unique(vec: &mut Vec<String>, item: &str) {
    if !vec.iter().any(|x| x == item) {
        vec.push(item.to_string());
    }
}

fn scan_line_risk_reasons(lower_line: &str, reasons: &mut Vec<String>) {
    if lower_line.contains("todo/fixme") {
        return;
    }
    let words: Vec<&str> = lower_line
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has_seg = |targets: &[&str]| words.iter().any(|w| targets.contains(w));

    if has_seg(&["unsafe", "transmute"]) || lower_line.contains("raw pointer") {
        push_unique(reasons, "unsafe_code");
    }
    if has_seg(&[
        "auth",
        "authn",
        "authz",
        "oauth",
        "jwt",
        "hmac",
        "csrf",
        "xss",
        "argon2",
        "bcrypt",
        "pbkdf2",
        "ed25519",
        "chacha20",
        "chacha20poly1305",
        "mtls",
        "rbac",
        "privilege",
        "injection",
    ]) || contains_any(
        lower_line,
        &[
            "bearer token",
            "auth token",
            "jwt_token",
            "signing_key",
            "secret_guard",
            "access control",
            "sql injection",
            "command injection",
            "verify_hmac",
        ],
    ) {
        push_unique(reasons, "security_auth");
    }
    if has_seg(&[
        "mutex",
        "rwlock",
        "atomic",
        "atomicbool",
        "atomicu64",
        "atomicusize",
        "atomici64",
        "semaphore",
        "deadlock",
        "condvar",
    ]) || contains_any(
        lower_line,
        &[
            "data race",
            "race condition",
            "tokio::select",
            "send + sync",
        ],
    ) {
        push_unique(reasons, "concurrency");
    }
}

/// Evaluate whether an up-front task prompt carries high-risk signals warranting
/// an independent cross-model critic pass in `balanced` mode.
pub fn assess_prompt_audit_risk(
    prompt: &str,
    system: Option<&str>,
    task_hint: Option<&str>,
    analysis: &PromptSignalAnalysis,
) -> AuditRiskAssessment {
    let mut combined = String::new();
    if let Some(s) = system {
        combined.push_str(s);
        combined.push('\n');
    }
    if let Some(h) = task_hint {
        combined.push_str(h);
        combined.push('\n');
    }
    combined.push_str(prompt);
    let lower = combined.to_ascii_lowercase();

    let mut reasons = Vec::new();
    scan_line_risk_reasons(&lower, &mut reasons);
    if analysis.has_signal("architecture")
        || contains_any(
            &lower,
            &[
                "schema migration",
                "database migration",
                "interface-contract",
            ],
        )
    {
        push_unique(&mut reasons, "architecture_migration");
    }
    AuditRiskAssessment {
        high_risk: !reasons.is_empty(),
        reasons,
        code_files_changed: 0,
        added_code_lines: 0,
    }
}

/// Evaluate whether a post-edit unified Git diff + untracked file list warrants
/// an author-distinct cross-model audit pass.
pub fn assess_diff_audit_risk(diff: &str, untracked_files: &[String]) -> AuditRiskAssessment {
    let mut code_files = std::collections::BTreeSet::new();
    for rel in untracked_files {
        if crate::verify_receipt::is_code_affecting_path(rel) {
            code_files.insert(rel.trim().trim_start_matches("./").to_string());
        }
    }

    let mut reasons = Vec::new();
    let mut in_code_file = false;
    let mut added_code_lines = 0usize;

    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let rel = rest
                .strip_prefix("b/")
                .or_else(|| rest.strip_prefix('b').map(|q| q.trim_start_matches('/')))
                .unwrap_or(rest)
                .trim();
            if rel == "/dev/null" || rel.is_empty() {
                in_code_file = false;
            } else {
                in_code_file = crate::verify_receipt::is_code_affecting_path(rel);
                if in_code_file {
                    code_files.insert(rel.to_string());
                }
            }
            continue;
        }
        if !in_code_file || line.starts_with("+++") {
            continue;
        }
        if let Some(added) = line.strip_prefix('+') {
            added_code_lines += 1;
            let lower = added.to_ascii_lowercase();
            scan_line_risk_reasons(&lower, &mut reasons);
        }
    }

    let code_files_changed = code_files.len();
    if code_files_changed >= BLAST_RADIUS_FILES_THRESHOLD {
        push_unique(&mut reasons, "multi_file_blast_radius");
    }
    if added_code_lines >= LARGE_DIFF_LINES_THRESHOLD && code_files_changed >= LARGE_DIFF_MIN_FILES
    {
        push_unique(&mut reasons, "large_code_diff");
    }

    AuditRiskAssessment {
        high_risk: !reasons.is_empty(),
        reasons,
        code_files_changed,
        added_code_lines,
    }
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

    #[test]
    fn router_config_audit_defaults_are_backward_compatible() {
        let cfg = crate::config::RouterConfig::default();
        assert!(cfg.auto_audit_enabled);
        assert!((cfg.audit_confidence_threshold - 0.88).abs() < 1e-9);
        assert!((cfg.critic_diversity_bonus - 0.06).abs() < 1e-9);
    }

    #[test]
    fn prompt_audit_risk_flags_unsafe_auth_concurrency_and_ignores_routine_helpers() {
        let routine_p = "Add a helper function to format ISO timestamps.";
        let routine_a = analyze_prompt(routine_p, None, Some("coding"), None, None, None);
        let routine_risk = assess_prompt_audit_risk(routine_p, None, Some("coding"), &routine_a);
        assert!(!routine_risk.high_risk);
        assert!(routine_risk.reasons.is_empty());

        let risky_p = "Implement unsafe RwLock JWT HMAC token validator in Rust.";
        let risky_a = analyze_prompt(risky_p, None, Some("coding"), None, None, None);
        let risky = assess_prompt_audit_risk(risky_p, None, Some("coding"), &risky_a);
        assert!(risky.high_risk);
        assert!(risky.reasons.iter().any(|r| r == "unsafe_code"));
        assert!(risky.reasons.iter().any(|r| r == "security_auth"));
        assert!(risky.reasons.iter().any(|r| r == "concurrency"));
    }

    #[test]
    fn diff_audit_risk_flags_unsafe_blast_radius_and_ignores_markdown_only_diffs() {
        let docs_only = "\
diff --git a/README.md b/README.md
--- a/README.md
+++ b/README.md
@@ -1,2 +1,4 @@
+unsafe RwLock JWT token documentation example
";
        let docs_risk = assess_diff_audit_risk(docs_only, &["docs/notes.md".to_string()]);
        assert!(!docs_risk.high_risk);
        assert_eq!(docs_risk.code_files_changed, 0);
        assert_eq!(docs_risk.added_code_lines, 0);

        let unsafe_diff = "\
diff --git a/gateway/src/auth.rs b/gateway/src/auth.rs
--- a/gateway/src/auth.rs
+++ b/gateway/src/auth.rs
@@ -10,2 +10,5 @@
+    unsafe { std::ptr::read_volatile(ptr) };
+    let guard = cache_mutex.lock().unwrap();
+    verify_hmac_signature(jwt_token)?;
";
        let r = assess_diff_audit_risk(
            unsafe_diff,
            &[
                "gateway/src/a.rs".to_string(),
                "gateway/src/b.rs".to_string(),
                "gateway/src/c.rs".to_string(),
            ],
        );
        assert!(r.high_risk);
        assert_eq!(r.code_files_changed, 4);
        assert_eq!(r.added_code_lines, 3);
        assert!(r.reasons.iter().any(|x| x == "unsafe_code"));
        assert!(r.reasons.iter().any(|x| x == "concurrency"));
        assert!(r.reasons.iter().any(|x| x == "security_auth"));
        assert!(r.reasons.iter().any(|x| x == "multi_file_blast_radius"));

        let mut large_diff = String::from("+++ b/gateway/src/one.rs\n@@ -1,0 +1,100 @@\n");
        for i in 0..100 {
            large_diff.push_str(&format!("+let v_{i} = {i};\n"));
        }
        large_diff.push_str("+++ b/gateway/src/two.rs\n@@ -1,0 +1,90 @@\n");
        for i in 0..90 {
            large_diff.push_str(&format!("+let w_{i} = {i};\n"));
        }
        let large_r = assess_diff_audit_risk(&large_diff, &[]);
        assert!(large_r.high_risk);
        assert_eq!(large_r.code_files_changed, 2);
        assert_eq!(large_r.added_code_lines, 190);
        assert!(large_r.reasons.iter().any(|x| x == "large_code_diff"));
    }
}
