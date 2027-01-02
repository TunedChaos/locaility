// crates/locaility-server/src/sharding/m4_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 4 TDD suite: `hardware_net` link-speed probing & warnings,
//! `planner_sharded` `pooled-sharded` layout, `finder::pooled` (`status`,
//! `need`, `get`, `fit`, RPC cache prune), and `doctor` sharded checks.

use serde_json::json;

use super::e2e_tests::fake_binaries;
use crate::config::Config;
use crate::doctor;
use crate::finder::actions::machine_state;
use crate::finder::commands::{need_report, NeedOpts};
use crate::finder::fit_tiers::build_fleet_fit_report;
use crate::finder::get::{execute_get, GetRequest};
use crate::finder::pooled::prune_local_rpc_cache;
use crate::hardware::{detect_info, GpuInfo, HardwareInfo, GIB};
use crate::hardware_net::{
    classify_sharding_link_warning, format_link_speed_badge, probe_active_lan_link,
};
use crate::kit::test_env::{lock_env, unique_temp_dir, EnvGuard};
use crate::planner::{build_slots, DEFAULT_CONTEXT};
use crate::planner_sharded::plan_pooled_sharded_layout;
use crate::resources::preset;

#[test]
fn hardware_net_probes_link_speed_override_and_classifies_1gbe_wifi_vs_10gbe() {
    let _env_lock = lock_env();
    {
        let _g = EnvGuard::set("LOCAILITY_NET_SPEED_MBPS", "1000");
        let (mbps, kind) = probe_active_lan_link();
        assert_eq!(mbps, Some(1000));
        assert_eq!(kind.as_deref(), Some("ethernet"));
        assert_eq!(format_link_speed_badge(mbps, kind.as_deref()), "1GbE");
        let warn = classify_sharding_link_warning(mbps, kind.as_deref())
            .expect("1GbE must emit sharding latency warning");
        assert!(warn.contains("1GbE"));
    }
    {
        let _g = EnvGuard::set("LOCAILITY_NET_SPEED_MBPS", "600:wifi");
        let (mbps, kind) = probe_active_lan_link();
        assert_eq!(mbps, Some(600));
        assert_eq!(kind.as_deref(), Some("wifi"));
        assert_eq!(format_link_speed_badge(mbps, kind.as_deref()), "Wi-Fi");
        let warn = classify_sharding_link_warning(mbps, kind.as_deref())
            .expect("Wi-Fi must emit sharding warning");
        assert!(warn.contains("Wi-Fi"));
    }
    {
        let _g = EnvGuard::set("LOCAILITY_NET_SPEED_MBPS", "10000:ethernet");
        let (mbps, kind) = probe_active_lan_link();
        assert_eq!(mbps, Some(10_000));
        assert_eq!(format_link_speed_badge(mbps, kind.as_deref()), "10GbE+");
        assert!(classify_sharding_link_warning(mbps, kind.as_deref()).is_none());

        // HardwareInfo::detect_info also stamps net_max_mbps / net_kind!
        let dir = unique_temp_dir("m4-hw-net");
        let hw_file = dir.join("hw.json");
        std::fs::write(
            &hw_file,
            serde_json::to_string(&json!({
                "os": "linux",
                "arch": "x86_64",
                "cpu": "Test",
                "cpu_count": 16,
                "ram_total_bytes": 64 * GIB,
                "ram_available_bytes": 48 * GIB,
                "gpus": [{"vendor":"nvidia","index":0,"name":"GPU","vram_total_mib":16384,"vram_free_mib":16384}],
                "gpu_count": 1,
                "disk_free_bytes": 100 * GIB,
                "profile": "llamacpp-single"
            }))
            .unwrap(),
        )
        .unwrap();
        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_file.to_str().unwrap());
        let info = detect_info().unwrap();
        assert_eq!(info.net_max_mbps, Some(10_000));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn planner_offers_pooled_sharded_layout_with_per_node_split_and_link_warnings() {
    let local_1gbe = HardwareInfo {
        os: "linux".into(),
        arch: "x86_64".into(),
        cpu_count: 16,
        ram_total_bytes: 64 * GIB,
        ram_available_bytes: 48 * GIB,
        gpus: vec![GpuInfo {
            vendor: "nvidia".into(),
            index: 0,
            name: "RTX".into(),
            vram_total_mib: 16384,
            vram_free_mib: 16384,
            unified: Some(false),
        }],
        gpu_count: 1,
        disk_free_bytes: 200 * GIB,
        profile: "llamacpp-single".into(),
        net_max_mbps: Some(1000),
        net_kind: Some("ethernet".into()),
        ..HardwareInfo::default()
    };
    let res = preset("dedicated").unwrap();

    // No remote nodes -> None (single-host installs unchanged).
    assert!(plan_pooled_sharded_layout(&local_1gbe, &[], DEFAULT_CONTEXT, &res).is_none());

    // Add worker-a with 14.0 GiB usable GPU VRAM on 10GbE (bottlenecked by local's 1GbE!).
    let opt = plan_pooled_sharded_layout(
        &local_1gbe,
        &[(
            "worker-a".to_string(),
            14.0,
            Some(10_000),
            Some("ethernet".to_string()),
        )],
        DEFAULT_CONTEXT,
        &res,
    )
    .expect("pooled-sharded layout");
    assert_eq!(opt.id, "pooled-sharded");
    assert!(!opt.recommended);
    assert_eq!(
        opt.shard_nodes,
        vec!["local".to_string(), "worker-a".to_string()]
    );
    assert_eq!(opt.shard_splits.len(), 2);
    assert!(opt.slot_memory_gib > 24.0);
    assert!(
        opt.link_warning
            .as_deref()
            .is_some_and(|w| w.contains("1GbE")),
        "expected 1GbE bottleneck warning, got {:?}",
        opt.link_warning
    );
    let slots = build_slots(&opt);
    assert!(slots
        .iter()
        .any(|s| s.name == "cluster-sharded" && s.is_sharded()));

    // Upgrade local to 10GbE -> link_warning clears!
    let mut local_10gbe = local_1gbe;
    local_10gbe.net_max_mbps = Some(10_000);
    let opt_fast = plan_pooled_sharded_layout(
        &local_10gbe,
        &[(
            "worker-a".to_string(),
            14.0,
            Some(10_000),
            Some("ethernet".to_string()),
        )],
        DEFAULT_CONTEXT,
        &res,
    )
    .expect("pooled-sharded 10GbE");
    assert!(opt_fast.link_warning.is_none());
}

#[test]
fn finder_pooled_surfaces_sharded_budget_in_status_need_get_fit_and_prunes_rpc_cache() {
    let _env_lock = lock_env();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = unique_temp_dir("m4-finder-pooled");
        let fx_dir = dir.join("hf-fixtures");
        std::fs::create_dir_all(&fx_dir).unwrap();

        let hw_file = dir.join("hw.json");
        std::fs::write(
            &hw_file,
            serde_json::to_string(&json!({
                "os": "linux",
                "arch": "x86_64",
                "cpu": "Test CPU",
                "cpu_count": 16,
                "ram_total_bytes": 32 * GIB,
                "ram_available_bytes": 8 * GIB,
                "gpus": [{"vendor":"nvidia","index":0,"name":"GPU","vram_total_mib":16384,"vram_free_mib":16384}],
                "gpu_count": 1,
                "disk_free_bytes": 150 * GIB,
                "profile": "llamacpp-single"
            }))
            .unwrap(),
        )
        .unwrap();
        let cfg_val = json!({
            "schema_version": 1,
            "runtime": "llamacpp",
            "resources": { "preset": "dedicated", "reserved_vram": 2.0, "reserved_ram": 4.0 },
            "nodes": {
                "worker-a": {
                    "url": "http://198.51.100.20:18770",
                    "allow_plaintext": true,
                    "token_env": "LOCAILITY_NODE_TOKEN"
                }
            },
            "slots": [
                { "name": "local-gpu", "role": "code", "memory_gib": 14.0 },
                { "name": "worker-a-gpu", "node": "worker-a", "role": "code", "memory_gib": 14.0 }
            ],
            "models": {}
        });
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(&cfg_val).unwrap(),
        )
        .unwrap();

        // Offline HF fixtures: one 8B model (~5 GiB, fits single-node slot) and one 32B model (~19.5 GiB, fits pooled 28 GiB sharded!).
        let search_list = json!([
            { "id": "Qwen/Qwen2.5-Coder-8B-GGUF" },
            { "id": "Qwen/Qwen2.5-Coder-32B-GGUF" }
        ]);
        for srt in ["downloads", "trendingScore"] {
            for term in ["code", "coder", "instruct"] {
                std::fs::write(
                    fx_dir.join(format!("search_text-generation__{srt}__{term}.json")),
                    serde_json::to_string(&search_list).unwrap(),
                )
                .unwrap();
            }
        }
        std::fs::write(
            fx_dir.join("model_Qwen_Qwen2.5-Coder-8B-GGUF.json"),
            serde_json::to_string(&json!({
                "id": "Qwen/Qwen2.5-Coder-8B-GGUF",
                "sha": "0123456789abcdef0123456789abcdef01234567",
                "pipeline_tag": "text-generation",
                "downloads": 50000,
                "likes": 400,
                "lastModified": "2026-11-01T00:00:00Z",
                "tags": ["code", "gguf"],
                "siblings": [
                    { "rfilename": "qwen2.5-coder-8b-Q4_K_M.gguf", "size": 5 * GIB }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            fx_dir.join("model_Qwen_Qwen2.5-Coder-32B-GGUF.json"),
            serde_json::to_string(&json!({
                "id": "Qwen/Qwen2.5-Coder-32B-GGUF",
                "sha": "fedcba9876543210fedcba9876543210fedcba98",
                "pipeline_tag": "text-generation",
                "downloads": 90000,
                "likes": 900,
                "lastModified": "2026-12-01T00:00:00Z",
                "tags": ["code", "gguf"],
                "siblings": [
                    { "rfilename": "qwen2.5-coder-32b-Q4_K_M.gguf", "size": 18 * GIB }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let _hw = EnvGuard::set("LOCAILITY_HARDWARE_JSON", hw_file.to_str().unwrap());
        let _fx = EnvGuard::set("LOCAILITY_HF_FIXTURES", fx_dir.to_str().unwrap());

        // 1. machine_state reports pooled_vram_budget_gib == 28.0 across local + worker-a!
        let st = machine_state(&cfg_val, &dir, None);
        assert_eq!(st.pooled_vram_budget_gib, Some(28.0));
        assert_eq!(
            st.pooled_shard_nodes,
            vec!["local".to_string(), "worker-a".to_string()]
        );

        // 2. need_report ranks 8B as fit="slot" and oversized 32B as fit="sharded"!
        let rep = need_report(&["coding".into()], &NeedOpts { all: true, ..NeedOpts::default() }, &dir)
            .expect("need_report");
        let code_rows = rep.candidates.get("code").expect("code candidates");
        let row_8b = code_rows
            .iter()
            .find(|r| r.id == "Qwen/Qwen2.5-Coder-8B-GGUF")
            .expect("8B candidate");
        let row_32b = code_rows
            .iter()
            .find(|r| r.id == "Qwen/Qwen2.5-Coder-32B-GGUF")
            .expect("32B candidate");
        assert_eq!(row_8b.fit.fits, "slot");
        assert_eq!(row_32b.fit.fits, "sharded");
        assert!(row_32b.vram_ok, "32B must fit pooled sharded VRAM");

        // 3. execute_get dry-run on 32B (`now: true`, `download: false`) reports zero memory block!
        let get_out = execute_get(
            &GetRequest {
                repo: "Qwen/Qwen2.5-Coder-32B-GGUF".into(),
                capability: "code".into(),
                now: true,
                download: false,
                ..GetRequest::default()
            },
            &dir,
        )
        .await
        .expect("dry-run get on 32B");
        assert!(
            get_out.blocked.is_empty(),
            "pooled-fitting 32B dry-run should not be memory-blocked: {:?}",
            get_out.blocked
        );
        assert!(!get_out.downloaded);

        // 4. llm-find fit report includes "node": "cluster-sharded" row fitting 20 GiB weights!
        let parsed_cfg = Config::load(&dir.join("config.json")).unwrap();
        let fit_rep = build_fleet_fit_report(&parsed_cfg, &dir, Some("giant-32b"), Some(20.0), None);
        let sharded_cell = fit_rep["matrix"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["node"] == json!("cluster-sharded"))
            .expect("cluster-sharded row in llm-find fit");
        let sharded_tier = sharded_cell["tiers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["mode"] == json!("sharded"))
            .expect("sharded tier entry");
        assert_eq!(sharded_tier["fits"], json!(true));

        // 5. RPC tensor cache pruning (`<state_dir>/cache/rpc`) reports & reclaims bytes!
        let rpc_cache_dir = dir.join("cache").join("rpc");
        std::fs::create_dir_all(&rpc_cache_dir).unwrap();
        std::fs::write(rpc_cache_dir.join("tensor-001.cache"), vec![0xABu8; 4096]).unwrap();
        let dry_cache = prune_local_rpc_cache(&dir, false);
        assert_eq!(dry_cache.reclaimable_bytes, 4096);
        assert_eq!(dry_cache.removed_files, 0);
        let app_cache = prune_local_rpc_cache(&dir, true);
        assert_eq!(app_cache.removed_files, 1);
        assert_eq!(app_cache.reclaimed_bytes, 4096);

        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn doctor_flags_https_shard_url_missing_allowlist_and_1gbe_link_warning() {
    let _env_lock = lock_env();
    let (fake_rpc, _) = fake_binaries();
    let dir = unique_temp_dir("m4-doctor-sharded");

    // 1. https:// URL on a shard worker -> sharding_readiness status == "fail"!
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "runtime": "llamacpp",
            "nodes": {
                "worker-a": {
                    "url": "https://gpu-a.example.com:18770",
                    "token_env": "LOCAILITY_NODE_TOKEN"
                }
            },
            "slots": [
                { "name": "cluster-sharded", "memory_gib": 32.0, "shard_nodes": ["local", "worker-a"] }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let _rpc_bin = EnvGuard::set("LOCAILITY_RPC_SERVER_BIN", fake_rpc.to_str().unwrap());
    let _net1 = EnvGuard::set("LOCAILITY_NET_SPEED_MBPS", "1000");
    let checks_https = doctor::collect(&dir);
    let chk1 = checks_https
        .iter()
        .find(|c| c.id == "sharding_readiness")
        .expect("sharding_readiness check on https");
    assert_eq!(chk1.status, "fail");
    assert!(chk1.detail.contains("http://") || chk1.detail.contains("https://"));

    // 2. Direct http:// + allow_plaintext on 1GbE -> status == "warn" naming 1GbE!
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "runtime": "llamacpp",
            "nodes": {
                "worker-a": {
                    "url": "http://198.51.100.20:18770",
                    "allow_plaintext": true,
                    "token_env": "LOCAILITY_NODE_TOKEN"
                }
            },
            "slots": [
                { "name": "cluster-sharded", "memory_gib": 32.0, "shard_nodes": ["local", "worker-a"] }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let checks_1gbe = doctor::collect(&dir);
    let chk2 = checks_1gbe
        .iter()
        .find(|c| c.id == "sharding_readiness")
        .expect("sharding_readiness check on 1GbE");
    assert_eq!(chk2.status, "warn");
    assert!(chk2.detail.contains("1GbE"));

    // 3. Upgrade link to 10GbE -> status == "ok"!
    let _net10 = EnvGuard::set("LOCAILITY_NET_SPEED_MBPS", "10000");
    let checks_10gbe = doctor::collect(&dir);
    let chk3 = checks_10gbe
        .iter()
        .find(|c| c.id == "sharding_readiness")
        .expect("sharding_readiness check on 10GbE");
    assert_eq!(chk3.status, "ok");

    let _ = std::fs::remove_dir_all(&dir);
}
