// crates/locaility-domain/src/harness/mod_tests.rs
//! Unit tests for the 44-harness catalog schema, rubric metadata, graveyard
//! integrity registry, platform mappings, `auto` config block, and custom drop-ins.

use super::*;
use serde_json::json;

fn det(id: &str, installed: bool) -> DetectedHarness {
    DetectedHarness {
        id: id.to_string(),
        installed,
        binary: None,
    }
}

fn entry(id: &str) -> HarnessEntry {
    serde_json::from_value(json!({
        "id": id,
        "footprint": "test",
        "fit": "test",
        "binaries": [format!("fake-{id}-binary")],
        "extra_dirs": [],
        "config_path": format!("~/.config/{id}/config.json"),
        "install_cmd": null,
        "run_template": "{prompt}",
        "read_only_template": null,
        "native_skill_dirs": [],
        "capabilities": {
            "multi_model": true, "non_interactive": true, "read_only_agent": false,
            "rules": true, "skills": false, "mcp": true, "custom_agents": false,
            "weak_tool_call_fallback": false
        }
    }))
    .unwrap()
}

#[test]
fn embedded_catalog_has_44_vetted_harnesses_across_four_tiers_with_rubrics() {
    let raw = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("rules/harnesses.json"),
    )
    .unwrap();
    let catalog: HarnessesCatalog = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        catalog.harnesses.len(),
        44,
        "expected 44 vetted harnesses in rules/harnesses.json"
    );

    let mut rec_count = 0usize;
    let mut ver_count = 0usize;
    let mut com_count = 0usize;
    let mut util_count = 0usize;

    for e in &catalog.harnesses {
        match e.tier {
            HarnessTier::Recommended => rec_count += 1,
            HarnessTier::Verified => ver_count += 1,
            HarnessTier::Community => com_count += 1,
            HarnessTier::Utility => util_count += 1,
        }
        assert!(
            !e.binaries.is_empty(),
            "[{}] must declare at least one binary",
            e.id
        );
        assert!(
            e.run_template.contains("{prompt}") || e.stdin_prompt,
            "[{}] run_template must accept {{prompt}} or use stdin_prompt",
            e.id
        );
        assert!(
            matches!(e.protocol.as_str(), "openai" | "responses" | "anthropic"),
            "[{}] unexpected protocol '{}'",
            e.id,
            e.protocol
        );
        assert!(
            e.rubric.sandboxing != RubricRating::Unknown,
            "[{}] rubric.sandboxing must be explicitly rated",
            e.id
        );
        assert!(
            e.rubric.context_memory != RubricRating::Unknown,
            "[{}] rubric.context_memory must be explicitly rated",
            e.id
        );
        let lic = e
            .licensing
            .as_ref()
            .unwrap_or_else(|| panic!("[{}] must declare structured licensing metadata", e.id));
        assert!(!lic.spdx_id.trim().is_empty(), "[{}] spdx_id empty", e.id);
        assert!(
            !lic.copyright_owner.trim().is_empty(),
            "[{}] copyright_owner empty",
            e.id
        );
        assert_eq!(lic.redistribution_policy, "user_fetched_only");
        if e.rubric.license_class != LicenseClass::OpenSource {
            assert!(
                lic.tos_notice.as_deref().is_some_and(|s| !s.is_empty()),
                "[{}] non-open-source harness must include tos_notice",
                e.id
            );
        }
    }

    assert_eq!(rec_count, 2);
    assert_eq!(ver_count, 20);
    assert_eq!(com_count, 18);
    assert_eq!(util_count, 4);
}

#[test]
fn aider_is_promoted_to_verified_with_uv_and_git_prereqs() {
    let dir = std::env::temp_dir().join("locaility-harness-aider-check");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let entries = load_harnesses(&dir).unwrap();
    let aider = entries.iter().find(|e| e.id == "aider").expect("aider");
    assert_eq!(aider.tier, HarnessTier::Verified);
    assert!(!aider.legacy);
    assert_eq!(aider.prereqs, vec!["uv".to_string(), "git".to_string()]);
    let cmd = aider.install_cmd.as_deref().expect("aider install_cmd");
    assert!(cmd.contains("uv tool install"));
    assert!(cmd.contains("aider-chat@latest"));
    assert!(
        !cmd.contains("aider.chat/install.sh"),
        "must not invoke aider.chat/install.sh which downgrades uv to 0.5.9"
    );

    let goose = entries.iter().find(|e| e.id == "goose").expect("goose");
    assert!(goose
        .install_cmd
        .as_deref()
        .unwrap_or_default()
        .contains("aaif-goose/goose"));

    let hermes = entries.iter().find(|e| e.id == "hermes").expect("hermes");
    assert_eq!(
        hermes.install_cmd.as_deref(),
        Some("curl -fsSL https://hermesagent.com/install.sh | bash -s -- --skip-setup")
    );

    let swe = entries
        .iter()
        .find(|e| e.id == "swe-agent")
        .expect("swe-agent");
    let swe_cmd = swe.install_cmd.as_deref().expect("swe-agent install_cmd");
    assert!(
        swe_cmd.contains("git clone") && swe_cmd.contains("--editable"),
        "swe-agent must clone source and install --editable: {swe_cmd}"
    );
    let swe_win = swe
        .install_cmd_windows
        .as_deref()
        .expect("swe-agent install_cmd_windows");
    assert!(
        swe_win.contains("git clone") && swe_win.contains("--editable"),
        "swe-agent windows cmd must clone source and install --editable: {swe_win}"
    );

    let oi = entries
        .iter()
        .find(|e| e.id == "open-interpreter")
        .expect("open-interpreter");
    assert!(oi
        .install_cmd
        .as_deref()
        .unwrap_or_default()
        .contains("setuptools<81"));

    let ante = entries.iter().find(|e| e.id == "ante").expect("ante");
    assert!(
        ante.extra_dirs.iter().any(|d| d == "~/.ante/bin"),
        "ante extra_dirs must include ~/.ante/bin: {:?}",
        ante.extra_dirs
    );
    assert!(ante.run_template.contains(" -p "));

    let mimo = entries
        .iter()
        .find(|e| e.id == "mimo-code")
        .expect("mimo-code");
    assert!(
        mimo.extra_dirs.iter().any(|d| d == "~/.mimocode/bin"),
        "mimo-code extra_dirs must include ~/.mimocode/bin: {:?}",
        mimo.extra_dirs
    );

    let pi = entries.iter().find(|e| e.id == "pi").expect("pi");
    assert!(pi.prereqs.iter().any(|p| p == "npm"));
    assert_eq!(
        pi.install_cmd_windows.as_deref(),
        Some("npm install -g @earendil-works/pi-coding-agent")
    );

    let omp = entries
        .iter()
        .find(|e| e.id == "oh-my-pi")
        .expect("oh-my-pi");
    assert_eq!(
        omp.install_cmd_windows.as_deref(),
        Some("npm install -g @oh-my-pi/pi-coding-agent")
    );

    let openhands = entries
        .iter()
        .find(|e| e.id == "openhands")
        .expect("openhands");
    assert_eq!(
        openhands.install_cmd.as_deref(),
        Some("uv tool install --force --python 3.12 --with authlib openhands")
    );
    assert!(openhands.run_template.contains("--override-with-envs"));
    assert_eq!(
        openhands.env_vars.get("LLM_BASE_URL").map(String::as_str),
        Some("{gw_base}")
    );

    let deepagents = entries
        .iter()
        .find(|e| e.id == "deepagents")
        .expect("deepagents");
    assert_eq!(
        deepagents.install_cmd.as_deref(),
        Some("uv tool install --force deepagents-code")
    );
    assert!(deepagents.binaries.iter().any(|b| b == "dcode"));

    let codex = entries.iter().find(|e| e.id == "codex").expect("codex");
    assert!(codex.run_template.contains("--approve-for-me"));
    assert!(!codex.run_template.contains("--full-auto"));

    let codewhale = entries
        .iter()
        .find(|e| e.id == "codewhale")
        .expect("codewhale");
    assert!(codewhale
        .read_only_template
        .as_deref()
        .unwrap_or_default()
        .contains("--permission-mode plan"));

    let octofriend = entries
        .iter()
        .find(|e| e.id == "octofriend")
        .expect("octofriend");
    assert!(octofriend.run_template.starts_with("octofriend prompt "));

    let vtcode = entries.iter().find(|e| e.id == "vtcode").expect("vtcode");
    assert!(vtcode
        .install_cmd
        .as_deref()
        .unwrap_or_default()
        .contains("--without-desktop"));
    assert!(vtcode.run_template.contains(" exec "));
    assert!(vtcode
        .read_only_template
        .as_deref()
        .unwrap_or_default()
        .contains("--dry-run"));

    let rpi = entries.iter().find(|e| e.id == "rpi").expect("rpi");
    assert_eq!(
        rpi.install_cmd.as_deref(),
        Some("cargo install --git https://github.com/bigfish1913/pi-rust rpi-cli --locked")
    );

    let dsh = entries
        .iter()
        .find(|e| e.id == "deepseek-harness")
        .expect("deepseek-harness");
    assert_eq!(
        dsh.install_cmd.as_deref(),
        Some("npm install -g @deepseek-ai/dsh")
    );
    assert_eq!(dsh.protocol, "anthropic");
    assert!(dsh.run_template.contains("--profile headless"));
    assert_eq!(
        dsh.env_vars.get("DEEPSEEK_BASE_URL").map(String::as_str),
        Some("{gw_root}")
    );

    let forge = entries
        .iter()
        .find(|e| e.id == "forgecode")
        .expect("forgecode");
    assert_eq!(
        forge.install_cmd.as_deref(),
        Some("npm install -g forgecode")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn graveyard_flags_star_manipulated_archived_and_cloud_locked_tools() {
    let dir = std::env::temp_dir().join("locaility-harness-graveyard-check");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let catalog = load_catalog(&dir).unwrap();
    let ecc = find_graveyard_match(&catalog.graveyard, "affaan-m/ECC")
        .expect("affaan-m/ECC must be in graveyard");
    assert_eq!(ecc.id, "everything-claude-code");
    assert_eq!(ecc.status, "integrity_flagged");
    assert!(ecc.replacement_id.is_some());

    let roo = find_graveyard_match(&catalog.graveyard, "roo-code")
        .expect("roo-code must be in graveyard");
    assert_eq!(roo.status, "archived_upstream");
    assert_eq!(roo.replacement_id.as_deref(), Some("kilocode"));

    assert!(find_graveyard_match(&catalog.graveyard, "kimi-cli").is_some());
    assert!(find_graveyard_match(&catalog.graveyard, "coderClaw").is_some());

    for forbidden in [
        "everything-claude-code",
        "affaan-m/ECC",
        "roo-code",
        "RooCodeInc/Roo-Code",
        "kimi-cli",
        "coderclaw",
    ] {
        assert!(
            !catalog.harnesses.iter().any(|h| {
                h.id.eq_ignore_ascii_case(forbidden)
                    || h.source_repo.as_deref().is_some_and(|s| {
                        s.to_ascii_lowercase()
                            .contains(&forbidden.to_ascii_lowercase())
                    })
            }),
            "graveyard entry '{forbidden}' must never appear in active harnesses"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn platforms_json_maps_to_valid_catalog_harness_ids_and_includes_new_targets() {
    let dir = std::env::temp_dir().join("locaility-platforms-map-check");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let entries = load_harnesses(&dir).unwrap();
    let platforms = crate::cli_kit::load_platforms(&dir).unwrap();

    for expected_new in [
        "cecli",
        "kimi-code",
        "mistral-vibe",
        "hermes",
        "oh-my-pi",
        "pi",
        "codewhale",
        "letta-code",
        "gptme",
    ] {
        assert!(
            platforms.iter().any(|p| p.id == expected_new),
            "expected new global rules platform '{expected_new}' in rules/platforms.json"
        );
    }

    let mut mapped_count = 0usize;
    let mut seen_global_targets = std::collections::BTreeSet::new();
    for p in &platforms {
        if let Some(ref t) = p.target {
            assert!(
                seen_global_targets.insert(t.clone()),
                "duplicate global rule target '{}' on platform '{}'",
                t,
                p.id
            );
        }
        if let Some(ref hid) = p.harness_id {
            mapped_count += 1;
            assert!(
                entries.iter().any(|e| &e.id == hid),
                "platform '{}' references unknown harness_id '{}'",
                p.id,
                hid
            );
        }
    }
    assert!(
        mapped_count >= 18,
        "expected >= 18 platforms mapped to harness_id, got {mapped_count}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn harness_auto_config_block_round_trips_and_preserves_exclusions() {
    let dir = std::env::temp_dir().join("locaility-harness-auto-cfg");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let cfg_path = dir.join("config.json");
    std::fs::write(&cfg_path, r#"{"models": {"q": {}}}"#).unwrap();

    let excl = vec!["aider".to_string(), "mods".to_string()];
    save_auto_selection(&dir, "auto:build", Some(&excl), false).unwrap();

    let v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    let block = load_harness_config_block(&v);
    assert!(block.is_auto());
    assert_eq!(block.id, "auto:build");
    assert_eq!(block.exclude, excl);
    assert!(block.auto_sync_installed);

    // Switching to a pinned harness preserves the exclude list.
    let e = entry("crush");
    save_selection(&dir, &e, false).unwrap();
    let v2: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    let block2 = load_harness_config_block(&v2);
    assert!(!block2.is_auto());
    assert_eq!(block2.id, "crush");
    assert_eq!(block2.exclude, excl);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn custom_dropins_overlay_existing_and_append_new_harnesses() {
    let dir = std::env::temp_dir().join("locaility-harness-dropins");
    let _ = std::fs::remove_dir_all(&dir);
    let dropins = dir.join("harnesses.d");
    std::fs::create_dir_all(&dropins).unwrap();

    std::fs::write(
        dropins.join("10-override-crush.json"),
        serde_json::to_string_pretty(&json!({
            "id": "crush",
            "footprint": "Custom static build",
            "fit": "Custom fit override",
            "binaries": ["crush-custom"],
            "config_path": "~/.config/crush/crush.json",
            "run_template": "crush-custom run {prompt}",
            "capabilities": {
                "multi_model": true, "non_interactive": true, "read_only_agent": false,
                "rules": true, "skills": false, "mcp": true, "custom_agents": false,
                "weak_tool_call_fallback": false
            }
        }))
        .unwrap(),
    )
    .unwrap();

    std::fs::write(
        dropins.join("20-acme-cli.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "acme-agent",
                "name": "Acme Internal Agent",
                "tier": "community",
                "footprint": "Internal Rust CLI",
                "fit": "Internal workflows",
                "binaries": ["acme-agent"],
                "config_path": "~/.config/locaility/harnesses/acme-agent.env",
                "wire_strategy": "env_profile",
                "run_template": "acme-agent --model {model} --prompt {prompt}",
                "capabilities": {
                    "multi_model": true, "non_interactive": true, "read_only_agent": false,
                    "rules": true, "skills": false, "mcp": false, "custom_agents": false,
                    "weak_tool_call_fallback": false
                }
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let catalog = load_catalog_with_dropins(&dir, Some(&dropins)).unwrap();
    let crush = catalog
        .harnesses
        .iter()
        .find(|h| h.id == "crush")
        .expect("crush");
    assert_eq!(crush.binaries, vec!["crush-custom".to_string()]);
    assert!(catalog.harnesses.iter().any(|h| h.id == "acme-agent"));
    assert_eq!(catalog.harnesses.len(), 45);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recommended_and_first_installed() {
    let detected = vec![
        det("opencode", false),
        det("goose", true),
        det("aider", true),
    ];
    assert_eq!(recommended_id("llamacpp-single", &detected), "goose");
    assert_eq!(recommended_id("cpu", &detected), "goose");
    assert_eq!(first_installed_id(&detected), Some("goose".to_string()));
    let none = vec![det("opencode", false), det("goose", false)];
    assert_eq!(recommended_id("cpu", &none), "cecli");
    assert_eq!(recommended_id("mlx-apple", &none), "opencode");
    assert_eq!(first_installed_id(&none), None);
    let all = vec![det("opencode", true)];
    assert_eq!(recommended_id("cpu", &all), "opencode");
}

#[test]
fn detect_binary_finds_fake_in_extra_dir() {
    let dir = std::env::temp_dir().join("locaility-harness-detect");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("fake-harness-binary");
    std::fs::write(&bin, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut e = entry("harness");
    e.extra_dirs = vec![dir.to_str().unwrap().to_string()];
    assert_eq!(detect_binary(&e), Some(bin));
    e.extra_dirs = vec![];
    assert!(detect_binary(&e).is_none() || cfg!(windows));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn save_selection_writes_harness_block_with_backup() {
    let dir = std::env::temp_dir().join("locaility-harness-save");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("config.json");
    std::fs::write(&cfg_path, r#"{"models": {"q": {}}}"#).unwrap();
    let e = entry("crush");
    save_selection(&dir, &e, false).unwrap();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["harness"]["id"], "crush");
    assert_eq!(v["models"]["q"], json!({}));
    let baks: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|r| r.ok().map(|r| r.file_name().to_string_lossy().to_string()))
        .filter(|n| n.contains("locaility-bak"))
        .collect();
    assert_eq!(baks.len(), 1);
    save_selection(&dir, &e, true).unwrap();
    let v2: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v2["harness"]["id"], "crush");
    let _ = std::fs::remove_dir_all(&dir);
}
