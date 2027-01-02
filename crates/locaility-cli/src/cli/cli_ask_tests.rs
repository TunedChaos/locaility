// crates/locaility-cli/src/cli/cli_ask_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

#[test]
fn splits_think_blocks_and_json_fences() {
    let (ans, think) = split_think("<think>plan</think>\nfinal answer");
    assert_eq!(ans, "final answer");
    assert_eq!(think, "plan");
    assert_eq!(
        strip_json_fence("```json\n{\"ok\":true}\n```"),
        "{\"ok\":true}"
    );
}

#[test]
fn parses_agent_flag() {
    let argv: Vec<String> = ["qwen4", "--agent", "my-agent", "hi"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let opts = parse_ask_args(&argv).unwrap();
    assert_eq!(opts.agent.as_deref(), Some("my-agent"));
    // Without the flag the agent stays unset for later resolution.
    let argv: Vec<String> = ["qwen4", "hi"].iter().map(|s| s.to_string()).collect();
    assert_eq!(parse_ask_args(&argv).unwrap().agent, None);
}

#[test]
fn resolve_agent_flag_env_then_default() {
    // One test owns LOCAILITY_AGENT so parallel tests never race on it.
    std::env::remove_var("LOCAILITY_AGENT");
    // Explicit value wins over everything.
    assert_eq!(resolve_agent(Some("flag-agent"), "llm-ask"), "flag-agent");
    // Empty or whitespace-only explicit values fall through.
    assert_eq!(resolve_agent(Some(""), "llm-ask"), "llm-ask");
    assert_eq!(resolve_agent(Some("  "), "llm-ask"), "llm-ask");
    // Env wins over the default when no explicit value.
    std::env::set_var("LOCAILITY_AGENT", "env-agent");
    assert_eq!(resolve_agent(None, "llm-ask"), "env-agent");
    // Explicit still beats env.
    assert_eq!(resolve_agent(Some("flag-agent"), "llm-ask"), "flag-agent");
    // Empty explicit falls back to env.
    assert_eq!(resolve_agent(Some(""), "llm-ask"), "env-agent");
    // An empty env value falls through to the default.
    std::env::set_var("LOCAILITY_AGENT", "");
    assert_eq!(resolve_agent(None, "llm-ask"), "llm-ask");
    std::env::remove_var("LOCAILITY_AGENT");
}

#[test]
fn task_headers_do_not_inject_volatile_pid_nanos_prompt_id() {
    let h1 = task_headers("ask-100-111", 1, 1);
    let h2 = task_headers("ask-200-222", 1, 1);
    // task_headers must NOT emit a volatile X-LOCAILITY-Prompt-Id tied to pid/nanos task_id,
    // or if present, identical prompts across retries must share the same prompt UUID.
    let pid1 = h1.iter().find(|(k, _)| *k == "X-LOCAILITY-Prompt-Id");
    let pid2 = h2.iter().find(|(k, _)| *k == "X-LOCAILITY-Prompt-Id");
    assert_eq!(
        pid1, pid2,
        "task_headers must not emit different X-LOCAILITY-Prompt-Id values per process/nanos"
    );
}
