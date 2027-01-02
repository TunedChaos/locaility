// crates/locaility-domain/src/hooks/guards_heavy.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Heavy build, test, linter, and preflight shell command detector for
//! `PreToolUse` enforcement (redirects unwrapped commands to `llm-use run`).

fn strip_shell_prefixes<'a>(mut tokens: &'a [&'a str]) -> &'a [&'a str] {
    while let Some(&first) = tokens.first() {
        if first.contains('=') && !first.starts_with('-') {
            tokens = &tokens[1..];
            continue;
        }
        if matches!(first, "time" | "nice" | "env") {
            tokens = &tokens[1..];
            continue;
        }
        break;
    }
    tokens
}

fn is_heavy_segment(tokens: &[&str]) -> bool {
    let tokens = strip_shell_prefixes(tokens);
    let Some(&bin_raw) = tokens.first() else {
        return false;
    };
    if tokens
        .iter()
        .any(|t| matches!(*t, "--help" | "-h" | "--version" | "-V" | "--list"))
    {
        return false;
    }
    let bin = bin_raw.rsplit('/').next().unwrap_or(bin_raw);
    let sub = tokens.get(1).copied().unwrap_or("");
    let sub2 = tokens.get(2).copied().unwrap_or("");
    match bin {
        "cargo" => {
            matches!(
                sub,
                "test" | "clippy" | "build" | "check" | "bench" | "nextest"
            ) || (sub == "xtask" && matches!(sub2, "preflight" | "playwright"))
        }
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "test" | "build" | "lint" | "check" | "typecheck")
                || (sub == "run"
                    && matches!(
                        sub2,
                        "test" | "build" | "lint" | "check" | "typecheck" | "verify"
                    ))
        }
        "node" => tokens.contains(&"--test"),
        "release-preflight.sh" | "run-dashboard-playwright.sh" => true,
        "sh" | "bash" => tokens.iter().skip(1).any(|t| {
            let b = t.rsplit('/').next().unwrap_or(t);
            matches!(b, "release-preflight.sh" | "run-dashboard-playwright.sh")
        }),
        "pytest" => true,
        "python" | "python3" => sub == "-m" && sub2 == "pytest",
        "uv" => sub == "run" && sub2 == "pytest",
        "go" => matches!(sub, "test" | "build"),
        "golangci-lint" => sub == "run",
        "mvn" => matches!(sub, "test" | "package" | "verify"),
        "gradle" | "gradlew" => matches!(sub, "test" | "build" | "check"),
        _ => false,
    }
}

/// Detect raw verbose test/build/lint commands that should be wrapped in
/// `llm-use run --errors-only -- <cmd>` (or MCP `locaility_run`).
pub fn unwrapped_heavy_shell_cmd(cmd: &str) -> Option<String> {
    if std::env::var("LOCAILITY_IN_RUN").as_deref() == Ok("1") {
        return None;
    }
    let lower = cmd.to_ascii_lowercase();
    if lower.contains("llm-use run") {
        return None;
    }
    for seg in crate::hooks::shell_split::split_shell_segments(cmd) {
        let lower_seg = seg.to_ascii_lowercase();
        let tokens: Vec<&str> = lower_seg.split_whitespace().collect();
        if tokens.is_empty() || tokens.first() == Some(&"cd") {
            continue;
        }
        if is_heavy_segment(&tokens) {
            return Some(format!(
                "LocAIlity rule: wrap verbose test/build/lint commands in llm-use so local models unload cleanly and only error slices return. Run instead: llm-use run --errors-only -- {}",
                cmd.trim()
            ));
        }
    }
    None
}
