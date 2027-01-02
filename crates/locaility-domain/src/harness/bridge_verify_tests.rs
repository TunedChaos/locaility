// crates/locaility-domain/src/harness/bridge_verify_tests.rs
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
fn register_isolated_opencode(state_dir: &std::path::Path, bin_dir: &std::path::Path, port: u16) {
    let dropins = state_dir.join("harnesses.d");
    fs::create_dir_all(&dropins).unwrap();
    let cfg_json_path = state_dir.join("test_opencode.json");
    let gw_base = format!("http://127.0.0.1:{port}/v1");
    fs::write(
        &cfg_json_path,
        json!({"provider": {"locaility": {"options": {"baseURL": gw_base}}}}).to_string(),
    )
    .unwrap();
    fs::write(
        dropins.join("test_opencode.json"),
        serde_json::to_string_pretty(&json!({
            "harnesses": [{
                "id": "opencode",
                "tier": "recommended",
                "footprint": "test",
                "fit": "test",
                "binaries": ["opencode"],
                "extra_dirs": [bin_dir.to_str().unwrap()],
                "config_path": cfg_json_path.to_str().unwrap(),
                "wire_strategy": "json_opencode",
                "run_template": "opencode run -m locaility/{model} {prompt}",
                "capabilities": {
                    "multi_model": true, "non_interactive": true, "read_only_agent": true,
                    "rules": true, "skills": true, "mcp": true, "custom_agents": true,
                    "weak_tool_call_fallback": false
                }
            }]
        }))
        .unwrap(),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn auto_mode_openscad_closed_loop_repairs_compile_and_vlm_defect_and_cleans_scratch_dir() {
    let _lock = lock_env();
    let dir = unique_temp_dir("locaility-bridge-verify-scad");
    let state_dir = dir.join("state");
    let bin_dir = dir.join("bin");
    let cwd = dir.join("workspace");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&cwd).unwrap();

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

    register_isolated_opencode(&state_dir, &bin_dir, port);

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
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    register_isolated_opencode(&state_dir, &bin_dir, 18765);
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

#[cfg(unix)]
#[test]
fn vlm_critic_prefers_multimodal_author_model_and_forwards_task_hold_and_auth_headers() {
    let _lock = lock_env();
    let dir = unique_temp_dir("locaility-bridge-vlm-hold");
    let state_dir = dir.join("state");
    let bin_dir = dir.join("bin");
    let cwd = dir.join("ws");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&cwd).unwrap();

    let seen_headers = Arc::new(std::sync::Mutex::new((
        String::new(),
        String::new(),
        String::new(),
    )));
    let seen_srv = Arc::clone(&seen_headers);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (port, srv) = rt.block_on(async move {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                let seen_srv = Arc::clone(&seen_srv);
                async move {
                    let m = body.get("model").and_then(Value::as_str).unwrap_or("").to_string();
                    let t = headers
                        .get("x-locaility-task")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let a = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    *seen_srv.lock().unwrap() = (m, t, a);
                    Json(json!({
                        "choices": [{"message": {"content": "{\"passed\":true,\"defects\":[]}"}}]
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

    // `alpha-uninstalled-vl` sorts BEFORE `qwen-author-vl` alphabetically in BTreeMap,
    // has `image_in`, and is NOT downloaded (`llamacpp` runtime with missing file).
    // `qwen-author-vl` IS the active multimodal author model and has a valid URL.
    fs::write(
        state_dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "runtime": "llamacpp",
            "default_model": "qwen-author-vl",
            "gateway": {
                "host": "127.0.0.1",
                "port": port,
                "admin_token_env": "LOCAILITY_TEST_CRITIC_TOKEN"
            },
            "slots": [{"name": "gpu0", "device": "gpu", "memory_gib": 24.0}],
            "models": {
                "alpha-uninstalled-vl": {
                    "file": "/nonexistent/missing-alpha-vl.gguf",
                    "memory_gib": 6.0,
                    "modalities": ["text", "image_in"]
                },
                "qwen-author-vl": {
                    "url": format!("http://127.0.0.1:{port}"),
                    "memory_gib": 12.0,
                    "modalities": ["text", "image_in", "tool_calling"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    write_executable(
        &bin_dir.join("opencode"),
        &format!(
            "#!/bin/sh\ncd \"{}\" || exit 1\nprintf 'cube([10,10,10]);\\n' > part.scad\nexit 0\n",
            cwd.display()
        ),
    );
    write_executable(
        &bin_dir.join("openscad"),
        "#!/bin/sh\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then shift; out=\"$1\"; fi\n  shift\ndone\nprintf '\\211PNG\\r\\n\\032\\nok' > \"$out\"\nexit 0\n",
    );

    register_isolated_opencode(&state_dir, &bin_dir, port);
    let orig_path = std::env::var("PATH").unwrap_or_default();
    let _path_g = EnvGuard::set("PATH", format!("{}:{orig_path}", bin_dir.display()));
    let _tok_g = EnvGuard::set("LOCAILITY_TEST_CRITIC_TOKEN", "secret-critic-tok-77");

    let rep = run_harness(
        &state_dir,
        &RunHarnessOpts {
            harness: Some("opencode".to_string()),
            model: Some("qwen-author-vl".to_string()),
            cwd: Some(cwd.clone()),
            task_id: Some("hold-cad-42".to_string()),
            verify_bridge: BridgeVerifyMode::ForceOn,
            prompt: "Create OpenSCAD part.scad".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert_eq!(rep.final_exit_code, 0);
    let (used_model, used_task, used_auth) = seen_headers.lock().unwrap().clone();
    assert_eq!(
        used_model, "qwen-author-vl",
        "VLM critic must reuse multimodal author model instead of uninstalled alphabetically-first VLM"
    );
    assert_eq!(
        used_task, "hold-cad-42",
        "VLM critic must forward X-LOCAILITY-Task"
    );
    assert_eq!(
        used_auth, "Bearer secret-critic-tok-77",
        "VLM critic must forward gateway bearer auth header"
    );

    srv.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn bridge_verify_ignores_gui_only_fallbacks_handles_fcstd_via_open_document_and_passes_godot_check_only(
) {
    let _lock = lock_env();
    let dir = unique_temp_dir("locaility-bridge-headless-guards");
    let state_dir = dir.join("state");
    let bin_dir = dir.join("bin");
    let cwd = dir.join("proj");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(cwd.join("subgame")).unwrap();
    fs::write(cwd.join("subgame/project.godot"), "[application]\n").unwrap();
    register_isolated_opencode(&state_dir, &bin_dir, 18765);
    fs::write(
        state_dir.join("config.json"),
        json!({"schema_version": 1, "runtime": "static", "models": {"q": {"url": "http://127.0.0.1:18765", "memory_gib": 4.0}}}).to_string(),
    )
    .unwrap();

    let gui_kicad_marker = dir.join("gui_kicad_launched");
    write_executable(
        &bin_dir.join("kicad"),
        &format!(
            "#!/bin/sh\n: > \"{}\"\nexit 0\n",
            gui_kicad_marker.display()
        ),
    );
    fs::create_dir_all(state_dir.join("mcp_bridges.d")).unwrap();
    fs::write(
        state_dir.join("mcp_bridges.d/test_hermetic.json"),
        serde_json::to_string_pretty(&json!({
            "bridges": [
                {
                    "id": "kicad-mcp",
                    "name": "KiCad",
                    "domain": "eda",
                    "host_binaries": ["kicad"],
                    "search_roots_unix": [],
                    "search_roots_macos": [],
                    "search_roots_windows": [],
                    "facets": ["engineering/eda/pcb"]
                },
                {
                    "id": "freecad-mcp",
                    "name": "FreeCAD",
                    "domain": "cad",
                    "host_binaries": ["freecadcmd", "freecad"],
                    "search_roots_unix": [],
                    "search_roots_macos": [],
                    "search_roots_windows": [],
                    "facets": ["spatial-3d/cad/parametric"]
                },
                {
                    "id": "godot-mcp",
                    "name": "Godot",
                    "domain": "game",
                    "host_binaries": ["godot", "godot4"],
                    "search_roots_unix": [],
                    "search_roots_macos": [],
                    "search_roots_windows": [],
                    "facets": ["code/game/gdscript"]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let fc_args_log = dir.join("freecadcmd_args.txt");
    write_executable(
        &bin_dir.join("freecadcmd"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"{}\"\nexit 0\n",
            fc_args_log.display()
        ),
    );
    let godot_args_log = dir.join("godot_args.txt");
    write_executable(
        &bin_dir.join("godot"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"{}\"\nexit 0\n",
            godot_args_log.display()
        ),
    );
    write_executable(
        &bin_dir.join("opencode"),
        &format!(
            "#!/bin/sh\ncd \"{}\" || exit 1\n\
             case \"$*\" in\n\
               *\"kicad\"*) printf '(kicad_pcb)' > b.kicad_pcb ;;\n\
               *\"freecad\"*) printf 'PK\\003\\004binary_fcstd' > housing.fcstd ;;\n\
               *\"godot\"*) printf 'extends Node\\n' > subgame/player.gd ;;\n\
             esac\nexit 0\n",
            cwd.display()
        ),
    );

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let _path_g = EnvGuard::set("PATH", format!("{}:{orig_path}", bin_dir.display()));

    // 1. GUI `kicad` (without `kicad-cli`) must NEVER be launched as a batch CLI.
    let rep_kc = run_harness(
        &state_dir,
        &RunHarnessOpts {
            harness: Some("opencode".to_string()),
            model: Some("q".to_string()),
            cwd: Some(cwd.clone()),
            verify_bridge: BridgeVerifyMode::ForceOn,
            prompt: "Update kicad board b.kicad_pcb".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert!(
        !gui_kicad_marker.exists(),
        "GUI kicad fallback must never be spawned"
    );
    assert!(rep_kc.bridge_verification.is_empty());

    // 2. Binary `.fcstd` must pass `-c` `openDocument` to `freecadcmd`, NOT raw `.fcstd` as Python script.
    let rep_fc = run_harness(
        &state_dir,
        &RunHarnessOpts {
            harness: Some("opencode".to_string()),
            model: Some("q".to_string()),
            cwd: Some(cwd.clone()),
            verify_bridge: BridgeVerifyMode::ForceOn,
            prompt: "Update freecad housing.fcstd".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert_eq!(rep_fc.bridge_verification.len(), 1);
    let fc_logged = fs::read_to_string(&fc_args_log).unwrap_or_default();
    assert!(
        fc_logged.contains("-c") && fc_logged.contains("openDocument"),
        "expected freecadcmd -c ... openDocument for .fcstd, got: {fc_logged}"
    );

    // 3. Godot `.gd` in `subgame/player.gd` must invoke `--check-only` and `--script` with `subgame` project path.
    let rep_gd = run_harness(
        &state_dir,
        &RunHarnessOpts {
            harness: Some("opencode".to_string()),
            model: Some("q".to_string()),
            cwd: Some(cwd.clone()),
            verify_bridge: BridgeVerifyMode::ForceOn,
            prompt: "Write godot GDScript subgame/player.gd".to_string(),
            ..RunHarnessOpts::default()
        },
    )
    .unwrap();
    assert_eq!(rep_gd.bridge_verification.len(), 1);
    let gd_logged = fs::read_to_string(&godot_args_log).unwrap_or_default();
    assert!(
        gd_logged.contains("--check-only")
            && gd_logged.contains("--script")
            && gd_logged.contains("subgame"),
        "expected godot --headless --path <subgame> --check-only --script ..., got: {gd_logged}"
    );

    let _ = fs::remove_dir_all(&dir);
}
