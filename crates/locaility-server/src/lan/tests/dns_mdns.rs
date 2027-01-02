// crates/locaility-server/src/lan/tests/dns_mdns.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests 3-9: DNS wire codec, compression loop/size guards, TXT secret hygiene,
//! mDNS advertising rules, fake-network goodbye/draining, cache TTL/cap, and interfaces.

use std::net::IpAddr;

use super::{ad_spec, cleanup, discovered, test_identity, unique_temp_dir};
use crate::lan::dns_wire::{
    decode_packet, encode_packet, sanitize_display_text, DnsPacket, DnsQuestion, DnsRecord,
    DnsRecordData, CLASS_IN, TYPE_A, TYPE_AAAA, TYPE_PTR, TYPE_SRV, TYPE_TXT,
};
use crate::lan::identity::IdentityRole;
use crate::lan::mdns::{
    build_announcement_packet, build_goodbye_packet, should_advertise_coordinator,
    CoordinatorDiscoveryCache, FakeMdnsNetwork,
};
use crate::lan::net_ifaces::{filter_lan_interfaces, is_allowed_lan_ip, LanInterface};

#[test]
fn dns_wire_roundtrips_ptr_srv_txt_a_aaaa_for_ipv4_and_ipv6() {
    let valid_query: Vec<u8> = vec![
        0x12, 0x34, // id
        0x00, 0x00, // flags: standard query
        0x00, 0x01, // qdcount = 1
        0x00, 0x00, // ancount
        0x00, 0x00, // nscount
        0x00, 0x00, // arcount
        0x0a, b'_', b'l', b'o', b'c', b'a', b'i', b'l', b'i', b't', b'y', 0x04, b'_', b't', b'c',
        b'p', 0x05, b'l', b'o', b'c', b'a', b'l', 0x00, 0x00, 0x0c, // QTYPE = PTR (12)
        0x00, 0x01, // QCLASS = IN (1)
    ];
    let decoded = decode_packet(&valid_query).expect("decode valid DNS query packet");
    assert_eq!(decoded.id, 0x1234);
    assert!(!decoded.is_response);
    assert_eq!(decoded.questions.len(), 1);
    assert_eq!(decoded.questions[0].name, "_locaility._tcp.local.");
    assert_eq!(decoded.questions[0].qtype, TYPE_PTR);
    assert_eq!(decoded.questions[0].qclass, CLASS_IN);

    let packet = DnsPacket {
        id: 0xabcd,
        is_response: true,
        questions: vec![DnsQuestion {
            name: "_locaility._tcp.local.".to_string(),
            qtype: TYPE_PTR,
            qclass: CLASS_IN,
        }],
        answers: vec![
            DnsRecord {
                name: "_locaility._tcp.local.".to_string(),
                rtype: TYPE_PTR,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Ptr("coordinator-01._locaility._tcp.local.".to_string()),
            },
            DnsRecord {
                name: "coordinator-01._locaility._tcp.local.".to_string(),
                rtype: TYPE_SRV,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Srv {
                    priority: 0,
                    weight: 0,
                    port: 18769,
                    target: "coordinator.example.local.".to_string(),
                },
            },
            DnsRecord {
                name: "coordinator-01._locaility._tcp.local.".to_string(),
                rtype: TYPE_TXT,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Txt(vec![
                    "v=1".to_string(),
                    "role=coordinator".to_string(),
                    "fp=sha256:cd".to_string(),
                ]),
            },
            DnsRecord {
                name: "coordinator.example.local.".to_string(),
                rtype: TYPE_A,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::A([192, 0, 2, 10]),
            },
            DnsRecord {
                name: "coordinator.example.local.".to_string(),
                rtype: TYPE_AAAA,
                rclass: CLASS_IN,
                ttl: 120,
                data: DnsRecordData::Aaaa([
                    0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
                ]),
            },
        ],
    };

    let encoded = encode_packet(&packet).expect("encode DNS packet");
    let round = decode_packet(&encoded).expect("decode re-encoded DNS packet");
    assert_eq!(round.id, packet.id);
    assert!(round.is_response);
    assert_eq!(round.questions, packet.questions);
    assert_eq!(round.answers, packet.answers);
}

#[test]
fn dns_wire_rejects_compression_pointer_loops_and_oversized_packets() {
    let loop_packet: Vec<u8> = vec![
        0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0,
        0x0C, // pointer to offset 12 (self-loop)
        0x00, 0x0c, 0x00, 0x01,
    ];
    assert!(
        decode_packet(&loop_packet).is_err(),
        "compression pointer loop must be rejected"
    );

    let oversized = vec![0u8; 9001];
    assert!(
        decode_packet(&oversized).is_err(),
        "oversized packet (9001 bytes) must be rejected"
    );

    let boundary = vec![0u8; 9000];
    assert!(
        decode_packet(&boundary).is_ok(),
        "9000-byte zero-count packet must decode cleanly"
    );
}

#[test]
fn txt_records_exclude_secrets_tokens_models_and_usernames() {
    let sanitized = sanitize_display_text("coordinator-01");
    assert_eq!(sanitized, "coordinator-01");

    let dirty = "coordinator\x00\x01\x1f\x7f\u{4e2d}\u{1f600}";
    let clean = sanitize_display_text(dirty);
    assert!(!clean.is_empty());
    for c in clean.chars() {
        assert!((0x20..=0x7E).contains(&(c as u32)));
    }

    let bounded = sanitize_display_text(&"x".repeat(200));
    assert!(bounded.len() <= 63);

    let home_prefix = format!("/{}/", "home");
    let win_users = format!("C:\\{}\\example\\secrets", "Users");
    let samples = [
        format!("{}{}", "sk-", "abc123samplevalue000000"),
        format!("{}{}", "ghp_", "0000000000000000000000"),
        format!("{}{}", "AKIA", "0000000000000000"),
        format!("{home_prefix}example/.ssh/keyfile"),
        win_users,
    ];
    for sample in &samples {
        let out = sanitize_display_text(sample);
        assert!(!out.contains("abc123"));
        assert!(!out.contains("ghp"));
        assert!(!out.contains("AKIA"));
        assert!(!out.contains(&home_prefix));
        assert!(!out.contains("Users"));
    }
}

#[test]
fn advertising_is_off_by_default_and_disabled_for_worker_or_networked_nodes_off() {
    assert!(!should_advertise_coordinator(false, false, true));
    assert!(should_advertise_coordinator(true, false, true));
    assert!(!should_advertise_coordinator(true, true, true));
    assert!(!should_advertise_coordinator(true, false, false));
    assert!(!should_advertise_coordinator(false, true, false));
}

#[test]
fn fake_mdns_advertises_coordinator_and_removes_on_goodbye_or_draining() {
    let dir = unique_temp_dir("mdns");
    let identity = test_identity(&dir, IdentityRole::Coordinator);
    let spec = ad_spec(&identity);

    let announcement =
        build_announcement_packet(&spec).expect("build_announcement_packet must succeed");
    assert!(announcement.len() <= 9000);

    let mut network = FakeMdnsNetwork::new();
    network
        .publish(announcement, 1_000)
        .expect("publish announcement");
    let found = network.discovered(1_500);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].display_name, "office-primary");
    assert_eq!(found[0].port, 18769);
    assert_eq!(found[0].addr_v4, Some([192, 0, 2, 10]));
    assert_eq!(
        found[0].addr_v6,
        Some([0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10])
    );
    assert_eq!(found[0].fingerprint, identity.fingerprint());
    assert_eq!(found[0].id, identity.id());

    let goodbye = build_goodbye_packet(&spec).expect("build_goodbye_packet must succeed");
    network.publish(goodbye, 2_000).expect("publish goodbye");
    assert!(
        network.discovered(2_100).is_empty(),
        "TTL=0 goodbye must remove coordinator from discovered list"
    );

    cleanup(&dir);
}

#[test]
fn discovery_cache_expires_stale_records_and_caps_candidates() {
    let mut cache = CoordinatorDiscoveryCache::new();
    cache.upsert_with_ttl(discovered("coord-fresh", 0), 120, 10_000);
    assert_eq!(cache.candidates(20_000).len(), 1);
    assert!(
        cache.candidates(135_000).is_empty(),
        "record must expire once TTL elapses"
    );

    for i in 0..70 {
        cache.upsert_with_ttl(discovered(&format!("coord-{i:03}"), 0), 120, 200_000);
    }
    assert!(cache.candidates(201_000).len() <= 64);
}

#[test]
fn interface_selection_excludes_loopback_and_virtual_bridges_by_default() {
    let fixtures = vec![
        LanInterface {
            name: "lo".to_string(),
            index: 1,
            v4: vec![[127, 0, 0, 1]],
            v6: vec![],
        },
        LanInterface {
            name: "docker0".to_string(),
            index: 2,
            v4: vec![[172, 17, 0, 1]],
            v6: vec![],
        },
        LanInterface {
            name: "veth9a2c".to_string(),
            index: 3,
            v4: vec![[172, 18, 0, 2]],
            v6: vec![],
        },
        LanInterface {
            name: "eth0".to_string(),
            index: 4,
            v4: vec![[192, 0, 2, 10]],
            v6: vec![],
        },
    ];
    let selected = filter_lan_interfaces(&fixtures, &[]);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "eth0");

    assert!(is_allowed_lan_ip(
        "192.0.2.10".parse::<IpAddr>().unwrap(),
        &[]
    ));
    assert!(is_allowed_lan_ip(
        "100.64.1.5".parse::<IpAddr>().unwrap(),
        &[]
    ));
    assert!(is_allowed_lan_ip(
        "2001:db8::10".parse::<IpAddr>().unwrap(),
        &[]
    ));
    assert!(!is_allowed_lan_ip(
        "8.8.8.8".parse::<IpAddr>().unwrap(),
        &[]
    ));

    let linux_sample = "\
1: lo    inet 127.0.0.1/8 scope host lo\n\
2: eth0@if3    inet 192.0.2.10/24 brd 192.0.2.255 scope global eth0\n\
2: eth0@if3    inet6 2001:db8::10/64 scope global\n";
    let linux_parsed = crate::lan::net_ifaces::parse_linux_ip_o_addr(linux_sample);
    assert_eq!(linux_parsed.len(), 1);
    assert_eq!(linux_parsed[0].name, "eth0");
    assert_eq!(linux_parsed[0].index, 2);
    assert_eq!(linux_parsed[0].v4, vec![[192, 0, 2, 10]]);
    assert_eq!(linux_parsed[0].v6.len(), 1);

    let mac_sample = "\
lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384\n\
\tinet 127.0.0.1 netmask 0xff000000\n\
en0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500\n\
\tinet 198.51.100.20 netmask 0xffffff00 broadcast 198.51.100.255\n\
\tinet6 2001:db8::20%en0 prefixlen 64 scopeid 0x4\n";
    let mac_parsed = crate::lan::net_ifaces::parse_macos_ifconfig(mac_sample);
    assert_eq!(mac_parsed.len(), 1);
    assert_eq!(mac_parsed[0].name, "en0");
    assert_eq!(mac_parsed[0].v4, vec![[198, 51, 100, 20]]);
    assert_eq!(mac_parsed[0].v6.len(), 1);
}

#[tokio::test]
async fn udp_mdns_responder_sends_rfc6762_legacy_unicast_reply_to_ephemeral_querier() {
    let dir = unique_temp_dir("mdns-unicast-reply");
    let id = test_identity(&dir, IdentityRole::Coordinator);
    let spec = ad_spec(&id);
    let expected_fp = spec.identity.fingerprint();
    let bus = std::sync::Arc::new(crate::events::EventBus::new());
    let rx_sock = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("bind loopback query listener");
    let rx_addr = rx_sock.local_addr().unwrap();

    let mut handle =
        crate::lan::mdns::MdnsAdvertiserHandle::spawn_udp_advertiser_with_query_socket(
            spec,
            bus,
            std::time::Duration::from_secs(60),
            Some(rx_sock),
        )
        .expect("spawn advertiser");

    let client = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral querier");
    let query_pkt = DnsPacket {
        id: 0,
        is_response: false,
        questions: vec![DnsQuestion {
            name: crate::lan::SERVICE_COORDINATOR.to_string(),
            qtype: TYPE_PTR,
            qclass: CLASS_IN,
        }],
        answers: Vec::new(),
    };
    let wire = encode_packet(&query_pkt).unwrap();
    client
        .send_to(&wire, rx_addr)
        .await
        .expect("send PTR query");

    let mut buf = [0u8; 4096];
    let (n, _from) = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        client.recv_from(&mut buf),
    )
    .await
    .expect("timed out waiting for RFC 6762 Section 6.7 unicast reply")
    .expect("recv unicast mDNS reply");
    let mut cache = CoordinatorDiscoveryCache::new();
    cache.ingest_packet(&buf[..n], 1_000).unwrap();
    let found = cache.candidates(1_000);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].fingerprint, expected_fp);

    handle.stop_with_goodbye().await;
    cleanup(&dir);
}
