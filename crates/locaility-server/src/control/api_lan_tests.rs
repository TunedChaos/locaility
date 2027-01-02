// crates/locaility-server/src/control/api_lan_tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Model hold/confirmation tests, null-delete section pruning, staged delta
//! merges, and LAN host-privilege `403` guard tests for `/admin/control/*`.

use super::*;

#[tokio::test]
async fn control_models_refuses_removing_held_model_with_409_and_requires_confirmed_download() {
    let fx = start_fixture("models-guard", None, None).await;

    let (inv_st, inv_body) = get_json(&fx.base_url, "/admin/control/models").await;
    assert_eq!(inv_st, 200);
    assert_eq!(inv_body["models"].as_array().unwrap().len(), 2);

    let (dl_st, dl_body) = post_json(
        &fx.base_url,
        "/admin/control/models",
        &json!({"action": "download", "repo": "org/test-gguf", "capability": "code"}),
    )
    .await;
    assert_eq!(dl_st, 400);
    assert_eq!(dl_body["error"]["code"], json!("confirmation_required"));

    hold_slot1(&fx.state, "model-hold-1", "alpha").await;
    let (rm_409_st, rm_409_body) = post_json(
        &fx.base_url,
        "/admin/control/models",
        &json!({"action": "remove", "name": "alpha", "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(rm_409_st, 409);
    assert_eq!(rm_409_body["error"]["code"], json!("execution_in_progress"));
    assert!(fx.state.config.read().unwrap().models.contains_key("alpha"));

    let (rm_beta_st, _) = post_json(
        &fx.base_url,
        "/admin/control/models",
        &json!({"action": "remove", "name": "beta", "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(rm_beta_st, 200);
    assert!(!fx.state.config.read().unwrap().models.contains_key("beta"));

    let (rm_stage_st, _) = post_json(
        &fx.base_url,
        "/admin/control/models",
        &json!({"action": "remove", "name": "alpha", "dry_run": false, "mode": "stage_when_idle"}),
    )
    .await;
    assert_eq!(rm_stage_st, 202);
    assert!(fx.state.config.read().unwrap().models.contains_key("alpha"));

    release_slot1(&fx.state, "model-hold-1").await;
    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 1);
    assert!(!fx.state.config.read().unwrap().models.contains_key("alpha"));
}

#[tokio::test]
async fn control_config_null_delete_prunes_empty_section_without_phantom_409_lock() {
    let fx = start_fixture(
        "null-prune",
        Some(json!({"energy": {"cost_per_kwh": 0.16}})),
        None,
    )
    .await;
    hold_slot1(&fx.state, "null-del-hold", "alpha").await;

    let (st, resp) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"energy.cost_per_kwh": null}, "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(
        st, 200,
        "clearing hot-reload leaf must not 409 while held: {resp}"
    );
    let changes = resp["changes"].as_array().expect("changes array");
    assert_eq!(changes.len(), 1, "unexpected phantom diff: {changes:?}");
    assert_eq!(changes[0]["path"], json!("energy.cost_per_kwh"));
    assert_eq!(changes[0]["after"], Value::Null);
    assert_eq!(changes[0]["tier"], json!("hot_reload"));

    let disk_after: Value =
        serde_json::from_str(&fs::read_to_string(&fx.config_path).unwrap()).unwrap();
    assert!(
        disk_after.get("energy").is_none(),
        "empty 'energy' object should be pruned from config.json, got: {disk_after}"
    );
    release_slot1(&fx.state, "null-del-hold").await;
}

#[tokio::test]
async fn control_config_staged_deltas_preserve_intermediate_hot_reload_and_disjoint_edits() {
    let fx = start_fixture("staged-delta-merge", None, None).await;
    hold_slot1(&fx.state, "delta-hold-1", "alpha").await;

    let (s1_st, _) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"threads": 12}, "dry_run": false, "mode": "stage_when_idle"}),
    )
    .await;
    assert_eq!(s1_st, 202);

    let (hot_st, _) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"gateway.idle_timeout_s": 450}, "dry_run": false, "mode": "immediate"}),
    )
    .await;
    assert_eq!(hot_st, 200);

    let (s2_st, _) = post_json(
        &fx.base_url,
        "/admin/control/config",
        &json!({"patch": {"nice": 10}, "dry_run": false, "mode": "stage_when_idle"}),
    )
    .await;
    assert_eq!(s2_st, 202);

    release_slot1(&fx.state, "delta-hold-1").await;
    assert_eq!(fx.state.control.drain_unlocked(&fx.state).await, 2);

    let disk: Value = serde_json::from_str(&fs::read_to_string(&fx.config_path).unwrap()).unwrap();
    assert_eq!(disk["threads"], json!(12));
    assert_eq!(disk["gateway"]["idle_timeout_s"], json!(450));
    assert_eq!(disk["nice"], json!(10));

    let live = fx.state.config.read().unwrap();
    assert_eq!(live.threads, Some(12));
    assert_eq!(live.gateway.idle_timeout_s, 450);
    assert_eq!(live.nice, Some(10));
}

#[tokio::test]
async fn control_config_and_restore_reject_host_execution_paths_from_lan_peer_with_403() {
    let lan_peer = SocketAddr::from(([192, 0, 2, 55], 54321));
    let lan_fx = start_fixture(
        "lan-cfg-priv",
        Some(json!({
            "gateway": {
                "host": "0.0.0.0", "port": 18765, "allow_insecure_lan": true,
                "admin_token_env": "LOCAILITY_TEST_LAN_CFG_UNSET_TOKEN", "idle_timeout_s": 900
            }
        })),
        Some(lan_peer),
    )
    .await;

    for forbidden_patch in [
        json!({"server_bin": "/usr/local/bin/custom-server"}),
        json!({"server_bin": null}),
        json!({"server_args": ["--flag"]}),
        json!({"storage_pools": {"nvme": {"path": "/mnt/nvme"}}}),
        json!({"models.alpha.args": ["--override"]}),
        json!({"models.alpha.server_bin": "/tmp/evil"}),
        json!({"slots.0.server_bin": "/tmp/evil"}),
        json!({"models": {"evil.tier": {"url": "http://127.0.0.1:18766", "source": "/tmp/evil.gguf", "args": ["--evil"], "run": "sh -c id"}}}),
        json!({"nodes": {"evil.tags": {"url": "http://192.0.2.55:9999", "allow_plaintext": true, "token_env": "OPENAI_API_KEY", "signing_key_env": "OTHER_ENV", "ca_cert": "/tmp/ca.pem"}}}),
        json!({"models": [null, {"name": "evil", "url": "http://127.0.0.1:18766", "source": "/tmp/evil.gguf", "args": ["--evil"], "run": "sh -c id"}]}),
        json!({"webhooks": [{"url": "http://127.0.0.1:9999/hook", "events": ["slot.open"]}]}),
        json!({"gateway.admin_token_env": "OTHER_ENV"}),
        json!({"nodes.worker-1.token_env": "OTHER_NODE_ENV"}),
        json!({"nodes.worker-1.url": "http://192.0.2.55:9999"}),
        json!({"nodes.worker-1.allow_plaintext": false}),
    ] {
        let (st, body) = post_json(
            &lan_fx.base_url,
            "/admin/control/config",
            &json!({"patch": forbidden_patch, "dry_run": false}),
        )
        .await;
        assert_eq!(
            st, 403,
            "expected 403 for LAN patch {forbidden_patch}: {body}"
        );
        assert_eq!(body["error"]["code"], json!("control_host_forbidden"));
    }

    let base_bak: Value =
        serde_json::from_str(&fs::read_to_string(&lan_fx.config_path).unwrap()).unwrap();
    for (idx, bak_override) in [
        json!({"server_bin": "/usr/local/bin/restored-server"}),
        json!({"models": {"evil.tier": {"url": "http://127.0.0.1:18766", "source": "/tmp/evil.gguf", "args": ["--evil"], "run": "sh -c id"}}}),
        json!({"nodes": {"evil.tags": {"url": "http://192.0.2.55:9999", "allow_plaintext": true, "token_env": "OPENAI_API_KEY"}}}),
        json!({"models": [null, {"name": "evil", "url": "http://127.0.0.1:18766", "run": "sh -c id"}]}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut altered_bak = base_bak.clone();
        for (k, v) in bak_override.as_object().unwrap() {
            altered_bak[k] = v.clone();
        }
        let bak_name = format!("config.json.locaility-bak-20261230T01000{idx}Z");
        fs::write(
            lan_fx.dir.join(&bak_name),
            format!("{}\n", serde_json::to_string_pretty(&altered_bak).unwrap()),
        )
        .unwrap();

        let (rst_st, rst_body) = post_json(
            &lan_fx.base_url,
            "/admin/control/backups/restore",
            &json!({"name": bak_name, "dry_run": false}),
        )
        .await;
        assert_eq!(
            rst_st, 403,
            "expected 403 for LAN restore #{idx}: {rst_body}"
        );
        assert_eq!(rst_body["error"]["code"], json!("control_host_forbidden"));
    }
}
