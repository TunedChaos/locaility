// gateway/src/main_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit tests for gateway CLI parsing and multi-call argv[0] dispatch.

use std::path::PathBuf;

use super::*;

fn args(v: &[&str]) -> Result<Args, String> {
    parse_args(v.iter().map(|s| s.to_string()))
}

#[test]
fn parses_flags() {
    let a = args(&["--config", "c.toml", "--state-dir=/tmp/s", "--port", "9"]).unwrap();
    assert_eq!(a.config.unwrap(), PathBuf::from("c.toml"));
    assert_eq!(a.state_dir.unwrap(), PathBuf::from("/tmp/s"));
    assert_eq!(a.port, Some(9));
    assert!(a.host.is_none());
}

#[test]
fn rejects_bad_input() {
    assert!(args(&["--port", "x"]).is_err());
    assert!(args(&["--bogus"]).is_err());
    assert!(args(&["--config"]).is_err());
    assert_eq!(args(&["--help"]).err().unwrap(), "");
}

#[test]
fn dispatches_multicall_argv0_and_subcommands() {
    assert_eq!(
        dispatch_mode("/usr/local/bin/llm-ask", Some("qwen4")),
        ("ask", false)
    );
    assert_eq!(dispatch_mode("llm-use.exe", Some("status")), ("use", false));
    assert_eq!(dispatch_mode("locaility-node", None), ("node", false));
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("ask")),
        ("ask", true)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("mcp")),
        ("mcp", true)
    );
    assert_eq!(dispatch_mode("locaility-mcp", None), ("mcp", false));
    assert_eq!(dispatch_mode("llm-find", Some("status")), ("find", false));
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("find")),
        ("find", true)
    );
    assert_eq!(
        dispatch_mode("/usr/local/bin/locaility", Some("detect")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("plan")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("service")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("harness")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("setup")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("doctor")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("hook")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("hooks")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("kit")),
        ("kit", true)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("--version")),
        ("kit", false)
    );
    assert_eq!(
        dispatch_mode("locaility-gateway", Some("--help")),
        ("gateway", false)
    );
    assert_eq!(
        dispatch_mode("/repo/.git/hooks/pre-push", Some("origin")),
        ("pre_push", false)
    );
    assert_eq!(dispatch_mode("pre-push.exe", None), ("pre_push", false));
}
