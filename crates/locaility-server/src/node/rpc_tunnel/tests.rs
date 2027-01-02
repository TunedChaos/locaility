// crates/locaility-server/src/node/rpc_tunnel/tests.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Unit and async tunnel tests for RFC 8439 ChaCha20-Poly1305 AEAD, LAN IP
//! classification, coordinator allowlists, frame sequencing, and dead-peer expiry.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::chacha20poly1305::{open, seal};
use super::protocol::{
    coordinator_allowed, derive_tunnel_keys, is_lan_or_private_overlay_ip, read_opened_frame,
    validate_rpc_tunnel_node_url, write_sealed_frame, FRAME_KIND_DATA, MAX_FRAME_PAYLOAD,
};
use super::server::{bridge_aead_tunnel, BridgeConfig};

fn hex_decode(s: &str) -> Vec<u8> {
    let clean: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(clean.len() % 2, 0);
    (0..clean.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn rfc8439_section_2_8_2_test_vector_and_tamper_rejection() {
    let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let aad = hex_decode("50515253c0c1c2c3c4c5c6c7");
    let key_vec = hex_decode("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
    let ctr_vec = hex_decode("070000004041424344454647");
    let want_ct = hex_decode(
        "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
         3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
         92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
         3ff4def08e4b7a9de576d26586cec64b6116",
    );
    let want_tag = hex_decode("1ae10b594f09e26a7e902ecbd0600691");

    let key: [u8; 32] = key_vec.try_into().unwrap();
    let ctr96: [u8; 12] = ctr_vec.try_into().unwrap();
    let expected_tag: [u8; 16] = want_tag.try_into().unwrap();

    let (ct, tag) = seal(&key, &ctr96, &aad, plaintext);
    assert_eq!(ct, want_ct, "RFC 8439 ciphertext mismatch");
    assert_eq!(tag, expected_tag, "RFC 8439 Poly1305 tag mismatch");

    let opened = open(&key, &ctr96, &aad, &ct, &tag).expect("valid open");
    assert_eq!(opened, plaintext);

    // Ciphertext bit flip must fail closed.
    let mut bad_ct = ct.clone();
    bad_ct[10] ^= 0x01;
    assert!(open(&key, &ctr96, &aad, &bad_ct, &tag).is_err());

    // AAD bit flip must fail closed.
    let mut bad_aad = aad.clone();
    bad_aad[0] ^= 0x80;
    assert!(open(&key, &ctr96, &bad_aad, &ct, &tag).is_err());

    // Tag bit flip must fail closed.
    let mut bad_tag = tag;
    bad_tag[15] ^= 0x01;
    assert!(open(&key, &ctr96, &aad, &ct, &bad_tag).is_err());

    // Wrong counter_96 must fail closed.
    let mut bad_ctr = ctr96;
    bad_ctr[11] ^= 0x01;
    assert!(open(&key, &bad_ctr, &aad, &ct, &tag).is_err());
}

#[test]
fn lan_ip_guard_and_fail_closed_coordinator_allowlist() {
    use std::net::Ipv4Addr;

    let parse = |s: &str| s.parse::<IpAddr>().unwrap();
    let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));

    // Allowed LAN / loopback / Tailscale CGNAT / link-local / IPv6 ULA / IPv4-mapped LAN:
    for ok_ip in [
        parse("127.0.0.1"),
        parse("::1"),
        v4(10, 0, 0, 42),
        v4(172, 16, 0, 1),
        v4(172, 31, 255, 254),
        v4(192, 168, 1, 50),
        parse("100.64.0.1"),
        parse("100.127.255.254"),
        parse("169.254.10.20"),
        parse("fd12:3456:789a::1"),
        parse("fe80::1"),
        IpAddr::V6(Ipv4Addr::new(192, 168, 1, 50).to_ipv6_mapped()),
    ] {
        assert!(
            is_lan_or_private_overlay_ip(ok_ip),
            "expected {ok_ip} to be recognized as LAN/private overlay"
        );
    }

    // Rejected public internet / TEST-NET / outside-CGNAT / IPv4-mapped public:
    for pub_ip in [
        "8.8.8.8",
        "1.1.1.1",
        "172.32.0.1",
        "100.128.0.1",
        "198.51.100.10",
        "203.0.113.5",
        "2001:4860:4860::8888",
        "::ffff:8.8.8.8",
    ] {
        assert!(
            !is_lan_or_private_overlay_ip(parse(pub_ip)),
            "expected public IP {pub_ip} to be rejected"
        );
    }

    // Empty allowlist always fails closed even on loopback.
    assert!(!coordinator_allowed(
        &[],
        Some("81ca569b-272b-4cbf-862c-c2802f4416c4"),
        parse("127.0.0.1")
    ));

    let allow = vec![
        "81ca569b-272b-4cbf-862c-c2802f4416c4".to_string(),
        format!("{}/16", Ipv4Addr::new(10, 20, 0, 0)),
        Ipv4Addr::new(192, 168, 50, 10).to_string(),
    ];
    // Matching UUID from LAN IP passes.
    assert!(coordinator_allowed(
        &allow,
        Some("81CA569B-272B-4CBF-862C-C2802F4416C4"),
        v4(192, 168, 1, 99)
    ));
    // Matching CIDR without UUID passes on LAN.
    assert!(coordinator_allowed(&allow, None, v4(10, 20, 3, 4)));
    // Matching exact IP passes on LAN.
    assert!(coordinator_allowed(&allow, None, v4(192, 168, 50, 10)));
    // Public IP ALWAYS fails closed even when coordinator UUID matches!
    assert!(!coordinator_allowed(
        &allow,
        Some("81ca569b-272b-4cbf-862c-c2802f4416c4"),
        parse("8.8.8.8")
    ));
    // Unlisted coordinator UUID and unlisted LAN IP fails closed.
    assert!(!coordinator_allowed(
        &allow,
        Some("deadbeef-0000-4000-8000-000000000000"),
        v4(192, 168, 1, 99)
    ));
}

#[test]
fn rpc_tunnel_url_rejects_https_reverse_proxy_and_enforces_allow_plaintext() {
    assert!(validate_rpc_tunnel_node_url("http://127.0.0.1:18770", false).is_ok());
    assert!(validate_rpc_tunnel_node_url("http://198.51.100.20:18770", true).is_ok());
    let plain_err = validate_rpc_tunnel_node_url("http://198.51.100.20:18770", false)
        .expect_err("off-host http without allow_plaintext must fail");
    assert!(plain_err.contains("allow_plaintext"));

    let https_err = validate_rpc_tunnel_node_url("https://gpu-a.example.com:18770", true)
        .expect_err("https reverse proxy must fail fast for raw HTTP/1.1 Upgrade tunnel");
    assert!(
        https_err.contains("ChaCha20-Poly1305") || https_err.contains("http://"),
        "unexpected error: {https_err}"
    );
}

#[tokio::test]
async fn framed_stream_enforces_monotonic_seq_and_directional_keys() {
    let cn = crate::node_transport::generate_nonce();
    let sn = crate::node_transport::generate_nonce();
    let secret = crate::node_transport::generate_nonce();
    let keys = derive_tunnel_keys(secret.as_bytes(), "sess-0123456789abcdef", 1, &cn, &sn);
    assert_ne!(keys.c2s_key, keys.s2c_key);

    let (mut writer, mut reader) = tokio::io::duplex(256 * 1024);
    let mut w_seq = 0u64;
    let mut r_seq = 0u64;

    let big_payload = vec![0x5Au8; MAX_FRAME_PAYLOAD];
    write_sealed_frame(
        &mut writer,
        &keys.c2s_key,
        &keys.c2s_iv_prefix,
        &mut w_seq,
        FRAME_KIND_DATA,
        &big_payload,
    )
    .await
    .expect("seal frame 0");
    assert_eq!(w_seq, 1);

    // Wrong direction key must fail AEAD open.
    let mut wrong_seq = 0u64;
    let (mut w2, mut r2) = tokio::io::duplex(4096);
    let mut ws2 = 0u64;
    write_sealed_frame(
        &mut w2,
        &keys.c2s_key,
        &keys.c2s_iv_prefix,
        &mut ws2,
        FRAME_KIND_DATA,
        b"hello-rpc",
    )
    .await
    .unwrap();
    assert!(
        read_opened_frame(&mut r2, &keys.s2c_key, &keys.s2c_iv_prefix, &mut wrong_seq)
            .await
            .is_err()
    );

    // Matching direction key decrypts and advances r_seq.
    let frame0 = read_opened_frame(&mut reader, &keys.c2s_key, &keys.c2s_iv_prefix, &mut r_seq)
        .await
        .expect("open frame 0")
        .expect("some frame");
    assert_eq!(frame0.kind, FRAME_KIND_DATA);
    assert_eq!(frame0.payload.len(), MAX_FRAME_PAYLOAD);
    assert_eq!(r_seq, 1);

    // Out-of-order seq must be rejected immediately.
    let mut bad_w_seq = 5u64;
    write_sealed_frame(
        &mut writer,
        &keys.c2s_key,
        &keys.c2s_iv_prefix,
        &mut bad_w_seq,
        FRAME_KIND_DATA,
        b"reordered",
    )
    .await
    .unwrap();
    let seq_err = read_opened_frame(&mut reader, &keys.c2s_key, &keys.c2s_iv_prefix, &mut r_seq)
        .await
        .expect_err("out-of-order sequence must fail");
    assert!(seq_err.contains("sequence") || seq_err.contains("seq"));
}

#[tokio::test]
async fn bridge_pumps_bidirectional_data_heartbeats_and_detects_dead_peer() {
    let cn = crate::node_transport::generate_nonce();
    let sn = crate::node_transport::generate_nonce();
    let secret = crate::node_transport::generate_nonce();
    let keys = derive_tunnel_keys(secret.as_bytes(), "sess-bridge", 0, &cn, &sn);
    let (tun_c, tun_s) = tokio::io::duplex(256 * 1024);
    let (mut app_c, raw_c) = tokio::io::duplex(256 * 1024);
    let (mut app_s, raw_s) = tokio::io::duplex(256 * 1024);

    let hb_c = Arc::new(AtomicU64::new(0));
    let hb_s = Arc::new(AtomicU64::new(0));

    let c_handle = tokio::spawn(bridge_aead_tunnel(
        tun_c,
        raw_c,
        BridgeConfig {
            send_key: keys.c2s_key,
            recv_key: keys.s2c_key,
            send_iv_prefix: keys.c2s_iv_prefix,
            recv_iv_prefix: keys.s2c_iv_prefix,
            heartbeat_interval: Duration::from_millis(60),
            dead_peer_timeout: Duration::from_millis(300),
            last_heartbeat_ms: Some(Arc::clone(&hb_c)),
            fail_on_remote_close: false,
        },
    ));
    let s_handle = tokio::spawn(bridge_aead_tunnel(
        tun_s,
        raw_s,
        BridgeConfig {
            send_key: keys.s2c_key,
            recv_key: keys.c2s_key,
            send_iv_prefix: keys.s2c_iv_prefix,
            recv_iv_prefix: keys.c2s_iv_prefix,
            heartbeat_interval: Duration::from_millis(60),
            dead_peer_timeout: Duration::from_millis(300),
            last_heartbeat_ms: Some(Arc::clone(&hb_s)),
            fail_on_remote_close: false,
        },
    ));

    // Stream > 128 KiB across multiple 64 KiB AEAD frames in both directions.
    let req_bytes: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    app_c.write_all(&req_bytes).await.unwrap();
    let mut got_req = vec![0u8; req_bytes.len()];
    app_s.read_exact(&mut got_req).await.unwrap();
    assert_eq!(got_req, req_bytes);

    app_s.write_all(b"RPC_HELLO_ACK_OK").await.unwrap();
    let mut got_ack = [0u8; 16];
    app_c.read_exact(&mut got_ack).await.unwrap();
    assert_eq!(&got_ack, b"RPC_HELLO_ACK_OK");

    // Idle past one heartbeat window: Ping/Pong must keep tunnel alive beyond 300ms!
    tokio::time::sleep(Duration::from_millis(360)).await;
    assert!(
        !c_handle.is_finished(),
        "heartbeats must keep idle tunnel alive"
    );
    assert!(hb_c.load(Ordering::Relaxed) > 0);
    assert!(hb_s.load(Ordering::Relaxed) > 0);

    // Abort server side without closing tunnel cleanly (simulating hung peer):
    // client bridge must trip dead_peer_timeout within ~350ms!
    let (_dead_write, tun_dead_read) = tokio::io::duplex(4096);
    let (_raw_hold, raw_dead) = tokio::io::duplex(4096);
    let dead_res = tokio::time::timeout(
        Duration::from_secs(2),
        bridge_aead_tunnel(
            tun_dead_read,
            raw_dead,
            BridgeConfig {
                send_key: keys.c2s_key,
                recv_key: keys.s2c_key,
                send_iv_prefix: keys.c2s_iv_prefix,
                recv_iv_prefix: keys.s2c_iv_prefix,
                heartbeat_interval: Duration::from_millis(50),
                dead_peer_timeout: Duration::from_millis(160),
                last_heartbeat_ms: None,
                fail_on_remote_close: true,
            },
        ),
    )
    .await
    .expect("bridge must not hang on silent dead peer");
    assert!(dead_res.is_err(), "silent dead peer must error on timeout");

    drop(app_c);
    drop(app_s);
    c_handle.abort();
    s_handle.abort();
}
