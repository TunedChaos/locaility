// crates/locaility-server/src/lan/identity.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Issue #168 M1: persistent Ed25519 node identity for LAN coordinator/worker
//! roles. The private seed is stored as base64 JSON under `<state_dir>/identity/`
//! with 0600 permissions on unix; the public metadata sidecar is world-readable.

use std::path::Path;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};

use crate::node_transport::{hmac_sha256, sha256_hex};

/// Role determines the on-disk identity filenames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityRole {
    Coordinator,
    Worker,
}

impl IdentityRole {
    pub fn stem(self) -> &'static str {
        match self {
            IdentityRole::Coordinator => "coordinator",
            IdentityRole::Worker => "worker",
        }
    }
}

/// A loaded or freshly generated Ed25519 node identity.
#[derive(Debug, Clone)]
pub struct NodeIdentity {
    secret: [u8; 32],
    public: [u8; 32],
    role: IdentityRole,
}

impl Drop for NodeIdentity {
    fn drop(&mut self) {
        self.secret.fill(0);
    }
}

impl NodeIdentity {
    /// Load the identity for `role` from `<state_dir>/identity/`, generating and
    /// persisting a fresh Ed25519 keypair when none exists yet.
    pub fn load_or_generate(state_dir: &Path, role: IdentityRole) -> Result<Self, String> {
        let idir = state_dir.join("identity");
        std::fs::create_dir_all(&idir).map_err(|e| format!("create identity dir: {e}"))?;

        let key_path = idir.join(format!("{}.key", role.stem()));
        let pub_path = idir.join(format!("{}.pub", role.stem()));

        if key_path.exists() {
            return Self::load_from_key(&key_path, role);
        }

        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|e| format!("getrandom seed: {e}"))?;
        let signing = SigningKey::from_bytes(&seed);
        let public = signing.verifying_key().to_bytes();

        let key_json = serde_json::json!({
            "schema_version": 1,
            "seed_b64": URL_SAFE_NO_PAD.encode(seed),
        });
        crate::kit::atomic_write_private(&key_path, key_json.to_string().as_bytes())
            .map_err(|e| format!("write {}: {e}", key_path.display()))?;
        #[cfg(unix)]
        Self::tighten_0600(&key_path);

        let pub_json = serde_json::json!({
            "schema_version": 1,
            "role": role.stem(),
            "public_key_b64": URL_SAFE_NO_PAD.encode(public),
            "fingerprint": fingerprint_of_pubkey(&public),
            "coordinator_id": id_of_pubkey(&public),
            "node_id": id_of_pubkey(&public),
            "created_at": crate::clock::utc_now_iso(),
        });
        std::fs::write(&pub_path, pub_json.to_string())
            .map_err(|e| format!("write {}: {e}", pub_path.display()))?;

        let secret = seed;
        seed.fill(0);
        Ok(Self {
            secret,
            public,
            role,
        })
    }

    fn load_from_key(key_path: &Path, role: IdentityRole) -> Result<Self, String> {
        #[cfg(unix)]
        Self::tighten_0600(key_path);

        let text = std::fs::read_to_string(key_path).map_err(|e| format!("read key: {e}"))?;
        let value: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("parse key json: {e}"))?;
        let seed_b64 = value
            .get("seed_b64")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "key json missing seed_b64".to_string())?;
        let raw = URL_SAFE_NO_PAD
            .decode(seed_b64)
            .map_err(|e| format!("decode seed_b64: {e}"))?;
        if raw.len() != 32 {
            return Err("seed_b64 must decode to 32 bytes".to_string());
        }
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&raw);
        let signing = SigningKey::from_bytes(&seed);
        let public = signing.verifying_key().to_bytes();
        let secret = seed;
        seed.fill(0);
        Ok(Self {
            secret,
            public,
            role,
        })
    }

    #[cfg(unix)]
    fn tighten_0600(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.permissions().mode() & 0o777 != 0o600 {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    /// Role label (`"coordinator"` or `"worker"`).
    pub fn role_str(&self) -> &'static str {
        self.role.stem()
    }

    /// `sha256:<64 lowercase hex>` of the raw Ed25519 verifying key bytes.
    pub fn fingerprint(&self) -> String {
        fingerprint_of_pubkey(&self.public)
    }

    /// First 32 chars of the fingerprint hex; the short node id.
    pub fn id(&self) -> String {
        id_of_pubkey(&self.public)
    }

    pub fn public_key_bytes(&self) -> &[u8; 32] {
        &self.public
    }

    pub fn public_key_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.public)
    }

    /// Sign `msg` with this identity's Ed25519 secret key.
    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        let signing = SigningKey::from_bytes(&self.secret);
        signing.sign(msg).to_bytes()
    }

    /// Verify an Ed25519 signature over `msg` against raw public key bytes.
    pub fn verify_pubkey(pk: &[u8], msg: &[u8], sig: &[u8]) -> bool {
        if pk.len() != 32 || sig.len() != 64 {
            return false;
        }
        let mut pk_arr = [0u8; 32];
        pk_arr.copy_from_slice(pk);
        let mut sig_arr = [0u8; 64];
        sig_arr.copy_from_slice(sig);
        let Ok(verifying) = VerifyingKey::from_bytes(&pk_arr) else {
            return false;
        };
        let signature = ed25519_dalek::Signature::from_bytes(&sig_arr);
        verifying.verify(msg, &signature).is_ok()
    }
}

/// `sha256:<64 lowercase hex>` of raw Ed25519 verifying key bytes.
pub fn fingerprint_of_pubkey(pk: &[u8; 32]) -> String {
    format!("sha256:{}", sha256_hex(pk))
}

/// First 32 chars of the fingerprint hex for raw verifying key bytes.
pub fn id_of_pubkey(pk: &[u8; 32]) -> String {
    sha256_hex(pk)[..32].to_string()
}

/// Derive a 32-byte directional AEAD subkey from ephemeral X25519 DH output,
/// full handshake transcript bytes, and directional domain label.
pub fn derive_aead_subkey(dh_material: &[u8], transcript: &[u8], domain_label: &[u8]) -> [u8; 32] {
    let mut ctx = Vec::with_capacity(transcript.len() + 1 + domain_label.len());
    ctx.extend_from_slice(transcript);
    ctx.push(0u8);
    ctx.extend_from_slice(domain_label);
    hmac_sha256(dh_material, &ctx)
}
