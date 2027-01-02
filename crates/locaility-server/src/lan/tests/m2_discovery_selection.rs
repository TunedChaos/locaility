// crates/locaility-server/src/lan/tests/m2_discovery_selection.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Milestone 2 TDD tests (part 1): fake unicast DNS SRV/TXT discovery,
//! IT-provided file/HTTPS config + `print-dns` / `print-it-config`, atomic 0600
//! `client_coordinator.json` persistence/backups/precedence, and nearest-healthy
//! auto-selection ordering.

use std::net::IpAddr;

use super::{cleanup, test_identity, unique_temp_dir};
use crate::lan::cli_client::{render_it_config_document, render_unicast_dns_records};
use crate::lan::client_store::{
    ClientCoordinatorStore, SelectionMode, TrustMode, TrustedCoordinatorPin,
};
use crate::lan::dns_wire::{encode_packet, DnsPacket, DnsRecord, DnsRecordData, CLASS_IN};
use crate::lan::identity::IdentityRole;
use crate::lan::it_discovery::{
    fetch_it_config_with, parse_it_config_json, query_unicast_dns_srv, FakeDnsTransport,
    FakeHttpOutcome,
};
use crate::lan::resolver::{
    pick_nearest_healthy, resolve_effective_target, CandidateHealth, CoordinatorCandidate,
    ResolveInputs, ResolvedTargetKind,
};

#[test]
fn fake_unicast_dns_srv_txt_honors_priority_weight_and_filters_incompatible_versions() {
    let dir_a = unique_temp_dir("m2-dns-a");
    let dir_b = unique_temp_dir("m2-dns-b");
    let dir_c = unique_temp_dir("m2-dns-c");
    let id_a = test_identity(&dir_a, IdentityRole::Coordinator);
    let id_b = test_identity(&dir_b, IdentityRole::Coordinator);
    let id_c = test_identity(&dir_c, IdentityRole::Coordinator);

    let svc = "_locaility._tcp.example.com.";
    let pkt = DnsPacket {
        id: 42,
        is_response: true,
        questions: Vec::new(),
        answers: vec![
            // Lower priority value (10) wins over 20; within priority 10, higher weight (80) wins over 20.
            DnsRecord {
                name: svc.to_string(),
                rtype: crate::lan::dns_wire::TYPE_SRV,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Srv {
                    priority: 10,
                    weight: 20,
                    port: 18769,
                    target: "coord-b.example.com.".to_string(),
                },
            },
            DnsRecord {
                name: svc.to_string(),
                rtype: crate::lan::dns_wire::TYPE_SRV,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Srv {
                    priority: 10,
                    weight: 80,
                    port: 18769,
                    target: "coord-a.example.com.".to_string(),
                },
            },
            DnsRecord {
                name: svc.to_string(),
                rtype: crate::lan::dns_wire::TYPE_SRV,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Srv {
                    priority: 20,
                    weight: 100,
                    port: 18769,
                    target: "coord-badver.example.com.".to_string(),
                },
            },
            DnsRecord {
                name: "coord-a.example.com.".to_string(),
                rtype: crate::lan::dns_wire::TYPE_TXT,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Txt(vec![
                    "v=1".into(),
                    format!("id={}", id_a.id()),
                    format!("fp={}", id_a.fingerprint()),
                    "name=office-alpha".into(),
                    "ver=0.48.0".into(),
                    "role=coordinator".into(),
                    "proto=lan-aead-v1".into(),
                ]),
            },
            DnsRecord {
                name: "coord-a.example.com.".to_string(),
                rtype: crate::lan::dns_wire::TYPE_A,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::A([192, 0, 2, 10]),
            },
            DnsRecord {
                name: "coord-b.example.com.".to_string(),
                rtype: crate::lan::dns_wire::TYPE_TXT,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Txt(vec![
                    "v=1".into(),
                    format!("id={}", id_b.id()),
                    format!("fp={}", id_b.fingerprint()),
                    "name=office-beta".into(),
                    "ver=0.48.0".into(),
                    "role=coordinator".into(),
                    "proto=lan-aead-v1".into(),
                ]),
            },
            DnsRecord {
                name: "coord-b.example.com.".to_string(),
                rtype: crate::lan::dns_wire::TYPE_AAAA,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Aaaa([
                    0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x20,
                ]),
            },
            DnsRecord {
                name: "coord-badver.example.com.".to_string(),
                rtype: crate::lan::dns_wire::TYPE_TXT,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Txt(vec![
                    "v=99".into(),
                    format!("id={}", id_c.id()),
                    format!("fp={}", id_c.fingerprint()),
                    "name=future-incompatible".into(),
                    "ver=9.0.0".into(),
                    "role=coordinator".into(),
                ]),
            },
            DnsRecord {
                name: "coord-badver.example.com.".to_string(),
                rtype: crate::lan::dns_wire::TYPE_A,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::A([192, 0, 2, 99]),
            },
        ],
    };
    let wire = encode_packet(&pkt).expect("encode fake DNS packet");
    let fake_dns = FakeDnsTransport::with_packets(vec![wire, vec![0xff; 9500], vec![0x00, 0x01]]);

    let found = query_unicast_dns_srv("example.com", &fake_dns).expect("query unicast DNS");
    assert_eq!(found.len(), 3, "expected 3 SRV records parsed");
    assert_eq!(
        found[0].id,
        id_a.id(),
        "priority 10 weight 80 must rank first"
    );
    assert_eq!(found[0].display_name, "office-alpha");
    assert_eq!(found[0].addr_v4, Some([192, 0, 2, 10]));
    assert!(found[0].protocol_compatible);

    assert_eq!(
        found[1].id,
        id_b.id(),
        "priority 10 weight 20 must rank second"
    );
    assert!(found[1].addr_v6.is_some());
    assert!(found[1].protocol_compatible);

    assert_eq!(found[2].id, id_c.id());
    assert!(
        !found[2].protocol_compatible,
        "v=99 record must be marked protocol-incompatible"
    );

    cleanup(&dir_a);
    cleanup(&dir_b);
    cleanup(&dir_c);
}

#[test]
fn it_config_file_and_https_url_enforce_caps_no_redirects_and_print_helpers() {
    let dir = unique_temp_dir("m2-it-cfg");
    let id = test_identity(&dir, IdentityRole::Coordinator);

    let dns_txt = render_unicast_dns_records(
        &id,
        "example.com",
        "coordinator.example.com",
        18769,
        "office-main",
        300,
    )
    .expect("render DNS records");
    assert!(dns_txt.contains("_locaility._tcp.example.com."));
    assert!(dns_txt.contains("IN SRV"));
    assert!(dns_txt.contains(&id.fingerprint()));

    let doc_json = render_it_config_document(
        &id,
        "https://coordinator.example.com:18769",
        "office-main",
        true,
    )
    .expect("render IT config JSON");
    let parsed = parse_it_config_json(&doc_json).expect("parse rendered IT config");
    assert!(parsed.policy.require_pinned);
    assert!(!parsed.policy.allow_tofu);
    assert_eq!(parsed.coordinators.len(), 1);
    assert_eq!(
        parsed.coordinators[0].fingerprint.as_deref(),
        Some(id.fingerprint().as_str())
    );

    // Non-loopback plaintext HTTP URL must be rejected before fetching.
    let err_http = fetch_it_config_with("http://192.0.2.10/coordinators.json", |_url| {
        FakeHttpOutcome::Body(200, doc_json.as_bytes().to_vec())
    })
    .expect_err("must reject plaintext non-loopback IT config URL");
    assert!(
        err_http.contains("https"),
        "expected https requirement error, got {err_http}"
    );

    // Redirect (302) must be rejected fail-closed (no untrusted redirect following).
    let err_redir = fetch_it_config_with("https://it.example.com/coordinators.json", |_url| {
        FakeHttpOutcome::Redirect(302, "https://evil.example.org/coordinators.json".into())
    })
    .expect_err("must refuse redirect on IT config URL");
    assert!(
        err_redir.contains("redirect"),
        "expected redirect error, got {err_redir}"
    );

    // Oversized body (> 64 KiB) must be rejected fail-closed.
    let huge = vec![b' '; 70_000];
    let err_big = fetch_it_config_with("https://it.example.com/coordinators.json", |_url| {
        FakeHttpOutcome::Body(200, huge.clone())
    })
    .expect_err("must enforce 64 KiB size limit");
    assert!(err_big.contains("size") || err_big.contains("65536") || err_big.contains("64"));

    // Valid HTTPS fetch within size cap succeeds.
    let ok_doc = fetch_it_config_with("https://it.example.com/coordinators.json", |_url| {
        FakeHttpOutcome::Body(200, doc_json.as_bytes().to_vec())
    })
    .expect("valid HTTPS IT config");
    assert_eq!(ok_doc.coordinators.len(), 1);

    cleanup(&dir);
}

#[test]
fn client_store_atomic_0600_backup_precedence_and_forget() {
    let dir = unique_temp_dir("m2-store");
    let id_a = test_identity(&dir, IdentityRole::Coordinator);
    let dir_b = unique_temp_dir("m2-store-b");
    let id_b = test_identity(&dir_b, IdentityRole::Coordinator);

    let mut store = ClientCoordinatorStore::load_or_default(&dir);
    assert_eq!(store.mode, SelectionMode::Local);

    store.mode = SelectionMode::Manual;
    store.selected_id = Some(id_a.id());
    store.selected_url = Some("lan://192.0.2.10:18769".into());
    store.upsert_trusted(TrustedCoordinatorPin {
        id: id_a.id(),
        name: "coord-a".into(),
        url: "lan://192.0.2.10:18769".into(),
        fingerprint: id_a.fingerprint(),
        trust_mode: TrustMode::Pinned,
        allow_plaintext: false,
        source: "mdns".into(),
        pinned_at: "2027-01-02T00:00:00Z".into(),
    });
    store.upsert_trusted(TrustedCoordinatorPin {
        id: id_b.id(),
        name: "coord-b".into(),
        url: "lan://192.0.2.11:18769".into(),
        fingerprint: id_b.fingerprint(),
        trust_mode: TrustMode::Tofu,
        allow_plaintext: false,
        source: "dns_srv".into(),
        pinned_at: "2027-01-02T00:00:00Z".into(),
    });
    store.fallback_order = vec![id_b.id()];
    store.save(&dir).expect("first save");

    let file_path = dir.join("client_coordinator.json");
    assert!(file_path.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "client_coordinator.json must be 0600");
    }

    // Second save must create a backup copy before overwriting.
    store.dns_domain = Some("example.com".into());
    store.save(&dir).expect("second save with backup");
    let backup_dir = dir.join("backups");
    assert!(
        backup_dir.is_dir()
            && std::fs::read_dir(&backup_dir).unwrap().flatten().any(|e| e
                .file_name()
                .to_string_lossy()
                .contains("client_coordinator")),
        "saving existing client_coordinator.json must create a backup first"
    );

    let reloaded = ClientCoordinatorStore::load_or_default(&dir);
    assert_eq!(reloaded.mode, SelectionMode::Manual);
    assert_eq!(reloaded.selected_id.as_deref(), Some(id_a.id().as_str()));
    assert_eq!(reloaded.fallback_order, vec![id_b.id()]);

    // Precedence: CLI flag > LOCAILITY_GATEWAY_URL > saved selection > local default.
    let res_saved = resolve_effective_target(&ResolveInputs {
        cli_coordinator: None,
        cli_fingerprint: None,
        env_gateway_url: None,
        store: &reloaded,
        local_gateway_url: "http://127.0.0.1:18765",
    })
    .expect("resolve saved");
    assert_eq!(res_saved.kind, ResolvedTargetKind::RemotePinned);
    assert_eq!(res_saved.url, "lan://192.0.2.10:18769");

    // Non-loopback plaintext LOCAILITY_GATEWAY_URL without explicit consent must be rejected.
    let err_env = resolve_effective_target(&ResolveInputs {
        cli_coordinator: None,
        cli_fingerprint: None,
        env_gateway_url: Some("http://192.0.2.50:18765"),
        store: &reloaded,
        local_gateway_url: "http://127.0.0.1:18765",
    })
    .expect_err("untrusted plaintext remote env override must fail closed");
    assert!(err_env.contains("plaintext") || err_env.contains("https") || err_env.contains("pin"));

    // HTTPS or loopback env override wins over saved selection.
    let res_env = resolve_effective_target(&ResolveInputs {
        cli_coordinator: None,
        cli_fingerprint: None,
        env_gateway_url: Some("http://127.0.0.1:19999"),
        store: &reloaded,
        local_gateway_url: "http://127.0.0.1:18765",
    })
    .expect("loopback env override");
    assert_eq!(res_env.url, "http://127.0.0.1:19999");

    // Per-request CLI flag wins over env override and saved selection.
    let res_flag = resolve_effective_target(&ResolveInputs {
        cli_coordinator: Some(&id_b.id()),
        cli_fingerprint: None,
        env_gateway_url: Some("http://127.0.0.1:19999"),
        store: &reloaded,
        local_gateway_url: "http://127.0.0.1:18765",
    })
    .expect("cli flag override");
    assert_eq!(res_flag.url, "lan://192.0.2.11:18769");

    // Forget removes pin and resets selection when selected pin is forgotten.
    let mut forgot = reloaded;
    assert!(forgot.forget(&id_a.id()));
    assert_eq!(forgot.mode, SelectionMode::Local);
    assert!(forgot.find_trusted(&id_a.id()).is_none());

    cleanup(&dir);
    cleanup(&dir_b);
}

#[test]
fn nearest_healthy_auto_selection_prefers_local_subnet_rtt_and_keeps_busy_healthy() {
    let local_subnets: Vec<IpAddr> = vec!["192.0.2.5".parse().unwrap()];

    let mk = |id: &str,
              ip: &str,
              trusted: bool,
              health: CandidateHealth,
              rtt_ms: u64,
              proto_ok: bool| {
        CoordinatorCandidate {
            id: id.to_string(),
            name: id.to_string(),
            url: format!("lan://{ip}:18769"),
            peer_ip: ip.parse::<IpAddr>().ok(),
            fingerprint: Some(format!("sha256:{}", "aa".repeat(32))),
            version: "0.48.0".into(),
            role: "coordinator".into(),
            source: "mdns".into(),
            trusted,
            is_local: false,
            protocol_compatible: proto_ok,
            health,
            rtt_ms: Some(rtt_ms),
            queued: 0,
            running: 0,
        }
    };

    let mut local_cand = mk(
        "0000local",
        "127.0.0.1",
        true,
        CandidateHealth::Healthy,
        50,
        true,
    );
    local_cand.is_local = true;
    local_cand.url = "http://127.0.0.1:18765".into();

    let untrusted_fast = mk(
        "1111untrusted",
        "192.0.2.10",
        false,
        CandidateHealth::Healthy,
        1,
        true,
    );
    let draining_same = mk(
        "2222draining",
        "192.0.2.11",
        true,
        CandidateHealth::Draining,
        1,
        true,
    );
    let incompat_same = mk(
        "3333incompat",
        "192.0.2.12",
        true,
        CandidateHealth::Healthy,
        1,
        false,
    );
    let down_same = mk(
        "4444down",
        "192.0.2.13",
        true,
        CandidateHealth::Down,
        1,
        true,
    );
    let mut busy_same_slow = mk(
        "5555busy",
        "192.0.2.20",
        true,
        CandidateHealth::Healthy,
        25,
        true,
    );
    busy_same_slow.queued = 4;
    busy_same_slow.running = 2;
    let same_subnet_fast = mk(
        "6666samefast",
        "192.0.2.21",
        true,
        CandidateHealth::Healthy,
        4,
        true,
    );
    let remote_subnet_faster = mk(
        "7777offsubnet",
        "198.51.100.10",
        true,
        CandidateHealth::Healthy,
        1,
        true,
    );

    // 1. Enabled healthy local gateway wins even over faster LAN candidates.
    let set1 = [
        remote_subnet_faster.clone(),
        same_subnet_fast.clone(),
        untrusted_fast.clone(),
        local_cand,
    ];
    let chosen_local = pick_nearest_healthy(&set1, &local_subnets).expect("local must win");
    assert_eq!(chosen_local.id, "0000local");

    // 2. Without local: same-subnet beats off-subnet, and lowest RTT wins within same subnet.
    // Untrusted, draining, incompatible, and down candidates are excluded.
    let set2 = [
        untrusted_fast.clone(),
        draining_same,
        incompat_same,
        down_same,
        remote_subnet_faster.clone(),
        busy_same_slow.clone(),
        same_subnet_fast,
    ];
    let chosen_subnet =
        pick_nearest_healthy(&set2, &local_subnets).expect("same-subnet fast must win");
    assert_eq!(chosen_subnet.id, "6666samefast");

    // 3. A busy coordinator (queued > 0, running > 0) is still healthy and beats off-subnet!
    let set3 = [untrusted_fast, remote_subnet_faster, busy_same_slow];
    let chosen_busy = pick_nearest_healthy(&set3, &local_subnets)
        .expect("busy same-subnet coordinator remains healthy");
    assert_eq!(chosen_busy.id, "5555busy");
}
