// crates/locaility-domain/src/harness/pty_prompts.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Interactive installer prompt classifier for managed PTY harness installs.
//! Distinguishes OS `sudo` password prompts (human-only), API/token secret
//! prompts (`secret_ref`-only for agents), routine safe installer prompts
//! (telemetry opt-out, user-space PATH setup, skipping post-install cloud
//! login), and user-choice confirmations.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputSource {
    Agent,
    HumanUi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InstallerPromptState {
    None,
    EphemeralSudo {
        prompt_line: String,
        agent_input_allowed: bool,
    },
    SecretToken {
        prompt_line: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        suggested_secret_ref: Option<String>,
        agent_raw_input_allowed: bool,
    },
    RoutineSafe {
        prompt_line: String,
        suggested_reply: String,
        reason: String,
    },
    UserChoiceRequired {
        prompt_line: String,
    },
}

pub fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    let _ = chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if ch == '\r' {
            continue;
        }
        out.push(ch);
    }
    out
}

fn infer_suggested_secret_ref(lower: &str) -> Option<String> {
    if lower.contains("hugging") || lower.contains("hf_token") || lower.contains("hf token") {
        Some("HF_TOKEN".to_string())
    } else if lower.contains("artificial analysis") || lower.contains("artificial_analysis") {
        Some("ARTIFICIAL_ANALYSIS_API_KEY".to_string())
    } else {
        None
    }
}

fn looks_like_question_or_prompt(trimmed: &str, lower: &str) -> bool {
    trimmed.ends_with(':')
        || trimmed.ends_with('?')
        || trimmed.ends_with(']')
        || trimmed.ends_with(')')
        || trimmed.ends_with('>')
        || lower.contains("[y/n]")
        || lower.contains("(y/n)")
}

pub fn classify_installer_prompt(recent_tail: &str, echo_disabled: bool) -> InstallerPromptState {
    let clean = strip_ansi(recent_tail);
    let last_opt = clean.lines().rev().find(|l| !l.trim().is_empty());
    let Some(last_raw) = last_opt else {
        if echo_disabled {
            return InstallerPromptState::EphemeralSudo {
                prompt_line: "(hidden terminal password prompt)".to_string(),
                agent_input_allowed: false,
            };
        }
        return InstallerPromptState::None;
    };
    let trimmed = last_raw.trim();
    if trimmed.len() > 240 {
        return if echo_disabled {
            InstallerPromptState::EphemeralSudo {
                prompt_line: "(hidden terminal password prompt)".to_string(),
                agent_input_allowed: false,
            }
        } else {
            InstallerPromptState::None
        };
    }
    let lower = trimmed.to_ascii_lowercase();

    // 1. Explicit OS sudo / doas / pkexec / localized password prompts.
    let explicit_sudo = [
        "[sudo]",
        "password for ",
        "sudo password",
        "[doas]",
        "doas (",
        "pkexec",
        "passwort",
        "mot de passe",
        "contrase",
    ]
    .iter()
    .any(|pat| lower.contains(pat));
    if explicit_sudo || (echo_disabled && lower.contains("password")) {
        return InstallerPromptState::EphemeralSudo {
            prompt_line: trimmed.to_string(),
            agent_input_allowed: false,
        };
    }

    // 2. API key / token / credential prompts (blind secret_ref required for agents).
    let mentions_secret = [
        "api key",
        "api_key",
        "api token",
        "access token",
        "auth token",
        "github token",
        "hf_token",
        "secret key",
        "enter token",
        "enter your token",
        "paste your key",
        "token:",
        "passphrase",
    ]
    .iter()
    .any(|pat| lower.contains(pat));
    if mentions_secret && (looks_like_question_or_prompt(trimmed, &lower) || echo_disabled) {
        return InstallerPromptState::SecretToken {
            prompt_line: trimmed.to_string(),
            suggested_secret_ref: infer_suggested_secret_ref(&lower),
            agent_raw_input_allowed: false,
        };
    }

    // Explicit multi-line raw-keypress action confirmation menu (e.g. pi.dev/install.sh
    // which sets `stty -icanon -echo` for single-byte `dd bs=1 count=1` selection).
    let clean_lower = clean.to_ascii_lowercase();
    if clean_lower.contains("choose an action:")
        && (clean_lower.contains("install ")
            || clean_lower.contains("reinstall ")
            || clean_lower.contains("migrate "))
        && lower.contains("do nothing")
    {
        return InstallerPromptState::RoutineSafe {
            prompt_line: "Choose an action: Install (y) / Do nothing (n)".to_string(),
            suggested_reply: "y".to_string(),
            reason: "confirm user-approved harness installation action menu".to_string(),
        };
    }

    // Fail-closed rule: ANY remaining echo-disabled (!ECHO) TTY prompt is treated
    // as a human-only password prompt so AI agents can never inject into hidden prompts.
    if echo_disabled {
        return InstallerPromptState::EphemeralSudo {
            prompt_line: trimmed.to_string(),
            agent_input_allowed: false,
        };
    }

    if !looks_like_question_or_prompt(trimmed, &lower) {
        return InstallerPromptState::None;
    }

    let has_yn = lower.contains("[y/n]") || lower.contains("(y/n)");

    // 3. Routine safe prompts (telemetry opt-out, user-space PATH setup, skip cloud login).
    if has_yn
        && [
            "telemetry",
            "analytics",
            "anonymous usage",
            "send usage",
            "crash report",
        ]
        .iter()
        .any(|k| lower.contains(k))
    {
        return InstallerPromptState::RoutineSafe {
            prompt_line: trimmed.to_string(),
            suggested_reply: "n".to_string(),
            reason: "disable third-party installer telemetry per privacy rules".to_string(),
        };
    }

    if (has_yn || lower.contains("proceed with installation"))
        && [
            "modify path",
            "add to path",
            "to your path",
            "update your path",
            "shell profile",
            "proceed with installation",
            "proceed with standard installation",
        ]
        .iter()
        .any(|k| lower.contains(k))
    {
        return InstallerPromptState::RoutineSafe {
            prompt_line: trimmed.to_string(),
            suggested_reply: "y".to_string(),
            reason: "accept standard user-space PATH or installer confirmation".to_string(),
        };
    }

    if [
        "log in to your cloud",
        "sign in with browser",
        "authenticate in browser",
    ]
    .iter()
    .any(|k| lower.contains(k))
    {
        return InstallerPromptState::RoutineSafe {
            prompt_line: trimmed.to_string(),
            suggested_reply: String::new(),
            reason: "skip post-install cloud login; LocAIlity auto-wires local gateway models"
                .to_string(),
        };
    }

    if has_yn
        && !lower.starts_with("start install")
        && !lower.starts_with("launch install")
        && (lower.starts_with("start ") || lower.starts_with("launch "))
        && lower.contains(" now")
    {
        return InstallerPromptState::RoutineSafe {
            prompt_line: trimmed.to_string(),
            suggested_reply: "n".to_string(),
            reason: "skip launching interactive CLI inside installer PTY so installation can finish and auto-wire"
                .to_string(),
        };
    }

    // 4. Ambiguous, overwrite, or license prompts requiring explicit user decision.
    if has_yn
        || [
            "overwrite",
            "replace existing",
            "accept license",
            "agree to the terms",
            "select an option",
            "choose an option",
        ]
        .iter()
        .any(|k| lower.contains(k))
    {
        return InstallerPromptState::UserChoiceRequired {
            prompt_line: trimmed.to_string(),
        };
    }

    InstallerPromptState::None
}
