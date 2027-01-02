// crates/locaility-server/src/lan/tests/m3_pairing_protocol.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 3 TDD tests (part 1): mutual X25519+Ed25519 SAS pairing handshake,
//! ChaCha20-Poly1305 credential sealing & spoofed-coordinator rejection,
//! isolated `0600` `pending.json` (300s expiry, 3-attempt brute-force lockout,
//! per-IP and global rate limits, `name_conflict` `--as` requirement), and
//! temporary `_locaility-join._tcp.local.` mDNS announcement with `TTL=0` goodbye.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};

use serde_json::json;

use super::{cleanup, test_identity, unique_temp_dir};
use crate::lan::dns_wire::{decode_packet, DnsRecordData};
use crate::lan::identity::IdentityRole;
use crate::lan::net_ifaces::LanInterface;
use crate::lan::pairing::sas_crypto::{
    accept_worker_handshake_on_coordinator, build_worker_handshake_init, finalize_worker_handshake,
    normalize_sas_code, open_credential_bundle, seal_credential_bundle, SealedCredentialBundle,
};
use crate::lan::pairing::store::{
    approve_pending_in_store, list_active_pending, load_approved_nodes, register_pending_request,
    NewPendingInput,
};
use crate::lan::pairing::worker_join::{FakeJoinMdnsSink, WorkerJoinMdnsGuard};
use crate::lan::SERVICE_WORKER_JOIN;

#[test]
fn mutual_x25519_ed25519_sas_handshake_seals_credentials_and_rejects_spoofed_coordinator() {
    let dir_coord = unique_temp_dir("m3-sas-coord");
    let dir_worker = unique_temp_dir("m3-sas-worker");
    let dir_spoof = unique_temp_dir("m3-sas-spoof");

    let coord_id = test_identity(&dir_coord, IdentityRole::Coordinator);
    let worker_id = test_identity(&dir_worker, IdentityRole::Worker);
    let spoof_id = test_identity(&dir_spoof, IdentityRole::Coordinator);

    let init = build_worker_handshake_init(
        &worker_id,
        &coord_id.fingerprint(),
        "worker-alpha",
        "lan://192.0.2.20:18770",
        "0.49.0",
    )
    .expect("worker handshake init");

    let coord_accept = accept_worker_handshake_on_coordinator(
        &coord_id,
        "pair_0123456789abcdef",
        &init.worker_pubkey_b64,
        &init.worker_epk_b64,
        &init.worker_nonce_b64,
        "worker-alpha",
        "lan://192.0.2.20:18770",
        "0.49.0",
        &init.request_sig_b64,
    )
    .expect("coordinator verifies worker Ed25519 signature and accepts");

    assert_eq!(
        normalize_sas_code(&coord_accept.sas_code).as_deref(),
        Some(coord_accept.sas_code.as_str()),
        "SAS code must be DDD-DDD 6-digit format"
    );

    // Spoofed coordinator presenting a different Ed25519 key must be rejected by worker!
    let spoof_accept = accept_worker_handshake_on_coordinator(
        &spoof_id,
        "pair_0123456789abcdef",
        &init.worker_pubkey_b64,
        &init.worker_epk_b64,
        &init.worker_nonce_b64,
        "worker-alpha",
        "lan://192.0.2.20:18770",
        "0.49.0",
        &init.request_sig_b64,
    );
    if let Ok(sp) = spoof_accept {
        let err = finalize_worker_handshake(
            &init,
            &coord_id.fingerprint(),
            &sp.request_id,
            &sp.coord_pubkey_b64,
            &sp.coord_epk_b64,
            &sp.coord_nonce_b64,
            &sp.coord_sig_b64,
        )
        .expect_err("worker must reject spoofed coordinator Ed25519 key");
        assert!(err.contains("fingerprint") || err.contains("signature"));
    }

    // Genuine coordinator handshake finalizes with identical 6-digit SAS and keys!
    let (w_key, w_transcript, w_sas) = finalize_worker_handshake(
        &init,
        &coord_id.fingerprint(),
        &coord_accept.request_id,
        &coord_accept.coord_pubkey_b64,
        &coord_accept.coord_epk_b64,
        &coord_accept.coord_nonce_b64,
        &coord_accept.coord_sig_b64,
    )
    .expect("worker finalizes genuine coordinator handshake");

    assert_eq!(w_sas, coord_accept.sas_code);
    assert_eq!(w_key, coord_accept.pair_key_material);
    assert_eq!(w_transcript, coord_accept.transcript_hash);

    // ChaCha20-Poly1305 sealed credential bundle decrypts cleanly on worker and rejects wrong keys.
    let mut tok_bytes = [0u8; 32];
    let mut sig_bytes = [0u8; 32];
    getrandom::fill(&mut tok_bytes).unwrap();
    getrandom::fill(&mut sig_bytes).unwrap();
    let bundle = SealedCredentialBundle {
        assigned_node_name: "worker-alpha".into(),
        bearer_token: crate::node_transport::hex_encode(&tok_bytes),
        signing_key: crate::node_transport::hex_encode(&sig_bytes),
        coordinator_id: coord_id.id(),
        coordinator_uuid: "00000000-0000-4000-8000-000000000001".into(),
        coordinator_fingerprint: coord_id.fingerprint(),
        coordinator_event_url: Some("https://coordinator.example.local:18765".into()),
    };
    let sealed = seal_credential_bundle(
        &coord_accept.pair_key_material,
        &coord_accept.transcript_hash,
        &bundle,
    )
    .expect("seal credential bundle");
    let opened = open_credential_bundle(&w_key, &w_transcript, &sealed)
        .expect("worker decrypts sealed credential bundle");
    assert_eq!(opened, bundle);

    let mut wrong_key = [0u8; 32];
    getrandom::fill(&mut wrong_key).unwrap();
    assert!(
        open_credential_bundle(&wrong_key, &w_transcript, &sealed).is_err(),
        "wrong AEAD key must fail ChaCha20-Poly1305 authentication"
    );

    cleanup(&dir_coord);
    cleanup(&dir_worker);
    cleanup(&dir_spoof);
}

#[test]
fn pending_store_0600_isolation_300s_expiry_3_attempt_cap_rate_limits_and_name_conflicts() {
    let dir = unique_temp_dir("m3-store");
    let w1 = test_identity(&dir.join("w1"), IdentityRole::Worker);
    let w2 = test_identity(&dir.join("w2"), IdentityRole::Worker);
    let static_nodes: BTreeSet<String> = ["worker-static".to_string()].into_iter().collect();
    let disc_nodes: BTreeSet<String> = ["worker-disc".to_string()].into_iter().collect();

    let mut pair_key = [0u8; 32];
    let mut transcript = [0u8; 32];
    getrandom::fill(&mut pair_key).unwrap();
    getrandom::fill(&mut transcript).unwrap();

    // 1. Colliding name with static node flags name_conflict = true and stays out of approved_nodes.
    let rec1 = register_pending_request(
        &dir,
        &static_nodes,
        &disc_nodes,
        NewPendingInput {
            request_id: "pair_conflict01".into(),
            worker_id: w1.id(),
            worker_pubkey_b64: "pk1".into(),
            fingerprint: w1.fingerprint(),
            proposed_name: "worker-static".into(),
            worker_url: "lan://192.0.2.21:18770".into(),
            version: "0.49.0".into(),
            source_ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 21)),
            hardware_summary: json!({"profile": "llamacpp-single", "gpu_count": 1}),
            sas_code: "123-456".into(),
            pair_key_material: pair_key,
            transcript_hash: transcript,
            now_unix_s: 1_000,
        },
    )
    .expect("register colliding pending request");
    assert!(rec1.name_conflict);
    assert!(
        load_approved_nodes(&dir).is_empty(),
        "pending worker must never enter approved nodes"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("pairing").join("pending.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "pending.json must be mode 0600");
    }

    // Approving colliding name WITHOUT --as must fail closed!
    let err_collision = approve_pending_in_store(
        &dir,
        &static_nodes,
        &disc_nodes,
        "pair_conflict01",
        Some("123-456"),
        None,
        None,
        "coord1",
        "uuid1",
        "sha256:aa",
        None,
        1_010,
    )
    .expect_err("colliding worker name without --as must be refused");
    assert!(err_collision.contains("conflict") || err_collision.contains("--as"));

    // Approving WITH `--as worker-renamed` succeeds and stores 0600 credentials outside config.json!
    let approved = approve_pending_in_store(
        &dir,
        &static_nodes,
        &disc_nodes,
        "pair_conflict01",
        Some("123-456"),
        None,
        Some("worker-renamed"),
        "coord1",
        "00000000-0000-4000-8000-000000000001",
        "sha256:aa",
        None,
        1_015,
    )
    .expect("approve under distinct --as name");
    assert_eq!(approved.name, "worker-renamed");
    assert!(!approved.allow_plaintext);

    // 2. 3 wrong SAS attempts invalidate a pending request immediately.
    register_pending_request(
        &dir,
        &static_nodes,
        &disc_nodes,
        NewPendingInput {
            request_id: "pair_brute02".into(),
            worker_id: w2.id(),
            worker_pubkey_b64: "pk2".into(),
            fingerprint: w2.fingerprint(),
            proposed_name: "worker-two".into(),
            worker_url: "lan://192.0.2.22:18770".into(),
            version: "0.49.0".into(),
            source_ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 22)),
            hardware_summary: json!({"profile": "cpu"}),
            sas_code: "654-321".into(),
            pair_key_material: pair_key,
            transcript_hash: transcript,
            now_unix_s: 1_020,
        },
    )
    .expect("register second pending request");

    for _ in 0..3 {
        let _ = approve_pending_in_store(
            &dir,
            &static_nodes,
            &disc_nodes,
            "pair_brute02",
            Some("000-000"),
            None,
            None,
            "coord1",
            "uuid1",
            "sha256:aa",
            None,
            1_025,
        )
        .expect_err("wrong SAS code must fail");
    }
    // Even the RIGHT SAS code must now be rejected because 3 failed attempts invalidated it!
    assert!(
        approve_pending_in_store(
            &dir,
            &static_nodes,
            &disc_nodes,
            "pair_brute02",
            Some("654-321"),
            None,
            None,
            "coord1",
            "uuid1",
            "sha256:aa",
            None,
            1_026,
        )
        .is_err(),
        "4th attempt after 3 failures must fail closed"
    );

    // 3. Per-IP rate limit (5 requests/min from same IP -> 6th blocked) and 300s expiry.
    let ip_flood = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 99));
    for idx in 0..5 {
        register_pending_request(
            &dir,
            &static_nodes,
            &disc_nodes,
            NewPendingInput {
                request_id: format!("pair_rate_{idx}"),
                worker_id: format!("wid_{idx:028}"),
                worker_pubkey_b64: "pk".into(),
                fingerprint: format!("sha256:{:064x}", idx + 10),
                proposed_name: format!("worker-r{idx}"),
                worker_url: format!("lan://192.0.2.99:{}", 18770 + idx),
                version: "0.49.0".into(),
                source_ip: ip_flood,
                hardware_summary: json!({}),
                sas_code: "111-222".into(),
                pair_key_material: pair_key,
                transcript_hash: transcript,
                now_unix_s: 2_000 + idx as u64,
            },
        )
        .expect("within 5/min per-IP limit");
    }
    assert!(
        register_pending_request(
            &dir,
            &static_nodes,
            &disc_nodes,
            NewPendingInput {
                request_id: "pair_rate_overflow".into(),
                worker_id: "wid_overflow".into(),
                worker_pubkey_b64: "pk".into(),
                fingerprint: format!("sha256:{:064x}", 999),
                proposed_name: "worker-over".into(),
                worker_url: "lan://192.0.2.99:18799".into(),
                version: "0.49.0".into(),
                source_ip: ip_flood,
                hardware_summary: json!({}),
                sas_code: "111-222".into(),
                pair_key_material: pair_key,
                transcript_hash: transcript,
                now_unix_s: 2_010,
            },
        )
        .is_err(),
        "6th request within 60s from same IP must be rate-limited"
    );

    // At t = 2_000 + 305 (> 300s TTL), all those pending requests expire!
    assert!(
        list_active_pending(&dir, 2_310).is_empty(),
        "pending requests past 300s TTL must expire"
    );

    cleanup(&dir);
}

#[test]
fn worker_join_mdns_advertises_only_while_active_and_sends_ttl0_goodbye_on_finish() {
    let dir = unique_temp_dir("m3-join-mdns");
    let worker_id = test_identity(&dir, IdentityRole::Worker);
    let bus = FakeJoinMdnsSink::new();
    let ifaces = vec![LanInterface {
        name: "eth0".into(),
        index: 2,
        v4: vec![[192, 0, 2, 25]],
        v6: Vec::new(),
    }];

    let mut guard = WorkerJoinMdnsGuard::start(
        bus.clone(),
        "studio-worker",
        "worker.example.local.",
        18770,
        worker_id.clone(),
        ifaces,
    )
    .expect("start temporary worker join mDNS announcement");

    let sent = bus.sent_packets();
    assert_eq!(sent.len(), 1);
    let pkt = decode_packet(&sent[0]).expect("valid DNS packet");
    let svc_fqdn = format!("{SERVICE_WORKER_JOIN}.");
    let ptr = pkt
        .answers
        .iter()
        .find(|r| r.name == svc_fqdn || r.name == SERVICE_WORKER_JOIN)
        .expect("_locaility-join._tcp.local. PTR record");
    assert!(ptr.ttl > 0);
    let txt_strings: Vec<String> = pkt
        .answers
        .iter()
        .filter_map(|r| match &r.data {
            DnsRecordData::Txt(items) => Some(items.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(txt_strings.iter().any(|s| s == "role=worker-join"));
    assert!(txt_strings.iter().any(|s| s == "v=1"));
    assert!(
        !txt_strings
            .iter()
            .any(|s| s.contains("token") || s.contains("secret")),
        "worker join TXT must never contain tokens or secrets"
    );

    // Stopping on approve/reject/expire sends TTL=0 goodbye immediately.
    guard.stop_with_goodbye().expect("send TTL=0 goodbye");
    let all_sent = bus.sent_packets();
    assert_eq!(all_sent.len(), 2);
    let bye = decode_packet(&all_sent[1]).expect("valid goodbye packet");
    let bye_ptr = bye
        .answers
        .iter()
        .find(|r| r.name == svc_fqdn || r.name == SERVICE_WORKER_JOIN)
        .expect("goodbye PTR");
    assert_eq!(bye_ptr.ttl, 0, "goodbye packet must set TTL=0");

    cleanup(&dir);
}
