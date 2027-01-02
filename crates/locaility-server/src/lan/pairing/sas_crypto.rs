// crates/locaility-server/src/lan/pairing/sas_crypto.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mutual X25519 + Ed25519 pairing transcript, deterministic 6-digit `DDD-DDD`
//! SAS code derivation, authenticated poll signatures, and ChaCha20-Poly1305
//! credential bundle sealing.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::lan::identity::{derive_aead_subkey, fingerprint_of_pubkey, id_of_pubkey, NodeIdentity};
use crate::node_transport::sha256;
use crate::rpc_tunnel::chacha20poly1305::{open, seal, COUNTER_96_LEN, TAG_LEN};

const REQ_DOMAIN: &[u8] = b"locaility-pair-req-v1\0";
const PAIR_DOMAIN: &[u8] = b"locaility-pair-v1\0";
const POLL_DOMAIN: &[u8] = b"locaility-pair-poll-v1\0";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SealedCredentialBundle {
    pub assigned_node_name: String,
    pub bearer_token: String,
    pub signing_key: String,
    pub coordinator_id: String,
    pub coordinator_uuid: String,
    pub coordinator_fingerprint: String,
    pub coordinator_event_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkerHandshakeInit {
    pub worker_epk_b64: String,
    pub worker_nonce_b64: String,
    pub worker_pubkey_b64: String,
    pub request_sig_b64: String,
    pub eph_private_bytes: [u8; 32],
}

impl Drop for WorkerHandshakeInit {
    fn drop(&mut self) {
        self.eph_private_bytes.fill(0);
    }
}

#[derive(Debug, Clone)]
pub struct CoordinatorHandshakeAccept {
    pub request_id: String,
    pub worker_id: String,
    pub worker_fingerprint: String,
    pub coord_epk_b64: String,
    pub coord_nonce_b64: String,
    pub coord_pubkey_b64: String,
    pub coord_sig_b64: String,
    pub pair_key_material: [u8; 32],
    pub transcript_hash: [u8; 32],
    pub sas_code: String,
}

#[must_use]
pub fn normalize_sas_code(raw: &str) -> Option<String> {
    let digits: String = raw.chars().filter(char::is_ascii_digit).collect();
    if digits.len() != 6 {
        return None;
    }
    Some(format!("{}-{}", &digits[..3], &digits[3..]))
}

fn push_len_prefixed(out: &mut Vec<u8>, slice: &[u8]) {
    let len = u32::try_from(slice.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(slice);
}

fn build_request_message(
    worker_pk: &[u8; 32],
    worker_epk: &[u8; 32],
    worker_nonce: &[u8; 16],
    proposed_name: &str,
    worker_url: &str,
    version: &str,
) -> Vec<u8> {
    let mut msg = Vec::with_capacity(256);
    msg.extend_from_slice(REQ_DOMAIN);
    msg.extend_from_slice(worker_pk);
    msg.extend_from_slice(worker_epk);
    msg.extend_from_slice(worker_nonce);
    push_len_prefixed(&mut msg, proposed_name.as_bytes());
    push_len_prefixed(&mut msg, worker_url.as_bytes());
    push_len_prefixed(&mut msg, version.as_bytes());
    msg
}

fn build_pair_transcript(
    request_id: &str,
    worker_pk: &[u8; 32],
    worker_epk: &[u8; 32],
    worker_nonce: &[u8; 16],
    coord_pk: &[u8; 32],
    coord_epk: &[u8; 32],
    coord_nonce: &[u8; 16],
) -> [u8; 32] {
    let mut buf = Vec::with_capacity(256);
    buf.extend_from_slice(PAIR_DOMAIN);
    push_len_prefixed(&mut buf, request_id.as_bytes());
    buf.extend_from_slice(worker_pk);
    buf.extend_from_slice(worker_epk);
    buf.extend_from_slice(worker_nonce);
    buf.extend_from_slice(coord_pk);
    buf.extend_from_slice(coord_epk);
    buf.extend_from_slice(coord_nonce);
    sha256(&buf)
}

fn derive_sas_from_master(pair_key_material: &[u8; 32], transcript_hash: &[u8; 32]) -> String {
    let digest = derive_aead_subkey(pair_key_material, transcript_hash, b"locaility-pair-v1-sas");
    let raw = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03}-{:03}", raw / 1000, raw % 1000)
}

fn decode_exact<const N: usize>(b64: &str, label: &str) -> Result<[u8; N], String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(b64.trim())
        .map_err(|_| format!("malformed base64 for {label}"))?;
    if bytes.len() != N {
        return Err(format!("invalid length for {label} (expected {N} bytes)"));
    }
    let mut arr = [0u8; N];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

pub fn build_worker_handshake_init(
    worker_id: &NodeIdentity,
    _expected_coord_fp: &str,
    proposed_name: &str,
    worker_url: &str,
    version: &str,
) -> Result<WorkerHandshakeInit, String> {
    let mut eph_private_bytes = [0u8; 32];
    let mut worker_nonce = [0u8; 16];
    getrandom::fill(&mut eph_private_bytes).map_err(|e| format!("getrandom epk: {e}"))?;
    getrandom::fill(&mut worker_nonce).map_err(|e| format!("getrandom nonce: {e}"))?;
    let esk = StaticSecret::from(eph_private_bytes);
    let worker_epk = PublicKey::from(&esk).to_bytes();
    let worker_pk = *worker_id.public_key_bytes();

    let req_msg = build_request_message(
        &worker_pk,
        &worker_epk,
        &worker_nonce,
        proposed_name,
        worker_url,
        version,
    );
    let sig = worker_id.sign(&req_msg);

    Ok(WorkerHandshakeInit {
        worker_epk_b64: URL_SAFE_NO_PAD.encode(worker_epk),
        worker_nonce_b64: URL_SAFE_NO_PAD.encode(worker_nonce),
        worker_pubkey_b64: URL_SAFE_NO_PAD.encode(worker_pk),
        request_sig_b64: URL_SAFE_NO_PAD.encode(sig),
        eph_private_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn accept_worker_handshake_on_coordinator(
    coord_id: &NodeIdentity,
    request_id: &str,
    worker_pubkey_b64: &str,
    worker_epk_b64: &str,
    worker_nonce_b64: &str,
    proposed_name: &str,
    worker_url: &str,
    version: &str,
    request_sig_b64: &str,
) -> Result<CoordinatorHandshakeAccept, String> {
    let worker_pk = decode_exact::<32>(worker_pubkey_b64, "worker_pubkey_b64")?;
    let worker_epk = decode_exact::<32>(worker_epk_b64, "worker_epk_b64")?;
    let worker_nonce = decode_exact::<16>(worker_nonce_b64, "worker_nonce_b64")?;
    let req_sig = decode_exact::<64>(request_sig_b64, "request_sig_b64")?;

    let req_msg = build_request_message(
        &worker_pk,
        &worker_epk,
        &worker_nonce,
        proposed_name,
        worker_url,
        version,
    );
    if !NodeIdentity::verify_pubkey(&worker_pk, &req_msg, &req_sig) {
        return Err("worker Ed25519 join signature verification failed".to_string());
    }

    let mut coord_esk_bytes = [0u8; 32];
    let mut coord_nonce = [0u8; 16];
    getrandom::fill(&mut coord_esk_bytes).map_err(|e| format!("getrandom coord epk: {e}"))?;
    getrandom::fill(&mut coord_nonce).map_err(|e| format!("getrandom coord nonce: {e}"))?;
    let coord_esk = StaticSecret::from(coord_esk_bytes);
    coord_esk_bytes.fill(0);
    let coord_epk = PublicKey::from(&coord_esk).to_bytes();
    let coord_pk = *coord_id.public_key_bytes();

    let transcript_hash = build_pair_transcript(
        request_id,
        &worker_pk,
        &worker_epk,
        &worker_nonce,
        &coord_pk,
        &coord_epk,
        &coord_nonce,
    );
    let coord_sig = coord_id.sign(&transcript_hash);
    let shared = coord_esk
        .diffie_hellman(&PublicKey::from(worker_epk))
        .to_bytes();
    let pair_key_material =
        derive_aead_subkey(&shared, &transcript_hash, b"locaility-pair-v1-master");
    let sas_code = derive_sas_from_master(&pair_key_material, &transcript_hash);

    Ok(CoordinatorHandshakeAccept {
        request_id: request_id.to_string(),
        worker_id: id_of_pubkey(&worker_pk),
        worker_fingerprint: fingerprint_of_pubkey(&worker_pk),
        coord_epk_b64: URL_SAFE_NO_PAD.encode(coord_epk),
        coord_nonce_b64: URL_SAFE_NO_PAD.encode(coord_nonce),
        coord_pubkey_b64: URL_SAFE_NO_PAD.encode(coord_pk),
        coord_sig_b64: URL_SAFE_NO_PAD.encode(coord_sig),
        pair_key_material,
        transcript_hash,
        sas_code,
    })
}

pub fn finalize_worker_handshake(
    worker_init: &WorkerHandshakeInit,
    expected_coord_fp: &str,
    request_id: &str,
    coord_pubkey_b64: &str,
    coord_epk_b64: &str,
    coord_nonce_b64: &str,
    coord_sig_b64: &str,
) -> Result<([u8; 32], [u8; 32], String), String> {
    let worker_pk = decode_exact::<32>(&worker_init.worker_pubkey_b64, "worker_pubkey_b64")?;
    let worker_epk = decode_exact::<32>(&worker_init.worker_epk_b64, "worker_epk_b64")?;
    let worker_nonce = decode_exact::<16>(&worker_init.worker_nonce_b64, "worker_nonce_b64")?;
    let coord_pk = decode_exact::<32>(coord_pubkey_b64, "coord_pubkey_b64")?;
    let coord_epk = decode_exact::<32>(coord_epk_b64, "coord_epk_b64")?;
    let coord_nonce = decode_exact::<16>(coord_nonce_b64, "coord_nonce_b64")?;
    let coord_sig = decode_exact::<64>(coord_sig_b64, "coord_sig_b64")?;

    let actual_coord_fp = fingerprint_of_pubkey(&coord_pk);
    let expected = expected_coord_fp.trim();
    if !expected.is_empty() && actual_coord_fp != expected {
        return Err("coordinator_key_changed: coordinator fingerprint mismatch".to_string());
    }

    let transcript_hash = build_pair_transcript(
        request_id,
        &worker_pk,
        &worker_epk,
        &worker_nonce,
        &coord_pk,
        &coord_epk,
        &coord_nonce,
    );
    if !NodeIdentity::verify_pubkey(&coord_pk, &transcript_hash, &coord_sig) {
        return Err("coordinator Ed25519 pairing signature verification failed".to_string());
    }

    let worker_esk = StaticSecret::from(worker_init.eph_private_bytes);
    let shared = worker_esk
        .diffie_hellman(&PublicKey::from(coord_epk))
        .to_bytes();
    let pair_key_material =
        derive_aead_subkey(&shared, &transcript_hash, b"locaility-pair-v1-master");
    let sas_code = derive_sas_from_master(&pair_key_material, &transcript_hash);
    Ok((pair_key_material, transcript_hash, sas_code))
}

pub fn seal_credential_bundle(
    pair_key_material: &[u8; 32],
    transcript_hash: &[u8; 32],
    bundle: &SealedCredentialBundle,
) -> Result<String, String> {
    let aead_key = derive_aead_subkey(
        pair_key_material,
        transcript_hash,
        b"locaility-pair-v1-aead",
    );
    let mut nonce = [0u8; COUNTER_96_LEN];
    getrandom::fill(&mut nonce).map_err(|e| format!("getrandom aead nonce: {e}"))?;
    let plaintext = serde_json::to_vec(bundle).map_err(|e| format!("encode bundle: {e}"))?;
    let (ciphertext, tag) = seal(&aead_key, &nonce, transcript_hash, &plaintext);
    let mut wire = Vec::with_capacity(COUNTER_96_LEN + ciphertext.len() + TAG_LEN);
    wire.extend_from_slice(&nonce);
    wire.extend_from_slice(&ciphertext);
    wire.extend_from_slice(&tag);
    Ok(URL_SAFE_NO_PAD.encode(wire))
}

pub fn open_credential_bundle(
    pair_key_material: &[u8; 32],
    transcript_hash: &[u8; 32],
    sealed_b64: &str,
) -> Result<SealedCredentialBundle, String> {
    let wire = URL_SAFE_NO_PAD
        .decode(sealed_b64.trim())
        .map_err(|_| "malformed sealed credential bundle base64".to_string())?;
    if wire.len() < COUNTER_96_LEN + TAG_LEN {
        return Err("sealed credential bundle too short".to_string());
    }
    let mut nonce = [0u8; COUNTER_96_LEN];
    nonce.copy_from_slice(&wire[..COUNTER_96_LEN]);
    let tag_start = wire.len() - TAG_LEN;
    let ciphertext = &wire[COUNTER_96_LEN..tag_start];
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&wire[tag_start..]);

    let aead_key = derive_aead_subkey(
        pair_key_material,
        transcript_hash,
        b"locaility-pair-v1-aead",
    );
    let plaintext = open(&aead_key, &nonce, transcript_hash, ciphertext, &tag)
        .map_err(|_| "failed to authenticate sealed credential bundle".to_string())?;
    serde_json::from_slice(&plaintext)
        .map_err(|_| "invalid JSON inside sealed credential bundle".to_string())
}

pub fn sign_worker_poll(worker_id: &NodeIdentity, request_id: &str, timestamp_s: u64) -> String {
    let mut msg = Vec::with_capacity(128);
    msg.extend_from_slice(POLL_DOMAIN);
    push_len_prefixed(&mut msg, request_id.as_bytes());
    msg.extend_from_slice(&timestamp_s.to_be_bytes());
    URL_SAFE_NO_PAD.encode(worker_id.sign(&msg))
}

pub fn verify_worker_poll(
    worker_pubkey_b64: &str,
    request_id: &str,
    timestamp_s: u64,
    sig_b64: &str,
    now_s: u64,
) -> Result<(), String> {
    if now_s.abs_diff(timestamp_s) > 300 {
        return Err("stale or future poll timestamp".to_string());
    }
    let worker_pk = decode_exact::<32>(worker_pubkey_b64, "worker_pubkey_b64")?;
    let sig = decode_exact::<64>(sig_b64, "poll_sig_b64")?;
    let mut msg = Vec::with_capacity(128);
    msg.extend_from_slice(POLL_DOMAIN);
    push_len_prefixed(&mut msg, request_id.as_bytes());
    msg.extend_from_slice(&timestamp_s.to_be_bytes());
    if !NodeIdentity::verify_pubkey(&worker_pk, &msg, &sig) {
        return Err("worker poll signature verification failed".to_string());
    }
    Ok(())
}
