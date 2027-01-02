// gateway/src/harness/bridge_verify_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and closed-loop integration tests for `harness::bridge_verify`
//! (multi-round OpenSCAD compile + local VLM `render_critic`, KiCad JSON DRC,
//! RAII `0700` scratch directory isolation, `--no-verify-bridge` / `--read-only`
//! bypass, and shell-metacharacter safety).

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};

use super::BridgeVerifyMode;
use crate::harness::runner::{run_harness, RunHarnessOpts};
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};

#[cfg(unix)]
fn write_executable(path: &std::path::Path, content: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn auto_mode_openscad_closed_loop_repairs_compile_and_vlm_defect_and_cleans_scratch_dir() {
    let _lock = lock_env();
    let dir = unique_temp_dir("locaility-bridge-verify-scad");
    let state_dir = dir.join("state");
    let bin_dir = dir.join("bin");
    let cwd = dir.join("workspace");
    let home_dir = dir.join("home");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(home_dir.join(".config/opencode")).unwrap();

    // Start mock local VLM gateway `/v1/chat/completions`:
    // First VLM critique reports a visual defect; second VLM critique passes!
    let vlm_calls = Arc::new(AtomicUsize::new(0));
    let vlm_calls_srv = Arc::clone(&vlm_calls);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (port, srv) = rt.block_on(async move {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                let n = vlm_calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
                let facet_hdr = headers
                    .get("x-locaility-facet")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                assert_eq!(facet_hdr, "vision/render-critique/qa");
                let body_str = body.to_string();
                assert!(
                    body_str.contains("data:image/png;base64,"),
                    "VLM render_critic must send rendered PNG data URI"
                );
                let reply = if n == 1 {
                    json!({"passed": false, "defects": ["missing mounting holes on flange"]})
                } else {
                    json!({"passed": true, "defects": []})
                };
                async move {
                    Json(json!({
                        "choices": [{"message": {"role": "assistant", "content": reply.to_string()}}],
                        "usage": {"prompt_tokens": 64, "completion_tokens": 16}
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (port, handle)
    });

    // Wire fake opencode config pointing to our mock gateway so `resolve_auto_harness_pool` accepts `opencode`.
    let gw_base = format!("http://127.0.0.1:{port}/v1");
    fs::write(
        home_dir.join(".config/opencode/opencode.json"),
        json!({
            "provider": {
                "locaility": {
                    "options": {"baseURL": gw_base}
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    fs::write(
        state_dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "runtime": "static",
            "default_model": "qwen-coder",
            "gateway": {"host": "127.0.0.1", "port": port},
            "harness": {"id": "auto"},
            "slots": [{"name": "gpu0", "device": "gpu", "memory_gib": 24.0}],
            "models": {
                "qwen-coder": {
                    "url": format!("http://127.0.0.1:{port}"),
                    "memory_gib": 8.0,
                    "roles": ["code"],
                    "modalities": ["text", "tool_calling"],
                    "facets": ["spatial-3d/cad/parametric"]
                },
                "qwen-vl": {
                    "url": format!("http://127.0.0.1:{port}"),
                    "memory_gib": 6.0,
                    "roles": ["vision"],
                    "modalities": ["text", "image_in"],
                    "facets": ["vision/render-critique/qa"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Mock `opencode` coding harness:
    // - Invocation 1: writes broken OpenSCAD syntax to `bracket.scad`
    // - Invocation 2 (sees "Parser error"): fixes syntax, still lacks mounting holes
    // - Invocation 3 (sees "missing mounting holes"): writes complete `bracket.scad`
    let step_file = dir.join("harness_step.txt");
    write_executable(
        &bin_dir.join("opencode"),
        &format!(
            "#!/bin/sh\n\
             cd \"{}\" || exit 1\n\
             all_args=\"$*\"\n\
             case \"$all_args\" in\n\
               *\"missing mounting holes\"*)\n\
                 printf 'difference() {{ cube([20,20,5]); cylinder(r=2,h=6); }} // MOUNT_HOLES\\n' > bracket.scad\n\
                 echo 3 > \"{}\"\n\
                 ;;\n\
               *\"Parser error\"*)\n\
                 printf 'cube([20,20,5]);\\n' > bracket.scad\n\
                 echo 2 > \"{}\"\n\
                 ;;\n\
               *)\n\
                 printf 'BROKEN_SYNTAX_HERE\\n' > bracket.scad\n\
                 echo 1 > \"{}\"\n\
                 ;;\n\
             esac\n\
             exit 0\n",
            cwd.display(),
            step_file.display(),
            step_file.display(),
            step_file.display()
        ),
    );

    // Mock `openscad` binary: parses `-o <out.png> ... <file.scad>`.
    write_executable(
        &bin_dir.join("openscad"),
        "#!/bin/sh\n\
         out_png=\"\"\n\
         in_scad=\"\"\n\
         while [ $# -gt 0 ]; do\n\
           case \"$1\" in\n\
             -o) shift; out_png=\"$1\" ;;\n\
             --*) ;;\n\
             *) in_scad=\"$1\" ;;\n\
           esac\n\
           shift\n\
         done\n\
         if grep -q 'BROKEN_SYNTAX' \"$in_scad\"; then\n\
           echo 'ERROR: Parser error in file bracket.scad, line 1' >&2\n\
           exit 1\n\
         fi\n\
         printf '\\211PNG\\r\\n\\032\\nfake_png_bytes' > \"$out_png\"\n\
         exit 0\n",
    );

    let pwn_file = dir.join("pwn_shell");
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let _home_g = EnvGuard::set("HOME", &home_dir);
    let _path_g = EnvGuard::set("PATH", format!("{}:{orig_path}", bin_dir.display()));

    let rep = run_harness(
        &state_dir,
        &RunHarnessOpts {
            harness: Some("auto".to_string()),
            model: Some("qwen-coder".to_string()),
            read_only: false,
            cwd: Some(cwd.clone()),
            task_id: None,
            dry_run: false,
            rng_seed: Some(7),
            verify_bridge: BridgeVerifyMode::Auto,
            max_verify_rounds: Some(3),
            prompt: format!(
                "Design a parametric OpenSCAD L-bracket in bracket.scad $(touch {})",
                pwn_file.display()
            ),
        },
    )
    .expect("run_harness succeeded");

    assert_eq!(rep.final_exit_code, 0);
    assert_eq!(
        rep.bridge_verification.len(),
        3,
        "expected 3 closed-loop rounds (CLI fail -> VLM fail -> CLI+VLM pass), got: {:?}",
        rep.bridge_verification
    );
    assert_eq!(rep.bridge_verification[0].bridge_id, "openscad-cli");
    assert!(!rep.bridge_verification[0].passed);
    assert_eq!(rep.bridge_verification[1].vlm_passed, Some(false));
    assert!(!rep.bridge_verification[1].passed);
    assert_eq!(rep.bridge_verification[2].vlm_passed, Some(true));
    assert!(rep.bridge_verification[2].passed);
    assert!(fs::read_to_string(cwd.join("bracket.scad"))
        .unwrap()
        .contains("MOUNT_HOLES"));
    assert!(
        !cwd.join("preview.png").exists(),
        "temporary preview.png must never pollute user cwd"
    );
    assert!(
        !pwn_file.exists(),
        "shell metacharacters in prompt must never execute"
    );

    // `--no-verify-bridge` and `--read-only` must both bypass bridge verification completely.
    let rep_off = run_harness(
        &state_dir,
        &RunHarnessOpts {
            harness: Some("auto".to_string()),
            model: Some("qwen-coder".to_string()),
            read_only: false,
            cwd: Some(cwd.clone()),
            verify_bridge: BridgeVerifyMode::ForceOff,
            prompt: "Update OpenSCAD bracket.scad".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert!(rep_off.bridge_verification.is_empty());

    let rep_ro = run_harness(
        &state_dir,
        &RunHarnessOpts {
            harness: Some("auto".to_string()),
            model: Some("qwen-coder".to_string()),
            read_only: true,
            cwd: Some(cwd.clone()),
            verify_bridge: BridgeVerifyMode::Auto,
            prompt: "Explain OpenSCAD bracket.scad".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert!(rep_ro.bridge_verification.is_empty());

    srv.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn kicad_drc_json_violations_trigger_closed_loop_repair() {
    let _lock = lock_env();
    let dir = unique_temp_dir("locaility-bridge-verify-kicad");
    let state_dir = dir.join("state");
    let bin_dir = dir.join("bin");
    let cwd = dir.join("pcb_proj");
    let home_dir = dir.join("home");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(home_dir.join(".config/opencode")).unwrap();

    fs::write(
        home_dir.join(".config/opencode/opencode.json"),
        json!({"provider": {"locaility": {"options": {"baseURL": "http://127.0.0.1:18765/v1"}}}})
            .to_string(),
    )
    .unwrap();
    fs::write(
        state_dir.join("config.json"),
        json!({
            "schema_version": 1,
            "runtime": "static",
            "default_model": "qwen-coder",
            "models": {"qwen-coder": {"url": "http://127.0.0.1:18765", "memory_gib": 8.0}}
        })
        .to_string(),
    )
    .unwrap();

    write_executable(
        &bin_dir.join("opencode"),
        "#!/bin/sh\n\
         case \"$*\" in\n\
           *\"clearance violation\"*)\n\
             printf '(kicad_pcb FIXED_CLEARANCE)\\n' > board.kicad_pcb ;;\n\
           *)\n\
             printf '(kicad_pcb SHORTED_TRACE)\\n' > board.kicad_pcb ;;\n\
         esac\n\
         exit 0\n",
    );
    write_executable(
        &bin_dir.join("kicad-cli"),
        "#!/bin/sh\n\
         # kicad-cli pcb drc --format json --output <drc.json> <board.kicad_pcb>\n\
         out_json=\"\"\n\
         board=\"\"\n\
         while [ $# -gt 0 ]; do\n\
           case \"$1\" in\n\
             --output) shift; out_json=\"$1\" ;;\n\
             pcb|drc|--format|json) ;;\n\
             *) board=\"$1\" ;;\n\
           esac\n\
           shift\n\
         done\n\
         if grep -q 'SHORTED_TRACE' \"$board\"; then\n\
           printf '{\"violations\":[{\"type\":\"clearance\",\"description\":\"clearance violation on net GND\"}],\"unconnected_items\":[]}' > \"$out_json\"\n\
         else\n\
           printf '{\"violations\":[],\"unconnected_items\":[]}' > \"$out_json\"\n\
         fi\n\
         exit 0\n",
    );

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let _home_g = EnvGuard::set("HOME", &home_dir);
    let _path_g = EnvGuard::set("PATH", format!("{}:{orig_path}", bin_dir.display()));

    let rep = run_harness(
        &state_dir,
        &RunHarnessOpts {
            harness: Some("opencode".to_string()),
            model: Some("qwen-coder".to_string()),
            cwd: Some(cwd.clone()),
            verify_bridge: BridgeVerifyMode::ForceOn,
            max_verify_rounds: Some(2),
            prompt: "Route KiCad PCB board.kicad_pcb and verify DRC".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();

    assert_eq!(rep.final_exit_code, 0);
    assert_eq!(rep.bridge_verification.len(), 2);
    assert_eq!(rep.bridge_verification[0].bridge_id, "kicad-mcp");
    assert!(!rep.bridge_verification[0].passed);
    assert!(rep.bridge_verification[1].passed);
    assert!(!cwd.join("drc.json").exists());

    let _ = fs::remove_dir_all(&dir);
}
