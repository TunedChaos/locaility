// gateway/src/setup/preferences_copy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Plain-English labels, option summaries, and platform scope topology for
//! `locaility configure` and the Web Control Panel (`PreferencesPanel.svelte`).

/// How an agentic software platform scopes its sessions and rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformScopeKind {
    /// Platforms built around named, persistent individual agents or bots
    /// (e.g. Grok Bot, OpenClaw, Letta, Hermes Agent, multi-persona hubs).
    AgentsOnly,
    /// Platforms that both work in local project folders and spin up
    /// standalone, scheduled, or orchestrated individual agents (e.g. Google
    /// Antigravity / Gemini 4 Orchestrator, Factory Droids, Goose), or when no
    /// single platform filter is active.
    Hybrid,
    /// Workspace-oriented coding CLIs and IDEs governed by global or
    /// per-repository rule files on disk (e.g. Codex, Claude Code, Grok Build,
    /// Gemini CLI, Cursor, opencode).
    ProjectsOnly,
}

/// Classify a `--platform` selector into its applicable scope dimension(s).
/// Unknown future platform identifiers default to `Hybrid` so no applicable
/// scope preference is accidentally hidden.
pub fn classify_platform_scope(platform: Option<&str>) -> PlatformScopeKind {
    let Some(raw) = platform.map(str::trim).filter(|s| !s.is_empty()) else {
        return PlatformScopeKind::Hybrid;
    };
    match raw.to_ascii_lowercase().as_str() {
        "agents" | "agent" | "bots" | "bot" | "multi-agent" | "grokbot" | "openclaw" | "letta"
        | "hermes" | "cagent" | "lindy" | "dust" | "relevance" | "anythingllm" | "librechat"
        | "open-webui" | "lobechat" | "khoj" => PlatformScopeKind::AgentsOnly,
        "projects" | "project" | "workspace" | "agents-md" | "grok" | "codex" | "claude"
        | "gemini" | "qwen" | "opencode" | "kilo" | "zed" | "copilot" | "windsurf" | "cline"
        | "roo" | "continue" | "kiro" | "junie" | "trae" | "crush" | "aider" | "cursor" => {
            PlatformScopeKind::ProjectsOnly
        }
        "hybrid" | "all" | "other" | "antigravity" | "agy" | "orchestrator" | "factory"
        | "goose" | "deepagents" => PlatformScopeKind::Hybrid,
        _ => PlatformScopeKind::Hybrid,
    }
}

pub const AGENT_SCOPE_QUESTION: &str =
    "How should LocAIlity apply to your standalone, persistent, or orchestrated AI agents and bots?";
pub const AGENT_SCOPE_OPTIONS: &[(&str, &str)] = &[
    (
        "all",
        "Have all standalone, persistent, or orchestrated AI agents and bots use LocAIlity from now on",
    ),
    (
        "this-agent",
        "Have only this individual AI agent or bot use LocAIlity from now on",
    ),
    (
        "ask-new",
        "Ask each time a new standalone, persistent, or orchestrated AI agent or bot runs",
    ),
];

/// Preserved for `locaility.configure.v1` `grokbot_question` compatibility.
pub const GROKBOT_QUESTION: &str = "How should LocAIlity apply to your Grok Bots?";
pub const GROKBOT_OPTIONS: &[(&str, &str)] = &[
    ("all", "Have all Grok Bots utilize LocAIlity from now on"),
    (
        "this-bot",
        "Have only this bot utilize LocAIlity from now on",
    ),
    (
        "ask-new",
        "Ask the user every time a new bot is created if they want to use LocAIlity on the new bot",
    ),
];

pub const PROJECT_QUESTION: &str =
    "Which project folders and code repositories should use LocAIlity?";
pub const PROJECT_OPTIONS: &[(&str, &str)] = &[
    ("global", "Use LocAIlity in every project or workspace"),
    ("project", "Use LocAIlity only in this project"),
    ("ask-new", "Ask in each new project or workspace"),
];

/// Short human-friendly button label for Web UI segmented controls and selects.
pub fn choice_short_label(key_id: &str, choice: &str) -> &'static str {
    match (key_id, choice) {
        ("scope_agents", "all") => "All agents",
        ("scope_agents", "this-agent" | "this-bot") => "This agent only",
        ("scope_agents", "ask-new") => "Ask each time",
        ("scope_projects", "global") => "All projects",
        ("scope_projects", "project") => "This project only",
        ("scope_projects", "ask-new") => "Ask each time",
        ("cloud_fallback", "ask") => "Ask first",
        ("cloud_fallback", "auto") => "Auto cloud",
        ("cloud_fallback", "never") => "Local only",
        ("model_downloads", "ask") => "Always ask",
        ("model_downloads", "auto") => "Auto under limit",
        ("heavy_gpu", "anytime") => "Anytime",
        ("heavy_gpu", "quiet-hours") => "Quiet hours",
        ("networked_nodes", "off") => "Off",
        ("networked_nodes", "on") => "On",
        ("updates", "manual") => "Manual",
        ("updates", "notify") => "Notify me",
        ("updates", "auto") => "Auto update",
        ("usage_log", "on") => "On",
        ("usage_log", "off") => "Off",
        ("profile_posture", "eco") => "Eco",
        ("profile_posture", "balanced") => "Balanced",
        ("profile_posture", "quality") => "Quality",
        ("profile_sync", "on") => "On",
        ("profile_sync", "off") => "Off",
        ("require_attestation", "off" | "false") => "Off",
        ("require_attestation", "on" | "true") => "Required",
        ("hook_enforcement", "off") => "Off",
        ("hook_enforcement", "warn") => "Warn only",
        ("hook_enforcement", "enforce") => "Enforce",
        ("auto_trial", "off") => "Off",
        ("auto_trial", "harnesses") => "Harnesses sandbox",
        ("auto_trial", "all") => "Harnesses + Pareto models",
        _ => match choice {
            "on" | "true" => "On",
            "off" | "false" => "Off",
            _ => "Option",
        },
    }
}

/// Plain-English explanation of a single enum choice for CLI prompts and Web UI.
pub fn choice_summary(key_id: &str, choice: &str) -> String {
    let table: &[(&str, &str)] = match key_id {
        "scope_agents" => AGENT_SCOPE_OPTIONS,
        "scope_projects" => PROJECT_OPTIONS,
        _ => &[],
    };
    if let Some((_, text)) = table.iter().find(|(c, _)| *c == choice) {
        return (*text).to_string();
    }
    let summary = match (key_id, choice) {
        ("scope_agents", "this-bot") => {
            "Have only this individual AI agent or bot use LocAIlity from now on"
        }
        ("cloud_fallback", "ask") => {
            "Ask for permission before sending work to a paid cloud AI when local models cannot finish it"
        }
        ("cloud_fallback", "auto") => {
            "Automatically fall back to a cloud AI when local models cannot finish a task, and log the fallback"
        }
        ("cloud_fallback", "never") => {
            "Keep all work strictly on local hardware; never fall back to a cloud AI"
        }
        ("model_downloads", "ask") => {
            "Always show the file size and ask for approval before downloading any new AI model"
        }
        ("model_downloads", "auto") => {
            "Automatically download needed models up to the size limit below; larger models still ask first"
        }
        ("heavy_gpu", "anytime") => {
            "Allow heavy GPU jobs such as hardware benchmarks to run at any time of day"
        }
        ("heavy_gpu", "quiet-hours") => {
            "Restrict heavy background GPU benchmarks to your configured quiet-hours window"
        }
        ("networked_nodes", "off") => {
            "Run models only on this computer and ignore other machines on your network"
        }
        ("networked_nodes", "on") => {
            "Allow LocAIlity to route local model jobs across paired worker computers on your network"
        }
        ("updates", "manual") => "Only check or install LocAIlity updates when you run an update yourself",
        ("updates", "notify") => "Let you know when a new LocAIlity version is ready and ask before updating",
        ("updates", "auto") => "Automatically install verified LocAIlity updates once automated CI checks pass",
        ("usage_log", "on") => "Record local versus cloud token counts locally so the dashboard can show savings",
        ("usage_log", "off") => "Do not record usage history in the local database",
        ("profile_posture", "eco") => "Favor faster responses and lower power/token use on supported model profiles",
        ("profile_posture", "balanced") => "Balance response quality, speed, and power use (recommended)",
        ("profile_posture", "quality") => "Give reasoning models extra token and thinking headroom for hard tasks",
        ("profile_sync", "on") => {
            "Refresh SHA-256 verified community model parameter profiles during install, update, and downloads"
        }
        ("profile_sync", "off") => "Use only built-in and manually configured model profiles (no remote sync)",
        ("require_attestation", "off" | "false") => {
            "Verify SHA-256 checksums; check GitHub SLSA build provenance automatically when gh CLI is signed in"
        }
        ("require_attestation", "on" | "true") => {
            "Strictly require cryptographic GitHub OIDC SLSA build attestation via gh CLI on remote downloads"
        }
        ("hook_enforcement", "off") => {
            "Disable pre-tool hook checks and allow all agent tool calls without interception"
        }
        ("hook_enforcement", "warn") => {
            "Allow tool calls while surfacing non-blocking reminders to use local models and llm-use run"
        }
        ("hook_enforcement", "enforce") => {
            "Enforce local-first delegation and llm-use run wrappers, automatically failing open when the gateway is stopped"
        }
        ("auto_trial", "off") => {
            "Run zero-download installed harness health checks and dry-run Pareto model checks only"
        }
        ("auto_trial", "harnesses") => {
            "During quiet/idle hours, also trial uninstalled harnesses inside an isolated temp sandbox"
        }
        ("auto_trial", "all") => {
            "During quiet/idle hours, run isolated sandbox harness trials and micro-bench top Pareto model challengers"
        }
        _ => return choice.to_string(),
    };
    summary.to_string()
}
