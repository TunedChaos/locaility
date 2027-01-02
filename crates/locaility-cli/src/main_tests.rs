// crates/locaility-cli/src/main_tests.rs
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

#[test]
fn module_layering_boundaries_hold_for_crate_extraction() {
    use std::fs;
    use std::path::{Path, PathBuf};

    fn rs_files(dir: &Path) -> Vec<PathBuf> {
        if !dir.is_dir() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let entries =
            fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.extend(rs_files(&path));
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
        out
    }

    let assert_clean = |label: &str, dir: PathBuf, needles: &[&str]| {
        for file in rs_files(&dir) {
            let body = fs::read_to_string(&file)
                .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
            for needle in needles {
                assert!(
                    !body.contains(needle),
                    "{label}: {} must not contain `{needle}`",
                    file.display()
                );
            }
        }
    };

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");
    let crates_dir = manifest_dir.parent().unwrap_or(manifest_dir);

    for hw_dir in [
        src.join("hardware"),
        crates_dir.join("locaility-core/src/hardware"),
    ] {
        assert!(
            !hw_dir.join("reserve_gate.rs").exists(),
            "reserve_gate.rs belongs in scheduler/, not {}",
            hw_dir.display()
        );
        assert_clean(
            "hardware must not implement Scheduler",
            hw_dir,
            &["impl crate::scheduler::Scheduler", "impl Scheduler"],
        );
    }

    for node_dir in [
        src.join("node"),
        crates_dir.join("locaility-server/src/node"),
    ] {
        assert_clean(
            "node must not reach into interactive CLI plumbing",
            node_dir,
            &["cli_install::prompt_line", "cli_kit::take_opt_val"],
        );
    }
}

#[test]
fn locaility_core_crate_owns_foundational_primitives() {
    assert_eq!(locaility_core::kit::VERSION, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        locaility_core::crypto::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        locaility_core::config::Config::default().schema_version,
        locaility_core::schema::CONFIG_SCHEMA_VERSION
    );
    let gw_clock = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/clock.rs");
    assert!(
        !gw_clock.exists(),
        "clock.rs must live in crates/locaility-core, not {}",
        gw_clock.display()
    );
}

#[test]
fn locaility_domain_crate_owns_routing_profiles_rules_and_platforms() {
    let dir = locaility_core::kit::test_env::unique_temp_dir("domain-crate-test");
    let plats =
        locaility_domain::platforms::load_platforms(&dir).expect("platforms.json loads in domain");
    assert!(
        plats.len() >= 20,
        "expected >= 20 platforms, got {}",
        plats.len()
    );
    let _ = std::fs::remove_dir_all(&dir);

    let gw_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for moved in ["facets", "rules", "setup", "service"] {
        assert!(
            !gw_src.join(moved).exists(),
            "{moved} must live in crates/locaility-domain, not {}",
            gw_src.display()
        );
    }
}

#[test]
fn locaility_server_and_cli_crates_retire_gateway() {
    assert_eq!(env!("CARGO_PKG_NAME"), "locaility-cli");
    let _router_fn: fn(locaility_server::state::AppState) -> axum::Router =
        locaility_server::router;
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    assert!(
        !repo_root.join("gateway").join("Cargo.toml").exists(),
        "legacy gateway/ crate must be retired in favor of crates/locaility-server and crates/locaility-cli"
    );
    let stability =
        std::fs::read_to_string(repo_root.join("STABILITY.md")).expect("read STABILITY.md");
    assert!(
        !stability.contains("gateway/"),
        "STABILITY.md must reference crates/* paths instead of retired gateway/ paths"
    );
}
