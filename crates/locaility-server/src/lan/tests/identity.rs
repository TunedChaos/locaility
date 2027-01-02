// crates/locaility-server/src/lan/tests/identity.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests 1-2: coordinator Ed25519 identity 0600 persistence and HKDF-SHA256.

use super::{cleanup, is_lower_hex, test_identity, unique_temp_dir};
use crate::lan::identity::{derive_aead_subkey, IdentityRole, NodeIdentity};

#[test]
fn identity_persists_0600_and_stable_sha256_fingerprint() {
    let dir = unique_temp_dir("identity");
    let identity = test_identity(&dir, IdentityRole::Coordinator);

    let fp = identity.fingerprint();
    assert!(
        fp.starts_with("sha256:"),
        "fingerprint must start with sha256:, got {fp}"
    );
    let hex = &fp["sha256:".len()..];
    assert_eq!(hex.len(), 64, "fingerprint hex must be 64 chars, got {hex}");
    assert!(
        is_lower_hex(hex),
        "fingerprint hex must be lowercase, got {hex}"
    );

    let id = identity.id();
    assert_eq!(id.len(), 32, "node id must be 32 hex chars, got {id}");
    assert!(is_lower_hex(&id), "node id must be lowercase hex, got {id}");
    assert_eq!(
        id,
        &hex[..32],
        "node id must match first 32 fingerprint hex"
    );

    let key_path = dir.join("identity").join("coordinator.key");
    assert!(
        key_path.exists(),
        "identity key file missing at {}",
        key_path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key_path)
            .expect("stat key file")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            "identity key file must be mode 0600, got {:o}",
            mode & 0o777
        );
    }

    let pub_path = dir.join("identity").join("coordinator.pub");
    assert!(
        pub_path.exists(),
        "identity public metadata missing at {}",
        pub_path.display()
    );
    let pub_text = std::fs::read_to_string(&pub_path).expect("read coordinator.pub");
    for field in [
        "public_key_b64",
        "fingerprint",
        "coordinator_id",
        "created_at",
    ] {
        assert!(
            pub_text.contains(field),
            "coordinator.pub must contain {field}, got: {pub_text}"
        );
    }
    assert!(pub_text.contains(&fp));
    assert!(pub_text.contains(&id));

    let reloaded = test_identity(&dir, IdentityRole::Coordinator);
    assert_eq!(reloaded.fingerprint(), fp);
    assert_eq!(reloaded.id(), id);
    assert_eq!(reloaded.public_key_bytes(), identity.public_key_bytes());

    let msg = b"locaility-lan-test-message";
    let sig = identity.sign(msg);
    assert!(
        NodeIdentity::verify_pubkey(identity.public_key_bytes(), msg, &sig),
        "identity must verify its own signature"
    );
    assert!(
        !NodeIdentity::verify_pubkey(identity.public_key_bytes(), b"tampered", &sig),
        "tampered message must fail signature verification"
    );

    cleanup(&dir);
}

#[test]
fn derive_aead_subkey_deterministic_and_domain_separated() {
    let mut dh_a = [0u8; 32];
    let mut dh_b = [0u8; 32];
    let mut tr_a = [0u8; 48];
    let mut tr_b = [0u8; 48];
    getrandom::fill(&mut dh_a).expect("random dh_a");
    getrandom::fill(&mut dh_b).expect("random dh_b");
    getrandom::fill(&mut tr_a).expect("random tr_a");
    getrandom::fill(&mut tr_b).expect("random tr_b");
    if dh_a == dh_b {
        dh_b[0] ^= 0x01;
    }
    if tr_a == tr_b {
        tr_b[0] ^= 0x01;
    }

    let out_a1 = derive_aead_subkey(&dh_a, &tr_a, b"locaility-lan-v1-c2s");
    let out_a2 = derive_aead_subkey(&dh_a, &tr_a, b"locaility-lan-v1-c2s");
    assert_eq!(out_a1, out_a2);
    assert_ne!(out_a1, [0u8; 32], "subkey output must not be all-zero stub");

    let out_b = derive_aead_subkey(&dh_a, &tr_a, b"locaility-lan-v1-s2c");
    assert_ne!(out_a1, out_b);

    let out_t2 = derive_aead_subkey(&dh_a, &tr_b, b"locaility-lan-v1-c2s");
    assert_ne!(out_a1, out_t2);

    let out_d2 = derive_aead_subkey(&dh_b, &tr_a, b"locaility-lan-v1-c2s");
    assert_ne!(out_a1, out_d2);
}
