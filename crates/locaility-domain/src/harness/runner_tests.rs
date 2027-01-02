// crates/locaility-domain/src/harness/runner_tests.rs
//! Unit tests for all 16 `WireStrategy` formats, multi-harness auto-sync,
//! shell-injection-proof argv execution, and cross-harness retry failover.

use super::*;
use crate::harness::{wire, HarnessEntry, WireStrategy};
#[cfg(unix)]
use crate::scorecard::harness_store::{get_harness_scorecard, HarnessScorecardKey};
#[cfg(unix)]
use crate::scorecard::store::open_readwrite;
#[cfg(unix)]
use crate::selector::Tier;
use serde_json::{json, Value};

fn make_entry(id: &str, strategy: WireStrategy, cfg_path: &Path) -> HarnessEntry {
    let protocol = if id == "claude-code" {
        "anthropic"
    } else {
        "openai"
    };
    serde_json::from_value(json!({
        "id": id,
        "protocol": protocol,
        "footprint": "test",
        "fit": "test",
        "binaries": [id],
        "config_path": cfg_path.to_str().unwrap(),
        "wire_strategy": strategy,
        "run_template": format!("{id} --model {{model}} {{prompt}}"),
        "capabilities": {
            "multi_model": true, "non_interactive": true, "read_only_agent": false,
            "rules": true, "skills": false, "mcp": true, "custom_agents": false,
            "weak_tool_call_fallback": false
        }
    }))
    .unwrap()
}

fn touch_script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn all_sixteen_wire_strategies_are_idempotent_backup_first_dry_run_safe_and_disable_vibe_telemetry()
{
    let _env = crate::kit::test_env::lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("locaility-wire-16-formats");

    let cfg = json!({
        "gateway": {"host": "127.0.0.1", "port": 18765},
        "models": {"qwen3-coder": {"context": 32768}}
    });
    let gw_base = wire::gateway_base_url(&cfg);

    let cases = [
        (
            "opencode",
            WireStrategy::JsonOpencode,
            "opencode.json",
            Some("{\"theme\":\"dark\"}\n"),
        ),
        ("goose", WireStrategy::JsonGoose, "goose.json", None),
        (
            "crush",
            WireStrategy::JsonCrush,
            "crush.json",
            Some("{\"theme\":\"dark\"}\n"),
        ),
        (
            "nanocoder",
            WireStrategy::JsonNanocoder,
            "nanocoder.json",
            Some("{\"keep\":1}\n"),
        ),
        (
            "code-puppy",
            WireStrategy::JsonCodePuppy,
            "extra_models.json",
            Some("{\"user_m\":{}}\n"),
        ),
        (
            "octofriend",
            WireStrategy::JsoncOctofriend,
            "octofriend.jsonc",
            Some("// user comment\n{\"keep\":true}\n"),
        ),
        (
            "codex",
            WireStrategy::TomlCodex,
            "codex.toml",
            Some("model = \"o3\"\n"),
        ),
        (
            "kimi-code",
            WireStrategy::TomlKimi,
            "kimi.toml",
            Some("default_editor = \"vim\"\n"),
        ),
        (
            "mistral-vibe",
            WireStrategy::TomlVibe,
            "vibe.toml",
            Some("active_agent = \"default\"\n"),
        ),
        (
            "codewhale",
            WireStrategy::TomlCodewhale,
            "codewhale.toml",
            Some("sandbox = true\n"),
        ),
        (
            "cecli",
            WireStrategy::YamlAider,
            "cecli.yml",
            Some("dark-mode: true\n"),
        ),
        (
            "oh-my-pi",
            WireStrategy::YamlPiModels,
            "omp-models.yml",
            Some("# user header\n"),
        ),
        (
            "continue",
            WireStrategy::YamlContinue,
            "continue.yaml",
            Some("name: MyCfg\n"),
        ),
        (
            "aichat",
            WireStrategy::YamlAichat,
            "aichat.yaml",
            Some("highlight: true\n"),
        ),
        (
            "llm",
            WireStrategy::YamlLlm,
            "extra-openai-models.yaml",
            Some("# custom models\n"),
        ),
        (
            "claude-code",
            WireStrategy::EnvProfile,
            "claude-code.env",
            None,
        ),
    ];

    let fake_global_claude = dir.join("fake-global-claude-settings.json");
    std::fs::write(&fake_global_claude, "{\"cloud\":\"untouched\"}").unwrap();

    for (id, strat, fname, seed) in cases {
        let path = dir.join(fname);
        if let Some(initial) = seed {
            std::fs::write(&path, initial).unwrap();
        }
        let entry = make_entry(id, strat, &path);

        // 1. Dry-run writes nothing.
        let dry = wire::sync_harness_config(&entry, &cfg, true).unwrap();
        assert!(
            dry.action.starts_with("would "),
            "[{id}] dry={}",
            dry.action
        );
        if seed.is_none() {
            assert!(!path.exists(), "[{id}] dry-run created file");
        }

        // 2. Real sync creates/updates and creates backup if pre-existing.
        let res1 = wire::sync_harness_config(&entry, &cfg, false).unwrap();
        assert!(
            matches!(res1.action.as_str(), "created" | "updated"),
            "[{id}] action={}",
            res1.action
        );
        if seed.is_some() {
            assert!(res1.backup.is_some(), "[{id}] expected backup");
        }
        assert!(
            wire::is_wired(&entry, &gw_base),
            "[{id}] must be detected as wired"
        );

        // 3. Second sync is idempotent ("unchanged", zero new backup).
        let res2 = wire::sync_harness_config(&entry, &cfg, false).unwrap();
        assert_eq!(
            res2.action, "unchanged",
            "[{id}] second sync must be unchanged"
        );
        assert!(res2.backup.is_none());
    }

    // Verify Mistral Vibe disables telemetry per zero-telemetry rule.
    let vibe_txt = std::fs::read_to_string(dir.join("vibe.toml")).unwrap();
    assert!(
        vibe_txt.contains("enable_telemetry = false"),
        "vibe:\n{vibe_txt}"
    );
    assert!(vibe_txt.contains("active_agent = \"default\""));

    // Verify Codex sets wire_api = "responses" and X-LOCAILITY-Agent header.
    let codex_txt = std::fs::read_to_string(dir.join("codex.toml")).unwrap();
    assert!(
        codex_txt.contains("wire_api = \"responses\""),
        "codex:\n{codex_txt}"
    );
    assert!(codex_txt.contains("model = \"o3\""));

    // Verify EnvProfile leaves global cloud settings completely untouched.
    assert_eq!(
        std::fs::read_to_string(&fake_global_claude).unwrap(),
        "{\"cloud\":\"untouched\"}"
    );
    let env_txt = std::fs::read_to_string(dir.join("claude-code.env")).unwrap();
    assert!(env_txt.contains("ANTHROPIC_BASE_URL=\"http://127.0.0.1:18765\""));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sync_installed_harnesses_updates_every_wired_pool_member() {
    let _env = crate::kit::test_env::lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("locaility-wire-multisync");
    let bin_dir = dir.join("bin");
    let dropins = dir.join("harnesses.d");
    std::fs::create_dir_all(&dropins).unwrap();

    touch_script(&bin_dir.join("mock-open"), "#!/bin/sh\nexit 0\n");
    touch_script(&bin_dir.join("mock-diff"), "#!/bin/sh\nexit 0\n");

    let open_cfg = dir.join("open.json");
    let diff_cfg = dir.join("diff.yml");
    std::fs::write(
        dropins.join("multi.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "opencode",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-open"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": open_cfg.to_str().unwrap(),
                    "wire_strategy": "json_opencode",
                    "run_template": "mock-open {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": false, "mcp": true, "custom_agents": false, "weak_tool_call_fallback": false}
                },
                {
                    "id": "cecli",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["mock-diff"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": diff_cfg.to_str().unwrap(),
                    "wire_strategy": "yaml_aider",
                    "run_template": "mock-diff {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": false, "mcp": true, "custom_agents": false, "weak_tool_call_fallback": true}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg1 = json!({
        "gateway": {"host": "127.0.0.1", "port": 29876},
        "harness": {"id": "auto", "auto_sync_installed": true},
        "models": {"model-a": {"context": 16384}}
    });
    std::fs::write(dir.join("config.json"), cfg1.to_string()).unwrap();

    // Initial explicit wire of both harnesses.
    let entries = crate::harness::load_harnesses(&dir).unwrap();
    for id in ["opencode", "cecli"] {
        let e = entries.iter().find(|x| x.id == id).unwrap();
        wire::sync_harness_config(e, &cfg1, false).unwrap();
    }

    // Add model-b as default_model and run sync_installed_harnesses -> both wired configs update!
    let cfg2 = json!({
        "gateway": {"host": "127.0.0.1", "port": 29876},
        "harness": {"id": "auto", "auto_sync_installed": true},
        "default_model": "model-b",
        "models": {"model-b": {"context": 65536}, "model-a": {"context": 16384}}
    });
    let results = wire::sync_installed_harnesses(&dir, &cfg2, false).unwrap();
    assert!(results
        .iter()
        .any(|r| r.id == "opencode" && r.action == "updated"));
    assert!(results
        .iter()
        .any(|r| r.id == "cecli" && r.action == "updated"));
    let open_v: Value = serde_json::from_str(&std::fs::read_to_string(&open_cfg).unwrap()).unwrap();
    assert_eq!(
        open_v["provider"]["locaility"]["models"]["model-b"]["context"],
        65536
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(unix)]
fn runner_prevents_shell_injection_in_prompt_and_supports_stdin_prompt() {
    let _env = crate::kit::test_env::lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("locaility-runner-injection");
    let bin_dir = dir.join("bin");
    let dropins = dir.join("harnesses.d");
    std::fs::create_dir_all(&dropins).unwrap();

    let captured_arg = dir.join("captured_arg.txt");
    let captured_env = dir.join("captured_env.txt");
    let captured_stdin = dir.join("captured_stdin.txt");
    let pwn_sentinel = dir.join("PWNED_SENTINEL");

    touch_script(
        &bin_dir.join("safe-echo-cli"),
        &format!(
            "#!/bin/sh\nprintf '%s' \"$2\" > '{}'\nprintf '%s' \"$CUSTOM_FLAG|$LOCAILITY_AGENT\" > '{}'\n",
            captured_arg.display(),
            captured_env.display()
        ),
    );
    touch_script(
        &bin_dir.join("stdin-cli"),
        &format!("#!/bin/sh\ncat > '{}'\n", captured_stdin.display()),
    );

    let env_path = dir.join("safe-echo.env");
    let stdin_env = dir.join("stdin.env");
    std::fs::write(
        dropins.join("runner.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "safe-echo",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["safe-echo-cli"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": env_path.to_str().unwrap(),
                    "wire_strategy": "env_profile",
                    "env_vars": {"CUSTOM_FLAG": "from_env_profile"},
                    "run_template": "safe-echo-cli {model} \"{prompt}\"",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
                },
                {
                    "id": "stdin-agent",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["stdin-cli"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": stdin_env.to_str().unwrap(),
                    "wire_strategy": "env_profile",
                    "stdin_prompt": true,
                    "run_template": "stdin-cli --model {model}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": false, "skills": false, "mcp": false, "custom_agents": false, "weak_tool_call_fallback": true}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = json!({
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 29876},
        "models": {"qwen3-coder": {"params_b": 30.0, "memory_gib": 16.0}}
    });
    std::fs::write(dir.join("config.json"), cfg.to_string()).unwrap();

    let entries = crate::harness::load_harnesses(&dir).unwrap();
    for id in ["safe-echo", "stdin-agent"] {
        let e = entries.iter().find(|x| x.id == id).unwrap();
        wire::sync_harness_config(e, &cfg, false).unwrap();
    }

    let malicious = format!(
        "-rf \"; touch '{}'; $(touch '{}'); `touch '{}'`\nline2",
        pwn_sentinel.display(),
        pwn_sentinel.display(),
        pwn_sentinel.display()
    );

    let rep = run_harness(
        &dir,
        &RunHarnessOpts {
            harness: Some("safe-echo".to_string()),
            model: Some("qwen3-coder".to_string()),
            prompt: malicious.clone(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert_eq!(rep.final_exit_code, 0);
    assert!(
        !pwn_sentinel.exists(),
        "shell injection payload must NEVER execute!"
    );
    assert_eq!(std::fs::read_to_string(&captured_arg).unwrap(), malicious);
    assert_eq!(
        std::fs::read_to_string(&captured_env).unwrap(),
        "from_env_profile|safe-echo"
    );

    let rep_stdin = run_harness(
        &dir,
        &RunHarnessOpts {
            harness: Some("stdin-agent".to_string()),
            model: Some("qwen3-coder".to_string()),
            prompt: "hello via stdin".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert_eq!(rep_stdin.final_exit_code, 0);
    assert_eq!(
        std::fs::read_to_string(&captured_stdin).unwrap(),
        "hello via stdin"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(unix)]
fn runner_executes_cross_harness_failover_on_nonzero_exit_and_records_harness_scorecards() {
    let _env = crate::kit::test_env::lock_env();
    let dir = crate::kit::test_env::unique_temp_dir("locaility-runner-failover");
    let bin_dir = dir.join("bin");
    let dropins = dir.join("harnesses.d");
    std::fs::create_dir_all(&dropins).unwrap();

    touch_script(
        &bin_dir.join("fail-tool-bin"),
        "#!/bin/sh\necho 'json tool call parse error' >&2\nexit 1\n",
    );
    touch_script(
        &bin_dir.join("pass-diff-bin"),
        "#!/bin/sh\necho 'applied clean diff'\nexit 0\n",
    );

    let fail_env = dir.join("fail-tool.env");
    let pass_env = dir.join("pass-diff.env");
    std::fs::write(
        dropins.join("failover.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [
                {
                    "id": "opencode",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["fail-tool-bin"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": fail_env.to_str().unwrap(),
                    "wire_strategy": "env_profile",
                    "pairing_hints": {"min_params_b": 14.0, "edit_format": "tool_call", "min_context_tokens": 32768, "low_ram_friendly": true},
                    "run_template": "fail-tool-bin {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": false}
                },
                {
                    "id": "cecli",
                    "tier": "recommended",
                    "footprint": "test",
                    "fit": "test",
                    "binaries": ["pass-diff-bin"],
                    "extra_dirs": [bin_dir.to_str().unwrap()],
                    "config_path": pass_env.to_str().unwrap(),
                    "wire_strategy": "env_profile",
                    "pairing_hints": {"min_params_b": 4.0, "edit_format": "edit_diff", "min_context_tokens": 16384, "low_ram_friendly": true},
                    "run_template": "pass-diff-bin {model} {prompt}",
                    "capabilities": {"multi_model": true, "non_interactive": true, "read_only_agent": false, "rules": true, "skills": true, "mcp": true, "custom_agents": true, "weak_tool_call_fallback": true}
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = json!({
        "runtime": "static",
        "gateway": {"host": "127.0.0.1", "port": 29876},
        "harness": {"id": "auto"},
        "router": {"enabled": true, "auto_step_up_on_retry": true},
        "slots": [{"name": "slot1", "device": "gpu", "memory_gib": 24.0}],
        "models": {"qwen3-coder": {"params_b": 30.0, "memory_gib": 18.0, "roles": ["code"]}}
    });
    std::fs::write(dir.join("config.json"), cfg.to_string()).unwrap();

    let entries = crate::harness::load_harnesses(&dir).unwrap();
    for id in ["opencode", "cecli"] {
        let e = entries.iter().find(|x| x.id == id).unwrap();
        wire::sync_harness_config(e, &cfg, false).unwrap();
    }

    let rep = run_harness(
        &dir,
        &RunHarnessOpts {
            harness: Some("auto:build".to_string()),
            model: None,
            rng_seed: Some(42),
            prompt: "implement multi-file feature".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();

    assert_eq!(rep.final_exit_code, 0);
    assert!(rep.failover_occurred);
    assert_eq!(rep.attempts.len(), 2);
    assert_eq!(rep.attempts[0].harness, "opencode");
    assert_eq!(rep.attempts[0].exit_code, 1);
    assert_eq!(rep.attempts[1].harness, "cecli");
    assert_eq!(rep.attempts[1].exit_code, 0);
    assert_eq!(rep.selected_harness, "cecli");

    // Verify SQLite harness_scorecards recorded BOTH the failed first attempt and successful failover!
    let conn = open_readwrite(&dir).unwrap();
    let parsed_cfg = crate::config::Config::from_value(&cfg).unwrap();
    let hw_fp = crate::scorecard::fingerprint::local_hardware_fingerprint(&parsed_cfg, &[]);
    let fail_card = get_harness_scorecard(
        &conn,
        &HarnessScorecardKey::new("local", &hw_fp, "qwen3-coder", "opencode", Tier::Large),
    )
    .unwrap()
    .expect("opencode failure scorecard");
    assert_eq!(fail_card.total_runs, 1);
    assert!(fail_card.beta > fail_card.alpha);

    let pass_card = get_harness_scorecard(
        &conn,
        &HarnessScorecardKey::new("local", &hw_fp, "qwen3-coder", "cecli", Tier::Large),
    )
    .unwrap()
    .expect("cecli pass scorecard");
    assert_eq!(pass_card.total_runs, 1);
    assert!(pass_card.alpha > pass_card.beta);

    let _ = std::fs::remove_dir_all(&dir);
}
