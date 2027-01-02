// crates/locaility-domain/src/setup/preferences_copy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Plain-English labels, option summaries, and platform scope topology for
//! `locaility configure` and the Web Control Panel (`PreferencesPanel.svelte`).

/// How an agentic software platform scopes its sessions and rules.
pub struct PrefKey {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// "enum", "number", or "time_range".
    pub kind: &'static str,
    pub choices: &'static [&'static str],
    pub default: &'static str,
}

pub const PREF_KEYS: &[PrefKey] = &[
    PrefKey {
        id: "scope_agents",
        label: "Individual AI agents and bots",
        description: "For AI systems that spin up separate named, persistent, scheduled, or \
                      orchestrated agents or bots with their own identity or memory (such as \
                      Grok Bot, OpenClaw, Letta, Hermes Agent, or Google Antigravity \
                      Orchestrator): choose whether all of them use LocAIlity, only the current \
                      one does, or each new one asks first.",
        kind: "enum",
        choices: &["all", "this-agent", "ask-new"],
        default: "ask-new",
    },
    PrefKey {
        id: "scope_projects",
        label: "Project and folder workspaces",
        description: "For coding tools working inside code folders and repositories on this \
                      computer (such as Claude Code, Codex, Cursor, opencode, Grok Build, or \
                      Antigravity in a repo): choose whether LocAIlity applies in every project, \
                      only the current project, or asks when you open a new project.",
        kind: "enum",
        choices: &["global", "project", "ask-new"],
        default: "ask-new",
    },
    PrefKey {
        id: "cloud_fallback",
        label: "When local models need cloud help",
        description: "What to do if a task is too large or difficult for your local models: ask \
                      you first, fall back to a cloud AI automatically, or stay strictly local.",
        kind: "enum",
        choices: &["ask", "auto", "never"],
        default: "ask",
    },
    PrefKey {
        id: "model_downloads",
        label: "Downloading new AI models",
        description: "Always ask before downloading a model to disk, or allow automatic \
                      downloads for models up to the size limit below.",
        kind: "enum",
        choices: &["ask", "auto"],
        default: "ask",
    },
    PrefKey {
        id: "model_download_limit_gib",
        label: "Automatic download size limit (GiB)",
        description: "Largest model size (in GiB) that can download automatically when \
                      model_downloads is set to auto. Set to 0 so every download still asks.",
        kind: "number",
        choices: &[],
        default: "0",
    },
    PrefKey {
        id: "heavy_gpu",
        label: "Heavy graphics card (GPU) jobs",
        description: "Allow heavy background GPU work such as speed benchmarks anytime, or only \
                      during your quiet-hours window when you are away.",
        kind: "enum",
        choices: &["anytime", "quiet-hours"],
        default: "quiet-hours",
    },
    PrefKey {
        id: "quiet_hours",
        label: "Quiet-hours time window",
        description: "Local 24-hour time window (HH:MM-HH:MM, for example 02:00-08:00) when \
                      heavy GPU jobs may run. A start time later than the end crosses midnight.",
        kind: "time_range",
        choices: &[],
        default: "02:00-08:00",
    },
    PrefKey {
        id: "networked_nodes",
        label: "Other computers on your network",
        description: "Allow LocAIlity to run local models across other paired worker computers \
                      on your LAN or Tailscale network. Off unless you turn it on.",
        kind: "enum",
        choices: &["off", "on"],
        default: "off",
    },
    PrefKey {
        id: "updates",
        label: "LocAIlity software updates",
        description: "Update manually yourself, get notified when a new release is ready, or \
                      install verified updates automatically after automated CI checks pass.",
        kind: "enum",
        choices: &["manual", "notify", "auto"],
        default: "notify",
    },
    PrefKey {
        id: "usage_log",
        label: "Local usage and savings log",
        description: "Keep a private local log of local versus cloud requests so the dashboard \
                      can show your local share and estimated cost savings.",
        kind: "enum",
        choices: &["on", "off"],
        default: "on",
    },
    PrefKey {
        id: "profile_posture",
        label: "Model speed vs quality balance",
        description: "Default tuning posture for model parameter profiles: eco (faster and lower \
                      power), balanced (recommended default), or quality (extra reasoning \
                      headroom).",
        kind: "enum",
        choices: &["eco", "balanced", "quality"],
        default: "balanced",
    },
    PrefKey {
        id: "profile_sync",
        label: "Community model profile updates",
        description: "Download SHA-256 verified model tuning profiles from \
                      TunedChaos/locaility-profiles during install, update, and model downloads \
                      (never during AI prompts).",
        kind: "enum",
        choices: &["on", "off"],
        default: "on",
    },
];

/// Non-prompted advanced security and hook preferences accepted by `locaility configure --set`.
pub const OPTIONAL_PREF_KEYS: &[PrefKey] = &[
    PrefKey {
        id: "require_attestation",
        label: "Require cryptographic build attestation",
        description: "Strictly require GitHub OIDC SLSA v1 build-provenance verification via \
                      'gh attestation verify' whenever downloading remote profiles or binaries.",
        kind: "enum",
        choices: &["off", "on"],
        default: "off",
    },
    PrefKey {
        id: "hook_enforcement",
        label: "Pre-tool hook enforcement level",
        description: "Lifecycle hook delegation enforcement mode: enforce (default, blocks unwrapped test/build commands and unconsulted delegatable code edits while failing open when gateway is offline), warn (non-blocking notices), or off.",
        kind: "enum",
        choices: &["off", "warn", "enforce"],
        default: "enforce",
    },
    PrefKey {
        id: "subagent_policy",
        label: "Subagent local-first enforcement",
        description: "How hooks handle host subagent spawns: deny-incapable (default, blocks subagents that cannot reach LocAIlity while allowlisting host-UI subagents), rewrite (auto-upgrades incapable subagents to LocAIlity-capable ones where supported), strict-ask (also prompts before host-UI subagents), or off.",
        kind: "enum",
        choices: &["deny-incapable", "rewrite", "strict-ask", "off"],
        default: "deny-incapable",
    },
    PrefKey {
        id: "auto_trial",
        label: "Weekly idle sandbox trials",
        description: "Weekly quiet/idle trial scope: off (default, zero-download checks only), harnesses (isolated temp-HOME sandbox trials), or all (sandbox harnesses plus top Pareto model challengers).",
        kind: "enum",
        choices: &["off", "harnesses", "all"],
        default: "off",
    },
];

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
        ("subagent_policy", "deny-incapable") => "Block incapable",
        ("subagent_policy", "rewrite") => "Auto-upgrade",
        ("subagent_policy", "strict-ask") => "Ask on all",
        ("subagent_policy", "off") => "Off",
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
        ("subagent_policy", "deny-incapable") => {
            "Block subagents that cannot reach LocAIlity while allowing host-UI subagents and requiring capable subagents to use LocAIlity"
        }
        ("subagent_policy", "rewrite") => {
            "Auto-upgrade incapable subagents to LocAIlity-capable ones where supported (falling back to block on hosts without input rewrite)"
        }
        ("subagent_policy", "strict-ask") => {
            "Block incapable subagents and prompt for confirmation even on allowlisted host-UI subagents"
        }
        ("subagent_policy", "off") => {
            "Disable subagent-spawn and subagent-stop hook checks"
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
