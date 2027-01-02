// crates/locaility-cli/tests/strategy_placement.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Black-box integration tests for v0.8.4:
//! - Automatic prompt/context-aware `auto` model routing (issue #30)
//! - Dynamic per-subtask placement, GPU/CPU split, apply + release leases,
//!   multi-node staging plans, download-approval guardrails, and override
//!   validation via `/admin/plan` (issue #48)
//! - Authenticated + HMAC-signed LAN model staging (`POST /admin/nodes/{name}/stage`,
//!   `POST /models/stage`, `GET /models/export/{name}`) including unauth `401`
//!   and SHA-256 mismatch `422` rollback (issue #48).

mod common;

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use common::{get_req, http_req, post_json, FakeBackend, GatewayProc, NodeProc, TempDir};

fn two_slot_config(gpu_url: &str, cpu_url: &str) -> Value {
    json!({
        "runtime": "static",
        "gateway": {
            "host": "127.0.0.1",
            "idle_timeout_s": 0
        },
        "slots": [
            {
                "name": "gpu0",
                "device": "gpu",
                "memory_gib": 24.0,
                "initial_model": "big-coder"
            },
            {
                "name": "cpu0",
                "device": "cpu",
                "memory_gib": 16.0
            }
        ],
        "models": {
            "small-fast": {
                "tier": "small",
                "memory_gib": 3.0,
                "size_gib": 3.0,
                "context": 4096,
                "url": cpu_url,
                "capabilities": ["chat", "triage", "summary"]
            },
            "big-coder": {
                "tier": "large",
                "memory_gib": 18.0,
                "size_gib": 18.0,
                "context": 32768,
                "url": gpu_url,
                "capabilities": ["chat", "coding", "reasoning", "review"]
            }
        }
    })
}

#[tokio::test]
async fn auto_model_routes_by_prompt_signals_and_context() {
    let gpu_be = FakeBackend::start().await;
    let cpu_be = FakeBackend::start().await;

    let mut cfg = two_slot_config(&gpu_be.url, &cpu_be.url);
    cfg["slots"][1]["initial_model"] = json!("small-fast");
    let gw = GatewayProc::start("strategy-auto", cfg, &[]).await;

    // 1. Short triage prompt should route to small-fast on cpu0.
    let r1 = post_json(
        gw.port,
        "/v1/chat/completions",
        &json!({
            "model": "auto",
            "messages": [{"role": "user", "content": "Triage and classify this short error line."}]
        }),
        &[],
    )
    .await;
    assert_eq!(r1.status, 200, "triage call failed: {}", r1.text());
    assert_eq!(cpu_be.seen.lock().unwrap().len(), 1);
    assert_eq!(gpu_be.seen.lock().unwrap().len(), 0);

    // 2. Code prompt should route to big-coder on gpu0.
    let r2 = post_json(
        gw.port,
        "/v1/chat/completions",
        &json!({
            "model": "auto",
            "messages": [{"role": "user", "content": "Refactor this Rust function:\n```rust\nfn main() {}\n```"}]
        }),
        &[],
    )
    .await;
    assert_eq!(r2.status, 200, "code call failed: {}", r2.text());
    assert_eq!(gpu_be.seen.lock().unwrap().len(), 1);

    // 3. Long triage prompt exceeding small-fast's 4096-token context must route to big-coder.
    let huge_prompt = format!("triage log: {}", "word ".repeat(5000));
    let r3 = post_json(
        gw.port,
        "/v1/chat/completions",
        &json!({
            "model": "auto:small",
            "messages": [{"role": "user", "content": huge_prompt}]
        }),
        &[],
    )
    .await;
    assert_eq!(r3.status, 200, "long-context call failed: {}", r3.text());
    assert_eq!(
        gpu_be.seen.lock().unwrap().len(),
        2,
        "long context should have escaped 4k small-fast onto 32k big-coder"
    );
}

#[tokio::test]
async fn admin_plan_gpu_cpu_split_apply_and_release() {
    let gpu_be = FakeBackend::start().await;
    let cpu_be = FakeBackend::start().await;
    let cfg = two_slot_config(&gpu_be.url, &cpu_be.url);
    let gw = GatewayProc::start("placement-apply", cfg, &[]).await;

    // Warm gpu0 with big-coder first so only cpu0 needs a temporary lease.
    let pre = post_json(
        gw.port,
        "/admin/load",
        &json!({"model": "big-coder", "slot": "gpu0"}),
        &[],
    )
    .await;
    assert_eq!(pre.status, 200, "preload gpu0 failed: {}", pre.text());

    // Plan + apply a 2-subtask GPU/CPU split where gpu0 is warm and cpu0 is empty.
    let resp = post_json(
        gw.port,
        "/admin/plan",
        &json!({
            "task_id": "task-split-01",
            "apply": true,
            "ttl_s": 120,
            "subtasks": [
                {"id": "s1", "role": "coding", "model": "big-coder", "parallelizable": true},
                {"id": "s2", "role": "helper", "model": "small-fast", "parallelizable": true}
            ]
        }),
        &[],
    )
    .await;
    assert_eq!(resp.status, 200, "admin/plan failed: {}", resp.text());
    let body = resp.json();
    assert_eq!(body["plan"]["mode"], "single-device");
    assert_eq!(body["plan"]["split_strategy"], "gpu-cpu-split");
    assert_eq!(body["plan"]["parallel_slots_used"], 2);
    assert_eq!(body["applied"], true);
    assert_eq!(body["applied_slots"].as_array().map(|a| a.len()), Some(1));
    assert_eq!(body["applied_slots"][0]["slot"], "cpu0");
    assert_eq!(body["applied_slots"][0]["model"], "small-fast");

    // Verify /admin/slots now reports cpu0 ready with small-fast and device="cpu".
    let slots = get_req(gw.port, "/admin/slots", &[]).await.json();
    let cpu_slot = slots["slots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "cpu0")
        .expect("cpu0 slot present");
    assert_eq!(cpu_slot["device"], "cpu");
    assert_eq!(cpu_slot["model"], "small-fast");
    assert_eq!(cpu_slot["state"], "ready");

    // Release the temporary lease and confirm cpu0 returns to empty.
    let rel = post_json(
        gw.port,
        "/admin/plan/task-split-01/release",
        &json!({}),
        &[],
    )
    .await;
    assert_eq!(rel.status, 200, "release failed: {}", rel.text());
    let rel_body = rel.json();
    assert_eq!(rel_body["released_count"], 1);
    assert_eq!(rel_body["results"][0]["status"], "unloaded");

    let slots_after = get_req(gw.port, "/admin/slots", &[]).await.json();
    let cpu_after = slots_after["slots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "cpu0")
        .expect("cpu0 slot after release");
    assert_eq!(cpu_after["state"], "empty");
}

#[tokio::test]
async fn admin_plan_multi_node_staging_approval_and_override_warnings() {
    let gpu_be = FakeBackend::start().await;
    let cpu_be = FakeBackend::start().await;
    let mut cfg = two_slot_config(&gpu_be.url, &cpu_be.url);
    cfg["models"]["missing-model"] = json!({
        "tier": "large",
        "memory_gib": 14.0,
        "size_gib": 14.0,
        "source": "hf:example/missing-model-gguf"
    });
    let gw = GatewayProc::start("placement-multinode", cfg, &[]).await;

    // Dry-run multi-node plan with missing-model and bad overrides.
    let resp = post_json(
        gw.port,
        "/admin/plan",
        &json!({
            "allow_lan_stage": true,
            "overrides": {
                "max_parallel": 0
            },
            "node_profiles": [
                {
                    "name": "local",
                    "healthy": true,
                    "enabled": true,
                    "disk_free_gib": 200.0,
                    "disk_reserve_gib": 20.0,
                    "installed_models": [
                        {"name": "big-coder", "installed": true, "size_gib": 18.0, "memory_gib": 18.0},
                        {"name": "small-fast", "installed": true, "size_gib": 3.0, "memory_gib": 3.0}
                    ]
                }
            ],
            "subtasks": [
                {
                    "id": "t1",
                    "role": "coding",
                    "model": "missing-model",
                    "preferred_node": "nonexistent-node",
                    "preferred_device": "quantum"
                }
            ]
        }),
        &[],
    )
    .await;
    assert_eq!(resp.status, 200, "plan failed: {}", resp.text());
    let plan = &resp.json()["plan"];
    assert_eq!(plan["assignments"][0]["action"], "approval_required");
    assert_eq!(
        plan["download_approvals_required"][0]["requires_user_approval"],
        true
    );
    assert!(
        plan["override_warnings"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0)
            >= 3,
        "expected override warnings, got: {}",
        plan["override_warnings"]
    );
}

#[tokio::test]
async fn authenticated_lan_staging_happy_path_tamper_and_unauth() {
    let model_tmp = TempDir::new("stage-src");
    let model_file = model_tmp.path.join("demo-tiny.gguf");
    // Minimal valid GGUF v3 header: magic "GGUF", version=3 (u32 LE), tensor_count=0 (u64), kv_count=0 (u64).
    let payload: &[u8] =
        b"GGUF\x03\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";
    fs::write(&model_file, payload).expect("write valid minimal gguf v3");

    let node_token = "node-stage-bearer-secret-999";
    let node_sign = "node-stage-hmac-signing-key-999";

    let node = NodeProc::start(
        "stage-worker",
        json!({
            "runtime": "static",
            "models": {}
        }),
        &[
            ("STAGE_NODE_TOKEN", node_token),
            ("STAGE_NODE_SIGN", node_sign),
        ],
        &[
            "--token-env",
            "STAGE_NODE_TOKEN",
            "--signing-key-env",
            "STAGE_NODE_SIGN",
        ],
    )
    .await;

    // 1. Unauthenticated POST /models/stage must be rejected with 401 BEFORE touching disk.
    let unauth = http_req(
        node.port,
        "POST",
        "/models/stage?model=demo-tiny&filename=unauth.gguf",
        &[
            ("Content-Type", "application/octet-stream"),
            (
                "X-Locaility-Sha256",
                "0000000000000000000000000000000000000000000000000000000000000000",
            ),
        ],
        payload,
    )
    .await;
    assert_eq!(
        unauth.status,
        401,
        "expected 401 unauth, got {}",
        unauth.text()
    );
    let staged_dir = node.state_dir.join("models").join("staged");
    assert!(
        !staged_dir.join("unauth.gguf").exists() && !staged_dir.join("unauth.gguf.part").exists(),
        "unauthenticated staging must not create files"
    );

    // 2. Start coordinator gateway pointing at the authenticated worker + local model file.
    let gpu_be = FakeBackend::start().await;
    let gw_cfg = json!({
        "runtime": "static",
        "gateway": {
            "host": "127.0.0.1",
            "idle_timeout_s": 0
        },
        "slots": [
            {
                "name": "gpu0",
                "device": "gpu",
                "memory_gib": 24.0
            }
        ],
        "models": {
            "demo-tiny": {
                "tier": "small",
                "memory_gib": 1.0,
                "url": gpu_be.url,
                "path": model_file.to_string_lossy(),
                "source": model_file.to_string_lossy()
            }
        },
        "nodes": {
            "worker-a": {
                "url": node.base_url,
                "token_env": "STAGE_NODE_TOKEN",
                "signing_key_env": "STAGE_NODE_SIGN",
                "allow_insecure_http": true,
                "slots": [
                    {"name": "w-cpu0", "device": "cpu", "memory_gib": 8.0}
                ]
            }
        }
    });
    let gw = GatewayProc::start(
        "stage-coord",
        gw_cfg,
        &[
            ("STAGE_NODE_TOKEN", node_token),
            ("STAGE_NODE_SIGN", node_sign),
        ],
    )
    .await;

    // Also verify coordinator's local state config has the model path for staging lookup.
    fs::write(
        gw.state_dir.join("config.json"),
        fs::read(&gw.config_path).unwrap(),
    )
    .expect("mirror config into state_dir");

    // 3. Stage from local coordinator -> worker-a via POST /admin/nodes/worker-a/stage.
    let stage_resp = post_json(
        gw.port,
        "/admin/nodes/worker-a/stage",
        &json!({
            "model": "demo-tiny",
            "source_node": "local"
        }),
        &[],
    )
    .await;
    assert_eq!(
        stage_resp.status,
        200,
        "coordinator LAN stage failed: {}",
        stage_resp.text()
    );
    let staged_json = stage_resp.json();
    assert_eq!(staged_json["ok"], true);
    assert_eq!(staged_json["model"], "demo-tiny");
    assert_eq!(staged_json["node"], "worker-a");
    assert_eq!(staged_json["source_node"], "local");
    let staged_path = Path::new(staged_json["path"].as_str().unwrap());
    assert!(staged_path.is_file(), "staged file missing on worker");
    assert_eq!(fs::read(staged_path).unwrap(), payload);
    assert!(
        !staged_dir.join("demo-tiny.gguf.part").exists(),
        ".part file must be renamed away on success"
    );

    // 4. Verify worker-a rejects a tampered checksum with 422 and cleans up .part.
    let node_no_sign = NodeProc::start(
        "stage-worker-tamper",
        json!({"runtime": "static", "models": {}}),
        &[("STAGE_NODE_TOKEN", node_token)],
        &["--token-env", "STAGE_NODE_TOKEN"],
    )
    .await;
    let bad_sha = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    let tamper = http_req(
        node_no_sign.port,
        "POST",
        "/models/stage?model=demo-tiny&filename=tampered.gguf",
        &[
            ("Authorization", &format!("Bearer {node_token}")),
            ("Content-Type", "application/octet-stream"),
            ("X-Locaility-Sha256", bad_sha),
        ],
        payload,
    )
    .await;
    assert_eq!(
        tamper.status,
        422,
        "checksum mismatch must return 422, got {}",
        tamper.text()
    );
    let bad_dir = node_no_sign.state_dir.join("models").join("staged");
    assert!(
        !bad_dir.join("tampered.gguf").exists() && !bad_dir.join("tampered.gguf.part").exists(),
        "tampered upload must delete .part and leave no committed file"
    );

    // 5. Malformed GGUF header (starts with b"GGUF" + invalid version) must be hard-rejected with 422.
    let malformed_gguf = b"GGUF-FAKE-BROKEN-HEADER";
    let malformed_sha = "572888c91ea684ecde1865dc3466436b1a67328c6f2077239e64a32ff902ca8b";
    let bad_hdr = http_req(
        node_no_sign.port,
        "POST",
        "/models/stage?model=broken&filename=broken.gguf",
        &[
            ("Authorization", &format!("Bearer {node_token}")),
            ("Content-Type", "application/octet-stream"),
            ("X-Locaility-Sha256", malformed_sha),
        ],
        malformed_gguf,
    )
    .await;
    assert_eq!(bad_hdr.status, 422, "got: {}", bad_hdr.text());
    assert_eq!(bad_hdr.json()["error"]["code"], "malformed_gguf_header");
    assert!(!bad_dir.join("broken.gguf").exists() && !bad_dir.join("broken.gguf.part").exists());

    // 6. Disallowed pickle artifact extension (.pkl) is rejected with 400 before touching disk.
    let pkl_resp = http_req(
        node_no_sign.port,
        "POST",
        "/models/stage?model=evil&filename=evil.pkl",
        &[
            ("Authorization", &format!("Bearer {node_token}")),
            ("Content-Type", "application/octet-stream"),
            ("X-Locaility-Sha256", malformed_sha),
        ],
        malformed_gguf,
    )
    .await;
    assert_eq!(pkl_resp.status, 400, "got: {}", pkl_resp.text());
    assert_eq!(
        pkl_resp.json()["error"]["code"],
        "disallowed_artifact_format"
    );

    // 7. Non-GGUF synthetic test payload (magic != b"GGUF") is flagged gguf_header_unverified: true.
    let synth_bytes = b"SYNTHETIC-FAKE-WEIGHTS-0123456789";
    let synth_sha = "843b072aabdedc07c9931b4422cebee295ba65cbb918a2d02819056c5499872f";
    let synth_resp = http_req(
        node_no_sign.port,
        "POST",
        "/models/stage?model=synth&filename=synth.gguf",
        &[
            ("Authorization", &format!("Bearer {node_token}")),
            ("Content-Type", "application/octet-stream"),
            ("X-Locaility-Sha256", synth_sha),
        ],
        synth_bytes,
    )
    .await;
    assert_eq!(synth_resp.status, 200, "got: {}", synth_resp.text());
    assert_eq!(synth_resp.json()["gguf_header_unverified"], true);

    // 8. Worker POST /models/stage directly enforces 428 cluster_attestation_required
    // on restricted/non-commercial sidecars without same_entity_cluster=1, and rejects
    // sidecars whose weight_sha256 disagrees with the uploaded payload digest.
    fn b64_test(bytes: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        let mut i = 0;
        while i < bytes.len() {
            let b0 = bytes[i];
            let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
            let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };
            let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
            out.push(T[((n >> 18) & 0x3f) as usize] as char);
            out.push(T[((n >> 12) & 0x3f) as usize] as char);
            out.push(if i + 1 < bytes.len() {
                T[((n >> 6) & 0x3f) as usize] as char
            } else {
                '='
            });
            out.push(if i + 2 < bytes.len() {
                T[(n & 0x3f) as usize] as char
            } else {
                '='
            });
            i += 3;
        }
        out
    }
    let nc_sidecar = json!({
        "schema_version": 1,
        "model_name": "nc-model",
        "source_repo": "CohereLabs/aya-expanse-32b",
        "pinned_revision": "abcdef0123456789abcdef0123456789abcdef01",
        "weight_sha256": synth_sha,
        "license": {
            "license_id": "cc-by-nc-4.0",
            "display_name": "Creative Commons Attribution-NonCommercial 4.0 International",
            "official_url": "https://creativecommons.org/licenses/by-nc/4.0/",
            "commercial_use": "non_commercial",
            "redistribution": "restricted",
            "attribution_required": true,
            "required_ui_badge": "Non-Commercial Only",
            "requires_explicit_consent": true,
            "gated": false,
            "provenance_sources": ["profile:cc-by-nc-4.0"],
            "summary": "Non-commercial research and personal use only; commercial deployment requires a separate upstream agreement.",
            "informational_disclaimer": "Informational metadata only."
        },
        "informational_disclaimer": "Informational metadata only.",
        "recorded_at": "2026-12-31T00:00:00Z"
    });
    let nc_b64 = b64_test(&serde_json::to_vec(&nc_sidecar).unwrap());

    let nc_unattested = http_req(
        node_no_sign.port,
        "POST",
        "/models/stage?model=nc-model&filename=nc-model.gguf",
        &[
            ("Authorization", &format!("Bearer {node_token}")),
            ("Content-Type", "application/octet-stream"),
            ("X-Locaility-Sha256", synth_sha),
            ("x-locaility-license-b64", &nc_b64),
        ],
        synth_bytes,
    )
    .await;
    assert_eq!(
        nc_unattested.status,
        428,
        "restricted/non-commercial worker stage without same_entity_cluster=1 must 428, got {}",
        nc_unattested.text()
    );
    assert_eq!(
        nc_unattested.json()["error"]["code"],
        "cluster_attestation_required"
    );

    let nc_attested = http_req(
        node_no_sign.port,
        "POST",
        "/models/stage?model=nc-model&filename=nc-model.gguf&same_entity_cluster=1",
        &[
            ("Authorization", &format!("Bearer {node_token}")),
            ("Content-Type", "application/octet-stream"),
            ("X-Locaility-Sha256", synth_sha),
            ("x-locaility-license-b64", &nc_b64),
        ],
        synth_bytes,
    )
    .await;
    assert_eq!(
        nc_attested.status,
        200,
        "attested stage failed: {}",
        nc_attested.text()
    );
    assert!(
        bad_dir.join("nc-model.gguf.license.json").is_file(),
        "worker must write <staged>.license.json sidecar"
    );

    let mut wrong_sha_sc = nc_sidecar.clone();
    wrong_sha_sc["weight_sha256"] =
        json!("0000000000000000000000000000000000000000000000000000000000000000");
    let wrong_sha_b64 = b64_test(&serde_json::to_vec(&wrong_sha_sc).unwrap());
    let wrong_sha_resp = http_req(
        node_no_sign.port,
        "POST",
        "/models/stage?model=nc-bad&filename=nc-bad.gguf&same_entity_cluster=1",
        &[
            ("Authorization", &format!("Bearer {node_token}")),
            ("Content-Type", "application/octet-stream"),
            ("X-Locaility-Sha256", synth_sha),
            ("x-locaility-license-b64", &wrong_sha_b64),
        ],
        synth_bytes,
    )
    .await;
    assert_eq!(
        wrong_sha_resp.status,
        400,
        "mismatched sidecar weight_sha256 must 400, got {}",
        wrong_sha_resp.text()
    );
}
