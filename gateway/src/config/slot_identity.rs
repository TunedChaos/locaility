// gateway/src/config/slot_identity.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Worker and slot UUID generation, uniqueness validation, name-or-UUID matching,
//! descriptive default slot naming, and `local-*` / `worker-*` priority ordering.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::config::{Config, SlotConfig};
use crate::device::{device_tier_rank, effective_device};
use crate::node_transport::sha256;

/// True when `s` is a canonical `8-4-4-4-12` ASCII hex UUID.
pub fn is_valid_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    b.iter().enumerate().all(|(i, &c)| match i {
        8 | 13 | 18 | 23 => c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

/// Trim and validate an optional UUID string, normalizing hex digits to lowercase.
pub fn normalize_optional_uuid(value: Option<&str>, field: &str) -> Result<Option<String>, String> {
    let raw = match value.map(str::trim) {
        Some(v) if !v.is_empty() => v,
        _ => return Ok(None),
    };
    if !is_valid_uuid(raw) {
        return Err(format!(
            "invalid {field}: expected 8-4-4-4-12 hex UUID, got {raw:?}"
        ));
    }
    Ok(Some(raw.to_ascii_lowercase()))
}

/// Render 16 raw bytes as a lowercase `8-4-4-4-12` hyphenated hex string.
pub fn format_128b_hyphenated(bytes: [u8; 16]) -> String {
    let mut out = String::with_capacity(36);
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(const_hex_char(b >> 4));
        out.push(const_hex_char(b & 0x0f));
    }
    out
}

fn const_hex_char(nib: u8) -> char {
    match nib & 0x0f {
        0 => '0',
        1 => '1',
        2 => '2',
        3 => '3',
        4 => '4',
        5 => '5',
        6 => '6',
        7 => '7',
        8 => '8',
        9 => '9',
        10 => 'a',
        11 => 'b',
        12 => 'c',
        13 => 'd',
        14 => 'e',
        _ => 'f',
    }
}

/// Fill `buf` with cryptographic random bytes from the OS CSPRNG without
/// spawning external subprocesses or reading `PATH`.
pub(crate) fn fill_os_csprng(buf: &mut [u8]) -> Result<(), String> {
    if buf.is_empty() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut file = std::fs::File::open("/dev/urandom")
            .map_err(|e| format!("cannot open /dev/urandom: {e}"))?;
        file.read_exact(buf)
            .map_err(|e| format!("cannot read {} bytes from /dev/urandom: {e}", buf.len()))
    }
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(
                h_algorithm: *mut std::ffi::c_void,
                pb_buffer: *mut u8,
                cb_buffer: u32,
                dw_flags: u32,
            ) -> i32;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        let len_u32 = u32::try_from(buf.len())
            .map_err(|_| "CSPRNG buffer length exceeds u32::MAX".to_string())?;
        // SAFETY: `buf` is a valid mutable slice of `len_u32` bytes, and
        // `h_algorithm == null` with `BCRYPT_USE_SYSTEM_PREFERRED_RNG` writes
        // `len_u32` system-preferred CSPRNG bytes into `pb_buffer`.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                len_u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(format!(
                "BCryptGenRandom failed with NTSTATUS {:#010x}",
                status as u32
            ));
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = buf;
        Err("no secure random source is available on this platform".to_string())
    }
}

/// Generate a fresh cryptographic RFC 4122 version 4 UUID using OS CSPRNG bytes.
pub fn generate_uuid_v4() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    fill_os_csprng(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format_128b_hyphenated(bytes))
}

fn const_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0' => Some(0),
        b'1' => Some(1),
        b'2' => Some(2),
        b'3' => Some(3),
        b'4' => Some(4),
        b'5' => Some(5),
        b'6' => Some(6),
        b'7' => Some(7),
        b'8' => Some(8),
        b'9' => Some(9),
        b'a' | b'A' => Some(10),
        b'b' | b'B' => Some(11),
        b'c' | b'C' => Some(12),
        b'd' | b'D' => Some(13),
        b'e' | b'E' => Some(14),
        b'f' | b'F' => Some(15),
        _ => None,
    }
}

/// Parse and reconstruct a validated public 36-char slot/node reference tag
/// from constant hex literals for safe CLI status display.
pub fn public_slot_ref(raw: Option<&str>) -> Option<String> {
    let clean = raw.map(str::trim).filter(|s| is_valid_uuid(s))?;
    let sb = clean.as_bytes();
    let offsets = [
        0usize, 2, 4, 6, 9, 11, 14, 16, 19, 21, 24, 26, 28, 30, 32, 34,
    ];
    let mut bytes = [0u8; 16];
    for (idx, &pos) in offsets.iter().enumerate() {
        let hi = const_hex_nibble(sb[pos])?;
        let lo = const_hex_nibble(sb[pos + 1])?;
        bytes[idx] = (hi << 4) | lo;
    }
    Some(format_128b_hyphenated(bytes))
}

/// Deterministic SHA-256 RFC 4122 version 5 style fallback UUID for in-memory
/// configs that omit persisted `uuid` fields on disk.
pub fn deterministic_uuid(ns: &str, key: &str) -> String {
    let digest = sha256(format!("locaility:{ns}:{key}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format_128b_hyphenated(bytes)
}

/// First 8 characters of a UUID for compact pill and TUI display.
pub fn short_uuid(uuid: &str) -> &str {
    let trimmed = uuid.trim();
    if trimmed.len() <= 8 {
        return trimmed;
    }
    let mut end = 8;
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    &trimmed[..end]
}

/// True when `query` matches `name` (exact), `uuid` (case-insensitive full UUID),
/// or a `>= 8` hex-digit prefix of `uuid` (with or without hyphens).
pub fn matches_entity_ref(name: &str, uuid: &str, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return false;
    }
    if q == name {
        return true;
    }
    if uuid.is_empty() {
        return false;
    }
    if q.eq_ignore_ascii_case(uuid) {
        return true;
    }
    if q.len() < 8 || !q.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return false;
    }
    let mut q_hex = Vec::with_capacity(q.len());
    for &b in q.as_bytes() {
        if b != b'-' {
            q_hex.push(b.to_ascii_lowercase());
        }
    }
    if q_hex.len() < 8 {
        return false;
    }
    let mut u_hex = Vec::with_capacity(32);
    for &b in uuid.as_bytes() {
        if b != b'-' {
            u_hex.push(b.to_ascii_lowercase());
        }
    }
    u_hex.starts_with(&q_hex)
}

/// Prefix group rank (`0` = highest priority):
/// - `0`: `local` or `local-*` (case-insensitive)
/// - `1`: `worker` or `worker-*` (case-insensitive)
/// - `2`: all other custom names
pub fn prefix_priority_group(name: &str) -> u8 {
    let t = name.trim();
    if t.eq_ignore_ascii_case("local")
        || t.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("local-"))
    {
        0
    } else if t.eq_ignore_ascii_case("worker")
        || t.get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("worker-"))
    {
        1
    } else {
        2
    }
}

fn digit_run_end(b: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < b.len() && b[end].is_ascii_digit() {
        end += 1;
    }
    end
}

fn strip_leading_zeros(run: &[u8]) -> &[u8] {
    let cut = run.iter().position(|&c| c != b'0').unwrap_or(run.len());
    &run[cut..]
}

/// Case-insensitive natural alphanumeric comparator (`local-gpu-2` < `local-gpu-10`)
/// with leading-zero length and exact-byte tie-breakers for total determinism.
pub fn natural_case_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let ie = digit_run_end(ab, i);
            let je = digit_run_end(bb, j);
            let ar = strip_leading_zeros(&ab[i..ie]);
            let br = strip_leading_zeros(&bb[j..je]);
            let ord = ar
                .len()
                .cmp(&br.len())
                .then_with(|| ar.cmp(br))
                .then_with(|| (ie - i).cmp(&(je - j)));
            if ord != Ordering::Equal {
                return ord;
            }
            i = ie;
            j = je;
        } else {
            let ord = ab[i].to_ascii_lowercase().cmp(&bb[j].to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }
    match (i < ab.len(), j < bb.len()) {
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => a.cmp(b),
    }
}

/// Canonical slot ordering:
/// 1. Slot prefix group (`local` / `local-*`, then `worker` / `worker-*`, then custom)
/// 2. Node prefix group (`local` / `local-*`, then `worker` / `worker-*`, then custom)
/// 3. Device tier (`gpu` < `hybrid` < `cpu` < `nvme`)
/// 4. Natural case-insensitive alphanumeric name
pub fn priority_slot_node_cmp(
    a_name: &str,
    a_node: &str,
    a_dev: &str,
    b_name: &str,
    b_node: &str,
    b_dev: &str,
) -> Ordering {
    prefix_priority_group(a_name)
        .cmp(&prefix_priority_group(b_name))
        .then_with(|| prefix_priority_group(a_node).cmp(&prefix_priority_group(b_node)))
        .then_with(|| device_tier_rank(a_dev).cmp(&device_tier_rank(b_dev)))
        .then_with(|| natural_case_cmp(a_name, b_name))
}

/// Canonical slot ordering within the same node scope.
pub fn priority_slot_cmp(a_name: &str, a_dev: &str, b_name: &str, b_dev: &str) -> Ordering {
    priority_slot_node_cmp(a_name, "local", a_dev, b_name, "local", b_dev)
}

/// Canonical node ordering:
/// 1. Prefix group (`local` / `local-*`, then `worker` / `worker-*`, then custom)
/// 2. Natural case-insensitive alphanumeric name
pub fn priority_node_cmp(a_name: &str, b_name: &str) -> Ordering {
    prefix_priority_group(a_name)
        .cmp(&prefix_priority_group(b_name))
        .then_with(|| natural_case_cmp(a_name, b_name))
}

/// Normalize a device label into a clean descriptive slug (`gpu`, `hybrid`, `cpu`, `nvme`).
pub fn normalize_device_slug(device: &str) -> &'static str {
    match device.trim().to_ascii_lowercase().as_str() {
        "cpu" => "cpu",
        "hybrid" => "hybrid",
        "nvme" | "disk" => "nvme",
        _ => "gpu",
    }
}

/// Build descriptive default slot names for one host/worker scope:
/// - `<scope>-<device>` when only 1 slot uses `<device>` (`local-gpu`, `local-cpu`)
/// - `<scope>-<device>-1`..`<scope>-<device>-N` when 2+ slots share `<device>`
pub fn descriptive_slot_names(scope_prefix: &str, devices: &[&str]) -> Vec<String> {
    let prefix = scope_prefix.trim().trim_end_matches('-');
    let scope = if prefix.is_empty() { "local" } else { prefix };
    let slugs: Vec<&'static str> = devices.iter().map(|d| normalize_device_slug(d)).collect();
    let mut totals: HashMap<&'static str, usize> = HashMap::new();
    for &slug in &slugs {
        *totals.entry(slug).or_insert(0) += 1;
    }
    let mut seen: HashMap<&'static str, usize> = HashMap::new();
    slugs
        .into_iter()
        .map(|slug| {
            let total = totals.get(slug).copied().unwrap_or(1);
            if total <= 1 {
                format!("{scope}-{slug}")
            } else {
                let ord = seen.entry(slug).or_insert(0);
                *ord += 1;
                format!("{scope}-{slug}-{ord}")
            }
        })
        .collect()
}

/// Derive the worker prefix (`worker-<node>` or `<node>` if `node_name` already
/// starts with `worker-`) so every default worker slot matches `worker-*`.
pub fn worker_scope_prefix(node_name: &str) -> String {
    let clean = node_name.trim().trim_matches('-');
    if clean.is_empty() || clean.eq_ignore_ascii_case("worker") {
        "worker".to_string()
    } else if clean
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("worker-"))
    {
        clean.to_string()
    } else {
        format!("worker-{clean}")
    }
}

/// Choose a globally unique `worker-*` slot name when registering a worker's
/// slots on the coordinator.
pub fn unique_worker_slot_name(
    node_name: &str,
    device: &str,
    ordinal: usize,
    same_device_total: usize,
    taken: &HashSet<String>,
) -> String {
    let slug = normalize_device_slug(device);
    let short_candidate = if same_device_total <= 1 {
        format!("worker-{slug}")
    } else {
        format!("worker-{slug}-{ordinal}")
    };
    if !taken.contains(&short_candidate) {
        return short_candidate;
    }
    let scoped = worker_scope_prefix(node_name);
    let base = if same_device_total <= 1 {
        format!("{scoped}-{slug}")
    } else {
        format!("{scoped}-{slug}-{ordinal}")
    };
    if !taken.contains(&base) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}-{n}");
        if !taken.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Validate unique slot names and valid/unique UUIDs across `cfg`, populate
/// deterministic fallback UUIDs when omitted on disk, and sort `cfg.slots` by
/// canonical `local-*` / `worker-*` priority order.
pub fn validate_and_populate_identities(cfg: &mut Config) -> Result<(), String> {
    let host_uuid = normalize_optional_uuid(cfg.gateway.uuid.as_deref(), "gateway.uuid")?
        .unwrap_or_else(|| deterministic_uuid("host", "local"));
    cfg.gateway.uuid = Some(host_uuid.clone());

    let mut seen_node_uuids: HashMap<String, String> = HashMap::new();
    seen_node_uuids.insert(host_uuid, "local".to_string());

    for (node_name, node_cfg) in &mut cfg.nodes {
        let u =
            normalize_optional_uuid(node_cfg.uuid.as_deref(), &format!("nodes.{node_name}.uuid"))?
                .unwrap_or_else(|| deterministic_uuid("node", node_name));
        if let Some(prev) = seen_node_uuids.insert(u.clone(), node_name.clone()) {
            return Err(format!(
                "duplicate node uuid '{u}' shared by '{prev}' and '{node_name}'"
            ));
        }
        node_cfg.uuid = Some(u);
    }

    let mut seen_slot_names: HashSet<String> = HashSet::with_capacity(cfg.slots.len());
    let mut seen_slot_uuids: HashMap<String, String> = HashMap::with_capacity(cfg.slots.len());

    for slot in &mut cfg.slots {
        let trimmed = slot.name.trim().to_string();
        if trimmed.is_empty() {
            return Err("slot name must not be empty in slots[]".to_string());
        }
        if !seen_slot_names.insert(trimmed.clone()) {
            return Err(format!(
                "duplicate slot name '{trimmed}' in slots[]; slot names must be unique"
            ));
        }
        slot.name = trimmed;
        let node_key = slot
            .node
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("local");
        let u =
            normalize_optional_uuid(slot.uuid.as_deref(), &format!("slots[{}].uuid", slot.name))?
                .unwrap_or_else(|| {
                    deterministic_uuid("slot", &format!("{node_key}:{}", slot.name))
                });
        if let Some(prev) = seen_slot_uuids.insert(u.clone(), slot.name.clone()) {
            return Err(format!(
                "duplicate slot uuid '{u}' shared by '{prev}' and '{}'",
                slot.name
            ));
        }
        slot.uuid = Some(u);
    }

    let hw_profile = cfg.profile.clone().unwrap_or_default();
    sort_slot_configs(&mut cfg.slots, &hw_profile);
    Ok(())
}

/// Sort `SlotConfig` entries in-place using `priority_slot_node_cmp`.
pub fn sort_slot_configs(slots: &mut [SlotConfig], hardware_profile: &str) {
    slots.sort_by(|a, b| {
        let node_a = a.node.as_deref().unwrap_or("local");
        let node_b = b.node.as_deref().unwrap_or("local");
        let da = effective_device(a, hardware_profile);
        let db = effective_device(b, hardware_profile);
        priority_slot_node_cmp(&a.name, node_a, da, &b.name, node_b, db)
    });
}

/// Normalize and assign globally unique `worker-*` slot names and RFC 4122 UUIDs
/// when registering a remote worker's slots onto a coordinator config.
pub fn assign_registered_worker_slots(
    node_name: &str,
    slots: &mut [serde_json::Value],
    existing_other_slots: &[serde_json::Value],
) -> Result<(), String> {
    use serde_json::{json, Value};

    let mut taken: HashSet<String> = existing_other_slots
        .iter()
        .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    let mut taken_uuids: HashSet<String> = existing_other_slots
        .iter()
        .filter_map(|s| {
            s.get("uuid")
                .and_then(Value::as_str)
                .filter(|u| is_valid_uuid(u))
                .map(str::to_ascii_lowercase)
        })
        .collect();

    let mut dev_totals: HashMap<&'static str, usize> = HashMap::new();
    for slot in slots.iter() {
        let dev = slot
            .get("device")
            .and_then(Value::as_str)
            .map(normalize_device_slug)
            .unwrap_or("gpu");
        *dev_totals.entry(dev).or_insert(0) += 1;
    }
    let mut dev_seen: HashMap<&'static str, usize> = HashMap::new();

    for slot in slots.iter_mut() {
        let raw_name = slot
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let dev = slot
            .get("device")
            .and_then(Value::as_str)
            .map(normalize_device_slug)
            .unwrap_or("gpu");
        let total = dev_totals.get(dev).copied().unwrap_or(1);
        let ord = {
            let e = dev_seen.entry(dev).or_insert(0);
            *e += 1;
            *e
        };
        let keep_raw = !raw_name.is_empty()
            && !crate::slot_migration::is_legacy_default_slot_name(&raw_name, Some(node_name))
            && prefix_priority_group(&raw_name) == 1
            && !taken.contains(&raw_name);
        let final_name = if keep_raw {
            raw_name
        } else {
            unique_worker_slot_name(node_name, dev, ord, total, &taken)
        };
        taken.insert(final_name.clone());
        slot["name"] = json!(final_name);
        slot["node"] = json!(node_name);

        let existing_uuid = slot
            .get("uuid")
            .and_then(Value::as_str)
            .filter(|u| is_valid_uuid(u))
            .map(str::to_ascii_lowercase)
            .filter(|u| !taken_uuids.contains(u));
        let final_uuid = match existing_uuid {
            Some(u) => u,
            None => generate_uuid_v4()?,
        };
        taken_uuids.insert(final_uuid.clone());
        slot["uuid"] = json!(final_uuid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_v4_and_deterministic_v5_conform_to_rfc4122() {
        let sample = generate_uuid_v4().expect("random v4");
        assert!(is_valid_uuid(&sample));
        assert_eq!(&sample[14..15], "4");
        assert!(matches!(sample.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        assert_eq!(
            public_slot_ref(Some(&sample)).as_deref(),
            Some(sample.as_str())
        );

        let v5_a = deterministic_uuid("slot", "local:local-gpu");
        let v5_b = deterministic_uuid("slot", "local:local-gpu");
        let v5_c = deterministic_uuid("slot", "worker-a:worker-gpu");
        assert_eq!(v5_a, v5_b);
        assert_ne!(v5_a, v5_c);
        assert!(is_valid_uuid(&v5_a));
        assert_eq!(&v5_a[14..15], "5");
        assert_eq!(short_uuid(&v5_a).len(), 8);
    }

    #[test]
    fn entity_ref_matches_name_full_uuid_and_8_char_prefix() {
        let u = "550e8400-e29b-41d4-a716-446655440000";
        assert!(matches_entity_ref("local-gpu", u, "local-gpu"));
        assert!(matches_entity_ref(
            "local-gpu",
            u,
            "  550E8400-E29B-41D4-A716-446655440000 "
        ));
        assert!(matches_entity_ref("local-gpu", u, "550e8400"));
        assert!(matches_entity_ref("local-gpu", u, "550e8400-e29b"));
        assert!(matches_entity_ref("local-gpu", u, "550e8400e29b"));
        assert!(!matches_entity_ref("local-gpu", u, "550e840")); // < 8 chars rejected
        assert!(!matches_entity_ref("local-gpu", u, "other-slot"));
    }

    #[test]
    fn descriptive_names_cover_single_hybrid_and_multi_gpu() {
        assert_eq!(descriptive_slot_names("local", &["gpu"]), vec!["local-gpu"]);
        assert_eq!(descriptive_slot_names("local", &["cpu"]), vec!["local-cpu"]);
        assert_eq!(
            descriptive_slot_names("local", &["gpu", "cpu"]),
            vec!["local-gpu", "local-cpu"]
        );
        assert_eq!(
            descriptive_slot_names("local", &["gpu", "gpu", "cpu"]),
            vec!["local-gpu-1", "local-gpu-2", "local-cpu"]
        );
        assert_eq!(
            descriptive_slot_names("worker", &["gpu", "gpu"]),
            vec!["worker-gpu-1", "worker-gpu-2"]
        );
    }

    #[test]
    fn priority_slot_and_node_ordering_puts_local_then_worker_first() {
        let mut items = vec![
            ("alpha-custom", "gpu"),
            ("worker-gpu-10", "gpu"),
            ("worker-cpu", "cpu"),
            ("worker-gpu-2", "gpu"),
            ("local-cpu", "cpu"),
            ("local-nvme", "nvme"),
            ("local-gpu", "gpu"),
        ];
        items.sort_by(|a, b| priority_slot_cmp(a.0, a.1, b.0, b.1));
        let names: Vec<&str> = items.into_iter().map(|(n, _)| n).collect();
        assert_eq!(
            names,
            vec![
                "local-gpu",
                "local-cpu",
                "local-nvme",
                "worker-gpu-2",
                "worker-gpu-10",
                "worker-cpu",
                "alpha-custom",
            ]
        );

        let mut nodes = vec![
            "zebra",
            "alpha",
            "worker-10",
            "worker-2",
            "local-aux",
            "local",
        ];
        nodes.sort_by(|a, b| priority_node_cmp(a, b));
        assert_eq!(
            nodes,
            vec![
                "local",
                "local-aux",
                "worker-2",
                "worker-10",
                "alpha",
                "zebra"
            ]
        );

        // Custom-named slots on `local` sort ahead of custom-named slots on `worker-*`
        // even on GPU-less hosts where both slots fall back to `cpu`.
        assert_eq!(
            priority_slot_node_cmp("gpu0", "local", "cpu", "cpu0", "worker-a", "cpu"),
            Ordering::Less
        );
    }

    #[test]
    fn csprng_uuid_and_hex_token_succeed_with_empty_path() {
        let _path = crate::kit::test_env::EnvGuard::set("PATH", "");
        fill_os_csprng(&mut []).expect("empty slice succeeds");
        let u1 = generate_uuid_v4().expect("uuid v4 with empty PATH");
        let u2 = generate_uuid_v4().expect("second uuid v4 with empty PATH");
        assert!(is_valid_uuid(&u1));
        assert!(is_valid_uuid(&u2));
        assert_ne!(u1, u2);
        let t1 = crate::cli_install::role::generate_hex_token_32b()
            .expect("32-byte hex token with empty PATH");
        let t2 = crate::cli_install::role::generate_hex_token_32b()
            .expect("second 32-byte hex token with empty PATH");
        assert_eq!(t1.len(), 64);
        assert!(t1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(t1, t2);
    }
}
