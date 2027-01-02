// crates/locaility-domain/src/hooks/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and integration tests for `locaility hook` and `locaility hooks` (#63).

use serde_json::{json, Value};
use tokio::net::TcpListener;

use super::antigravity::evaluate_antigravity;
use super::eval::{evaluate_hook, HookEvent, HookOpts};
use super::install::{cmd_hooks, run_platform_action, HookPlatform};
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

#[test]
fn session_start_runs_once_per_day_and_never_auto_updates() {
    let dir = unique_temp_dir("locaility-hook-session");
    let _ = crate::version::record_installed(&dir, "0.1.0");
    let r1 = evaluate_hook(
        HookEvent::SessionStart,
        &json!({}),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(r1["decision"], "allow");
    assert_eq!(r1["continue"], true);
    assert_eq!(r1["status"], "update-available");
    assert_eq!(r1["update_available"], true);
    assert!(r1["additionalContext"]
        .as_str()
        .unwrap_or("")
        .contains("Ask the user before running any update"));

    // Second invocation on the same day is skipped without network or mutation.
    let r2 = evaluate_hook(
        HookEvent::SessionStart,
        &json!({}),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(r2["status"], "skipped");
    assert_eq!(r2["update_available"], false);
    assert_eq!(
        crate::version::installed_version(&dir).as_deref(),
        Some("0.1.0")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pre_invocation_fails_open_when_gateway_stopped_and_picks_from_config() {
    let _lock = lock_env();
    let _gw = EnvGuard::set("LOCAILITY_GATEWAY_URL", "http://127.0.0.1:1");
    let dir = unique_temp_dir("locaility-hook-pre-inv");
    std::fs::write(
        dir.join("config.json"),
        json!({
            "slots": [{"name": "slot1", "role": "general", "memory_gib": 24.0}],
            "models": {
                "small-fast": {"source": "org/small:Q4_K_M", "memory_gib": 6.0, "tier": "small", "roles": ["triage"]},
                "coder-32b": {"source": "org/coder:Q4_K_M", "memory_gib": 20.0, "tier": "large", "roles": ["code"]}
            }
        })
        .to_string(),
    )
    .unwrap();

    let res = evaluate_hook(
        HookEvent::PreInvocation,
        &json!({"prompt": "triage these compiler error logs"}),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(res["decision"], "allow");
    assert_eq!(res["gateway_online"], false);
    assert_eq!(res["pick"]["model"], "small-fast");
    let ctx = res["additionalContext"].as_str().unwrap_or("");
    assert!(ctx.contains("pick=small-fast"));
    // Single-slot config emits zero Fleet parallel capacity noise.
    assert!(!ctx.contains("Fleet parallel capacity"));
    assert!(res.get("fleet").is_none());

    // Multi-node config appends compact per-node fleet parallel capacity summary.
    std::fs::write(
        dir.join("config.json"),
        json!({
            "slots": [
                {"name": "slot1", "node": "local", "role": "general", "memory_gib": 24.0},
                {"name": "slot2", "node": "worker-a", "role": "small", "memory_gib": 8.0}
            ],
            "models": {
                "small-fast": {"source": "org/small:Q4_K_M", "memory_gib": 6.0, "tier": "small", "roles": ["triage"]},
                "coder-32b": {"source": "org/coder:Q4_K_M", "memory_gib": 20.0, "tier": "large", "roles": ["code"]}
            }
        })
        .to_string(),
    )
    .unwrap();
    let multi = evaluate_hook(
        HookEvent::PreInvocation,
        &json!({"prompt": "implement parser and triage logs"}),
        &dir,
        &HookOpts::default(),
    );
    let mctx = multi["additionalContext"].as_str().unwrap_or("");
    assert!(mctx.contains("Fleet parallel capacity: 2/2 slots idle across 2 node(s)"));
    assert!(mctx.contains("local/slot1:large"));
    assert!(mctx.contains("worker-a/slot2:small"));
    assert_eq!(multi["fleet"]["distinct_nodes"], 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pre_tool_use_enforces_guardrails_and_post_tool_use_tracks_local_pass() {
    let _lock = lock_env();
    let _no_dl = EnvGuard::remove("LOCAILITY_DOWNLOAD_APPROVED");
    let dir = unique_temp_dir("locaility-hook-pre-tool");
    let online_opts = HookOpts {
        gateway_online_override: Some(true),
        ..HookOpts::default()
    };

    // 1. Direct model-server launch is blocked, while searching for its name is allowed.
    let srv_block = evaluate_hook(
        HookEvent::PreToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "run_command",
            "tool_input": {"command": "llama-server --model foo.gguf --port 8080"}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(srv_block["decision"], "block");
    assert_eq!(srv_block["rule"], "direct_model_server");

    let grep_ok = evaluate_hook(
        HookEvent::PreToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "run_command",
            "tool_input": {"command": "rg llama-server gateway/src"}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(grep_ok["decision"], "allow");

    // 2. Shell CI polling loop is blocked; gh run watch is allowed.
    let poll_block = evaluate_hook(
        HookEvent::PreToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "run_command",
            "tool_input": {"command": "while true; do gh run list; sleep 10; done"}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(poll_block["decision"], "block");
    assert_eq!(poll_block["rule"], "ci_polling_loop");

    let watch_ok = evaluate_hook(
        HookEvent::PreToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "run_command",
            "tool_input": {"command": "gh run watch 12345 --exit-status"}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(watch_ok["decision"], "allow");

    // 3. Unapproved llm-find get --download is blocked; dry-run is allowed.
    let dl_block = evaluate_hook(
        HookEvent::PreToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "run_command",
            "tool_input": {"command": "llm-find get org/repo --capability code --download"}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(dl_block["decision"], "block");
    assert_eq!(dl_block["rule"], "unapproved_download");

    let dl_dry_ok = evaluate_hook(
        HookEvent::PreToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "run_command",
            "tool_input": {"command": "llm-find get org/repo --capability code"}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(dl_dry_ok["decision"], "allow");

    // 4. Large direct code edit (>25 lines) is blocked until post-tool-use records a local pass.
    let big_code = (0..30)
        .map(|i| format!("let x_{i} = {i};"))
        .collect::<Vec<_>>()
        .join("\n");
    let edit_payload = json!({
        "session_id": "s1",
        "tool_name": "write_file",
        "tool_input": {"Path": "/repo/src/lib.rs", "Content": big_code}
    });
    let edit_block = evaluate_hook(HookEvent::PreToolUse, &edit_payload, &dir, &online_opts);
    assert_eq!(edit_block["decision"], "block");
    assert_eq!(edit_block["rule"], "large_direct_edit");

    // Small edit (<=25 lines) or non-code file is allowed even before a local pass.
    let small_ok = evaluate_hook(
        HookEvent::PreToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "edit_file",
            "tool_input": {"Path": "/repo/src/lib.rs", "Replacement": "let a = 1;\nlet b = 2;\n"}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(small_ok["decision"], "allow");

    // Record local pass via post-tool-use.
    let post = evaluate_hook(
        HookEvent::PostToolUse,
        &json!({
            "session_id": "s1",
            "tool_name": "run_command",
            "tool_input": {"command": "llm-ask qwen4 \"draft module\""}
        }),
        &dir,
        &HookOpts::default(),
    );
    assert_eq!(post["session_state"]["local_pass_ran"], true);
    assert_eq!(post["session_state"]["active_model"], "qwen4");

    // Now the same large code edit is allowed!
    let edit_after = evaluate_hook(HookEvent::PreToolUse, &edit_payload, &dir, &online_opts);
    assert_eq!(edit_after["decision"], "allow");

    // llm-ask skip also unlocks large direct edits in a fresh session.
    let _ = evaluate_hook(
        HookEvent::PostToolUse,
        &json!({
            "session_id": "s2",
            "tool_name": "run_command",
            "tool_input": {"command": "llm-ask skip --agent claude --reason model-unavailable"}
        }),
        &dir,
        &HookOpts::default(),
    );
    let edit_s2 = evaluate_hook(
        HookEvent::PreToolUse,
        &json!({
            "session_id": "s2",
            "tool_name": "write_file",
            "tool_input": {"Path": "/repo/src/lib.rs", "Content": big_code}
        }),
        &dir,
        &online_opts,
    );
    assert_eq!(edit_s2["decision"], "allow");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stop_hook_fails_open_offline_and_reminds_when_idle_model_loaded() {
    let _lock = lock_env();
    let dir = unique_temp_dir("locaility-hook-stop");

    // 1. Offline gateway fails open cleanly.
    {
        let _gw = EnvGuard::set("LOCAILITY_GATEWAY_URL", "http://127.0.0.1:1");
        let off = evaluate_hook(HookEvent::Stop, &json!({}), &dir, &HookOpts::default());
        assert_eq!(off["decision"], "allow");
        assert_eq!(off["continue"], true);
        assert_eq!(off["gateway_online"], false);
    }

    // 2. Live gateway with idle ready model and empty queue emits reminder.
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        use axum::{routing::get, Json, Router};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/admin/slots",
                get(|| async {
                    Json(json!({
                        "slots": [{"name": "slot1", "state": "ready", "model": "qwen4", "in_flight": 0}]
                    }))
                }),
            )
            .route(
                "/admin/queue",
                get(|| async { Json(json!({"models": {}, "holds": [], "task_queue": []})) }),
            );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let _gw = EnvGuard::set("LOCAILITY_GATEWAY_URL", format!("http://{addr}"));
        let check_dir = dir.clone();
        let res = tokio::task::spawn_blocking(move || {
            evaluate_hook(HookEvent::Stop, &json!({}), &check_dir, &HookOpts::default())
        })
        .await
        .unwrap();
        assert_eq!(res["decision"], "remind");
        assert_eq!(res["continue"], true);
        assert_eq!(res["gateway_online"], true);
        assert_eq!(res["idle_models"], json!(["qwen4"]));
        assert!(res["additionalContext"]
            .as_str()
            .unwrap_or("")
            .contains("llm-use down"));

        handle.abort();
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hooks_install_check_remove_and_dry_run_across_all_adapters() {
    let dir = unique_temp_dir("locaility-hooks-adapters");
    for platform in HookPlatform::all() {
        let target = dir.join(format!("{}.json", platform.id()));

        // Seed existing unrelated user hook to verify preservation.
        if *platform == HookPlatform::Claude {
            std::fs::write(
                &target,
                json!({
                    "theme": "dark",
                    "hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "echo user-hook"}]}]}
                })
                .to_string(),
            )
            .unwrap();
        }

        // 1. Dry-run writes nothing.
        let before = std::fs::read_to_string(&target).ok();
        let dry = run_platform_action(*platform, &target, "install", true).unwrap();
        assert_eq!(dry["dry_run"], true);
        assert_eq!(std::fs::read_to_string(&target).ok(), before);

        // 2. Check reports missing/stale before install.
        let chk0 = run_platform_action(*platform, &target, "check", false).unwrap();
        assert_ne!(chk0["status"], "ok");

        // 3. Real install succeeds, is idempotent, and preserves user hooks.
        let inst = run_platform_action(*platform, &target, "install", false).unwrap();
        assert!(matches!(inst["action"].as_str(), Some("create" | "update")));
        let chk1 = run_platform_action(*platform, &target, "check", false).unwrap();
        assert_eq!(chk1["status"], "ok");
        let inst2 = run_platform_action(*platform, &target, "install", false).unwrap();
        assert_eq!(inst2["action"], "unchanged");

        if *platform == HookPlatform::Claude {
            let parsed: Value =
                serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
            assert_eq!(parsed["theme"], "dark");
            assert_eq!(
                parsed["hooks"]["PreToolUse"].as_array().map(Vec::len),
                Some(2)
            );
        }

        // 4. Dry-run remove writes nothing.
        let after_inst = std::fs::read_to_string(&target).unwrap();
        let dry_rm = run_platform_action(*platform, &target, "remove", true).unwrap();
        assert_eq!(dry_rm["action"], "remove");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), after_inst);

        // 5. Real remove strips ONLY LocAIlity hooks and preserves user settings.
        let rm = run_platform_action(*platform, &target, "remove", false).unwrap();
        assert_eq!(rm["action"], "remove");
        if *platform == HookPlatform::Claude {
            let parsed: Value =
                serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
            assert_eq!(parsed["theme"], "dark");
            let pre = parsed["hooks"]["PreToolUse"].as_array().unwrap();
            assert_eq!(pre.len(), 1);
            assert!(pre[0].to_string().contains("echo user-hook"));
        } else {
            assert!(!target.exists());
        }
    }

    // CLI wrapper with --out and --dry-run exits cleanly.
    let out_file = dir.join("cli-generic.json");
    let rc = cmd_hooks(
        &[
            "install".into(),
            "--platform".into(),
            "generic".into(),
            "--out".into(),
            out_file.display().to_string(),
            "--dry-run".into(),
            "--json".into(),
        ],
        &dir,
    );
    assert_eq!(rc, 0);
    assert!(!out_file.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn antigravity_strict_protojson_keys_and_guard_blocks() {
    let _lock = lock_env();
    let _no_dl = EnvGuard::remove("LOCAILITY_DOWNLOAD_APPROVED");
    let _no_admin = EnvGuard::remove("LOCAILITY_ADMIN_APPROVED");
    // Keep the test hermetic: never trigger the real CI webhook registration.
    let _no_ls = EnvGuard::remove("ANTIGRAVITY_LS_ADDRESS");
    let _no_csrf = EnvGuard::remove("ANTIGRAVITY_CSRF_TOKEN");
    let dir = unique_temp_dir("locaility-hook-antigravity");
    let opts = HookOpts::default();

    // SessionStart emits ONLY injectSteps with a nested systemMessage.
    let ss = evaluate_antigravity(Some(HookEvent::SessionStart), &json!({}), &dir, &opts);
    assert!(ss.get("injectSteps").is_some());
    assert!(ss.get("decision").is_none());
    assert!(ss.get("continue").is_none());
    let step = &ss["injectSteps"][0];
    assert_eq!(step.as_object().map(|o| o.len()), Some(1));
    assert!(step
        .pointer("/systemMessage/systemMessage")
        .and_then(Value::as_str)
        .is_some());

    // PreToolUse allow emits ONLY {"decision": "allow"}.
    let allow = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "run_command", "args": {"command": "ls -la"}}}),
        &dir,
        &opts,
    );
    assert_eq!(allow, json!({"decision": "allow"}));

    // Hard block (direct model server) emits ONLY decision + reason.
    let deny = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "run_command", "args": {"command": "llama-server --model x.gguf"}}}),
        &dir,
        &opts,
    );
    assert_eq!(deny["decision"], "deny");
    assert_eq!(deny.as_object().map(|o| o.len()), Some(2));

    // 'locaility update --help' is rejected and points at update-check.
    let upd = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "run_command", "args": {"command": "locaility update --help"}}}),
        &dir,
        &opts,
    );
    assert_eq!(upd["decision"], "deny");
    assert!(upd["reason"]
        .as_str()
        .unwrap_or("")
        .contains("locaility update-check"));

    // Protected path write is rejected.
    let prot = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "write_file", "args": {"Path": "~/.grok/AGENTS.md", "Content": "x"}}}),
        &dir,
        &opts,
    );
    assert_eq!(prot["decision"], "deny");
    assert!(prot["reason"].as_str().unwrap_or("").contains("protected"));

    // Protected path shell mutation is rejected.
    let prot_sh = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "run_command", "args": {"command": "rm ~/.grok/AGENTS.md"}}}),
        &dir,
        &opts,
    );
    assert_eq!(prot_sh["decision"], "deny");

    // MCP admin tool with apply: true forces a user-approval ask.
    let admin = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "locaility_config", "args": {"apply": true}}}),
        &dir,
        &opts,
    );
    assert_eq!(admin["decision"], "force_ask");

    // Unapproved download forces a user-approval ask.
    let dl = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "run_command", "args": {"command": "llm-find get org/repo --download"}}}),
        &dir,
        &opts,
    );
    assert_eq!(dl["decision"], "force_ask");

    // PostToolUse returns the empty object.
    let post = evaluate_antigravity(
        Some(HookEvent::PostToolUse),
        &json!({
            "artifactDirectoryPath": dir.display().to_string(),
            "toolCall": {"name": "run_command", "args": {"command": "llm-ask qwen4 x"}}
        }),
        &dir,
        &opts,
    );
    assert_eq!(post, json!({}));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn antigravity_rejects_python_write_in_zero_python_repo() {
    let _lock = lock_env();
    let dir = unique_temp_dir("locaility-hook-zeropy");
    // Mark the temp dir as a zero-Python repository.
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::write(
        dir.join("scripts/check-no-python.sh"),
        "#!/usr/bin/env bash\n",
    )
    .unwrap();
    let opts = HookOpts::default();

    // Writing a *.py file inside the repo is denied.
    let py = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "write_file", "args": {"Path": format!("{}/helper.py", dir.display()), "Content": "print(1)"}}}),
        &dir,
        &opts,
    );
    assert_eq!(py["decision"], "deny");
    assert!(py["reason"].as_str().unwrap_or("").contains("zero Python"));

    // Writing a Python shebang script (non-.py) inside the repo is denied.
    let shebang = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "write_file", "args": {"Path": format!("{}/tool", dir.display()), "Content": "#!/usr/bin/env python3\nprint(1)"}}}),
        &dir,
        &opts,
    );
    assert_eq!(shebang["decision"], "deny");

    // Writing a non-Python file inside the repo is allowed.
    let rs = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "write_file", "args": {"Path": format!("{}/main.rs", dir.display()), "Content": "fn main() {}"}}}),
        &dir,
        &opts,
    );
    assert_eq!(rs["decision"], "allow");

    let _ = std::fs::remove_dir_all(&dir);

    let ws = unique_temp_dir("locaility-hook-xtask-zeropy");
    std::fs::create_dir_all(ws.join("crates/xtask")).unwrap();
    std::fs::write(
        ws.join("crates/xtask/Cargo.toml"),
        "[package]\nname = \"xtask\"\n",
    )
    .unwrap();
    let py_ws = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({"toolCall": {"name": "write_file", "args": {"Path": format!("{}/bad.py", ws.display()), "Content": "x = 1"}}}),
        &ws,
        &opts,
    );
    assert_eq!(py_ws["decision"], "deny");

    // Non-Rust scripts/JS outside dashboard/ and scripts/install.{sh,ps1} are denied in xtask workspace,
    // including `..` path-traversal bypasses and relative paths resolved via payload `cwd`.
    for (rel, body) in [
        ("scripts/extra.sh", "#!/bin/sh\necho hi\n"),
        (
            "dashboard/sub/../../scripts/extra.sh",
            "#!/bin/sh\necho traversal\n",
        ),
        ("tools/helper.mjs", "export const x = 1;\n"),
        ("bin/wrapper", "#!/bin/sh\nexec foo\n"),
        ("dashboard/bad.py", "print(1)\n"),
    ] {
        let res = evaluate_antigravity(
            Some(HookEvent::PreToolUse),
            &json!({"toolCall": {"name": "write_file", "args": {"Path": format!("{}/{rel}", ws.display()), "Content": body}}}),
            &ws,
            &opts,
        );
        assert_eq!(res["decision"], "deny", "expected deny for {rel}: {res}");
    }
    let rel_cwd_res = evaluate_antigravity(
        Some(HookEvent::PreToolUse),
        &json!({
            "cwd": ws.display().to_string(),
            "toolCall": {"name": "write_file", "args": {"Path": "scripts/relative.sh", "Content": "#!/bin/sh\n"}}
        }),
        &ws,
        &opts,
    );
    assert_eq!(
        rel_cwd_res["decision"], "deny",
        "expected relative path with payload cwd to be denied: {rel_cwd_res}"
    );

    // Allowlisted dashboard/*, scripts/install.{sh,ps1}, and Rust files remain allowed.
    for (rel, body) in [
        ("dashboard/e2e/spec.mjs", "export const ok = true;\n"),
        ("scripts/install.sh", "#!/bin/sh\necho ok\n"),
        ("scripts/install.ps1", "#!/usr/bin/env pwsh\n"),
        (
            "crates/xtask/src/main.rs",
            "// crates/xtask/src/main.rs\nfn main() {}\n",
        ),
    ] {
        let res = evaluate_antigravity(
            Some(HookEvent::PreToolUse),
            &json!({"toolCall": {"name": "write_file", "args": {"Path": format!("{}/{rel}", ws.display()), "Content": body}}}),
            &ws,
            &opts,
        );
        assert_eq!(res["decision"], "allow", "expected allow for {rel}: {res}");
    }
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn antigravity_format_auto_detected_from_payload() {
    let _lock = lock_env();
    let _no_dl = EnvGuard::remove("LOCAILITY_DOWNLOAD_APPROVED");
    let dir = unique_temp_dir("locaility-hook-agfmt");
    let opts = HookOpts::default();

    // A payload with hookEventName + toolCall routes to the Antigravity
    // evaluator even without an explicit event argument, yielding strict keys.
    let payload = json!({
        "hookEventName": "PreToolUse",
        "conversationId": "conv-1",
        "toolCall": {"name": "run_command", "args": {"command": "llama-server --model x.gguf"}}
    });
    let out = evaluate_antigravity(None, &payload, &dir, &opts);
    assert_eq!(out["decision"], "deny");
    assert_eq!(out.as_object().map(|o| o.len()), Some(2));

    let _ = std::fs::remove_dir_all(&dir);
}
