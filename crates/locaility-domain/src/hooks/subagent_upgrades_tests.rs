// crates/locaility-domain/src/hooks/subagent_upgrades_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests for multi-node subagent slot assignment (`subagent_assign.rs`) and
//! native local-model subagent profile installation (`subagent_profiles.rs`).

use serde_json::json;

use super::antigravity::evaluate_antigravity;
use super::eval::{record_pick_plan, HookEvent, HookOpts};
use super::state::PlannedSubagentStep;
use super::subagent_profiles::{
    run_subagent_profiles_action, SubagentProfilePlatform, MANAGED_PROFILE_MARKER,
};
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

fn online_opts() -> HookOpts {
    HookOpts {
        max_direct_edit_lines: None,
        gateway_online_override: Some(true),
    }
}

#[test]
fn parallel_subagent_spawns_receive_round_robin_multi_node_assignments_and_agent_tags() {
    let _lock = lock_env();
    let _b = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _e = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");
    let _p = EnvGuard::remove("LOCAILITY_SUBAGENT_POLICY");
    let _gw = EnvGuard::set("LOCAILITY_GATEWAY_URL", "http://127.0.0.1:1");

    let dir = unique_temp_dir("locaility-subagent-multinode");
    let art = dir.join("art-parent");
    std::fs::create_dir_all(&art).unwrap();

    std::fs::write(
        dir.join("config.json"),
        json!({
            "models": {
                "qwen-large": {"hf_repo": "test/qwen-large", "memory_gib": 16.0},
                "qwen-small": {"hf_repo": "test/qwen-small", "memory_gib": 4.0}
            },
            "slots": [
                {"name": "local-gpu", "node": "local", "device": "gpu", "memory_gib": 22.0},
                {"name": "worker-gpu", "node": "worker-b", "device": "gpu", "memory_gib": 6.0}
            ],
            "nodes": {
                "worker-b": {"url": "http://127.0.0.1:18771"}
            }
        })
        .to_string(),
    )
    .unwrap();

    record_pick_plan(
        &dir,
        false,
        vec![
            PlannedSubagentStep {
                model: "qwen-large".to_string(),
                node: Some("local".to_string()),
                slot: Some("local-gpu".to_string()),
                role: Some("code".to_string()),
            },
            PlannedSubagentStep {
                model: "qwen-small".to_string(),
                node: Some("worker-b".to_string()),
                slot: Some("worker-gpu".to_string()),
                role: Some("triage".to_string()),
            },
        ],
    );

    let spawn = |idx: usize| {
        evaluate_antigravity(
            Some(HookEvent::PreToolUse),
            &json!({
                "conversationId": "p-multi",
                "artifactDirectoryPath": art.display().to_string(),
                "toolCall": {
                    "name": "invoke_subagent",
                    "args": {
                        "TypeName": "self",
                        "Role": format!("Worker {idx}"),
                        "Prompt": format!("Task {idx}")
                    }
                }
            }),
            &dir,
            &online_opts(),
        )
    };

    let s1 = spawn(1);
    let s2 = spawn(2);
    let p1 = s1["overwrite"]["Prompt"].as_str().expect("p1");
    let p2 = s2["overwrite"]["Prompt"].as_str().expect("p2");

    assert!(
        p1.contains("subagent #1")
            && p1.contains("node='local'")
            && p1.contains("slot='local-gpu'")
            && p1.contains("agent='antigravity-subagent'"),
        "unexpected p1: {p1}"
    );
    assert!(
        p2.contains("subagent #2")
            && p2.contains("node='worker-b'")
            && p2.contains("slot='worker-gpu'")
            && p2.contains("agent='antigravity-subagent'"),
        "unexpected p2: {p2}"
    );

    // Also verify fallback diversified multi-node pool spread when only a 1-step pick was recorded.
    record_pick_plan(&dir, false, Vec::new());
    let _ = evaluate_antigravity(
        Some(HookEvent::PostToolUse),
        &json!({
            "conversationId": "p-pool",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {"name": "mcp_locaility_pick", "args": {"task": "code"}}
        }),
        &dir,
        &online_opts(),
    );
    let pool_spawn = |idx: usize| {
        evaluate_antigravity(
            Some(HookEvent::PreToolUse),
            &json!({
                "conversationId": "p-pool",
                "artifactDirectoryPath": art.display().to_string(),
                "toolCall": {
                    "name": "invoke_subagent",
                    "args": {"TypeName": "self", "Role": format!("Pool {idx}"), "Prompt": "Work"}
                }
            }),
            &dir,
            &online_opts(),
        )
    };
    let ps1 = pool_spawn(1)["overwrite"]["Prompt"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let ps2 = pool_spawn(2)["overwrite"]["Prompt"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert_ne!(ps1, ps2, "parallel pool spawns should diverge across nodes");
    assert!(ps1.contains("node='local'") || ps2.contains("node='local'"));
    assert!(ps1.contains("node='worker-b'") || ps2.contains("node='worker-b'"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn subagent_profiles_install_check_remove_and_preserve_user_agents() {
    let dir = unique_temp_dir("locaility-subagent-profiles");
    for plat in SubagentProfilePlatform::all() {
        let agents_dir = plat.agents_dir(None, Some(&dir));
        std::fs::create_dir_all(&agents_dir).unwrap();

        if *plat == SubagentProfilePlatform::Claude {
            std::fs::write(
                agents_dir.join("locaility-worker.md"),
                "---\nname: locaility-worker\ndescription: Custom user worker\n---\nMy custom body\n",
            )
            .unwrap();
        }

        let dry = run_subagent_profiles_action(*plat, &agents_dir, "install", true).unwrap();
        assert_eq!(dry.len(), 2);

        let inst = run_subagent_profiles_action(*plat, &agents_dir, "install", false).unwrap();
        assert_eq!(inst.len(), 2);

        let chk = run_subagent_profiles_action(*plat, &agents_dir, "check", false).unwrap();
        for item in &chk {
            assert!(
                matches!(item["status"].as_str(), Some("ok" | "preserved_user_file")),
                "unexpected check status: {item}"
            );
        }

        let researcher =
            std::fs::read_to_string(agents_dir.join("locaility-researcher.md")).unwrap();
        assert!(researcher.contains(MANAGED_PROFILE_MARKER));
        if *plat == SubagentProfilePlatform::Opencode {
            assert!(researcher.contains("model: locaility/auto:triage"));
            assert!(researcher.contains("mode: subagent"));
        }

        let rem = run_subagent_profiles_action(*plat, &agents_dir, "remove", false).unwrap();
        assert_eq!(rem.len(), 2);
        assert!(!agents_dir.join("locaility-researcher.md").exists());
        if *plat == SubagentProfilePlatform::Claude {
            assert!(
                agents_dir.join("locaility-worker.md").exists(),
                "user-authored locaility-worker.md must never be deleted"
            );
        } else {
            assert!(!agents_dir.join("locaility-worker.md").exists());
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn per_subagent_overrides_control_policy_allowlist_and_pinned_placement_budgets() {
    let _lock = lock_env();
    let _b = EnvGuard::remove("LOCAILITY_BYPASS_HOOKS");
    let _e = EnvGuard::remove("LOCAILITY_HOOK_ENFORCEMENT");
    let _p = EnvGuard::remove("LOCAILITY_SUBAGENT_POLICY");
    let _gw = EnvGuard::set("LOCAILITY_GATEWAY_URL", "http://127.0.0.1:1");

    let dir = unique_temp_dir("locaility-subagent-overrides");
    let art = dir.join("art-ov");
    std::fs::create_dir_all(&art).unwrap();

    std::fs::write(
        dir.join("config.json"),
        json!({
            "preferences": {
                "subagent_policy": "deny-incapable",
                "subagent_overrides": {
                    "*": {"tier": "medium", "max_tokens": 1536},
                    "research": "rewrite"
                }
            },
            "hooks": {
                "subagent_overrides": {
                    "custom-ui": "allow",
                    "browser": "strict-ask",
                    "code-reviewer": {
                        "allow": false,
                        "model": "qwen-coder",
                        "node": "worker-b",
                        "slot": "worker-gpu",
                        "tier": "large",
                        "max_tokens": 4096
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    record_pick_plan(&dir, false, Vec::new());

    // 1. "custom-ui": "allow" exempts a custom UI subagent immediately.
    let ui_out = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-ov",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "custom-ui", "Role": "UI", "Prompt": "Open panel"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(
        ui_out["decision"],
        json!("allow"),
        "custom-ui allow override must pass cleanly"
    );

    // 2. "browser": "strict-ask" prompts on browser even though global policy is deny-incapable.
    let br_out = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-ov",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "browser", "Role": "Web", "Prompt": "Check tab"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(br_out["decision"], json!("force_ask"));

    // 3. "research": "rewrite" auto-upgrades research to self and inherits wildcard tier/max_tokens.
    let res_out = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-ov",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "research", "Role": "Docs", "Prompt": "Scan docs"}
            }
        }),
        &dir,
        &online_opts(),
    );
    assert_eq!(res_out["overwrite"]["TypeName"], json!("self"));
    let res_prompt = res_out["overwrite"]["Prompt"].as_str().expect("res prompt");
    assert!(
        res_prompt.contains("tier='medium'")
            && res_prompt.contains("max_tokens=1536")
            && res_prompt.contains("--tier medium -t 1536"),
        "expected wildcard budget in upgraded prompt: {res_prompt}"
    );

    // 4. "code-reviewer": {"allow": false, "model": ..., "node": ..., "slot": ..., "tier": "large", "max_tokens": 4096}
    // un-allowlists code-reviewer and pins its placement and token budget.
    let cr_out = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "conversationId": "p-ov",
            "artifactDirectoryPath": art.display().to_string(),
            "toolCall": {
                "name": "invoke_subagent",
                "args": {"TypeName": "code-reviewer", "Role": "Audit", "Prompt": "Review diff"}
            }
        }),
        &dir,
        &online_opts(),
    );
    let cr_prompt = cr_out["overwrite"]["Prompt"].as_str().expect("cr prompt");
    assert!(
        cr_prompt.contains("model='qwen-coder'")
            && cr_prompt.contains("node='worker-b'")
            && cr_prompt.contains("slot='worker-gpu'")
            && cr_prompt.contains("tier='large'")
            && cr_prompt.contains("max_tokens=4096")
            && cr_prompt.contains("--tier large -t 4096"),
        "expected pinned override placement and budget: {cr_prompt}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
