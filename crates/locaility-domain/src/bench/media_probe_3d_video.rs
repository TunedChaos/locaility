// crates/locaility-domain/src/bench/media_probe_3d_video.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-Rust binary verifiers for 3D glTF 2.0 (`.glb`, `POST /v1/3d/generations`)
//! and ISO-BMFF video containers (`.mp4`, `POST /v1/videos/generations`),
//! accepting either direct binary payloads or OpenAI-shaped `data[0].b64_json`.

use serde_json::Value;

use crate::licensing::sidecar::b64_decode;

const GLB_CHUNK_JSON: u32 = 0x4E4F_534A;
const GLB_CHUNK_BIN: u32 = 0x004E_4942;

fn distinct_byte_count(buf: &[u8]) -> usize {
    let mut seen = [false; 256];
    let mut count = 0usize;
    for &b in buf {
        let idx = b as usize;
        if !seen[idx] {
            seen[idx] = true;
            count += 1;
        }
    }
    count
}

fn decode_b64_media_envelope(raw: &[u8], kind: &str) -> Result<Vec<u8>, String> {
    let val: Value =
        serde_json::from_slice(raw).map_err(|e| format!("invalid {kind} JSON envelope: {e}"))?;
    let b64_str = val
        .pointer("/data/0/b64_json")
        .and_then(Value::as_str)
        .or_else(|| val.get("b64_json").and_then(Value::as_str))
        .ok_or_else(|| format!("missing data[0].b64_json in {kind} response"))?;
    let compact: String = b64_str
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    b64_decode(&compact).map_err(|e| format!("invalid {kind} base64 payload: {e}"))
}

/// Validate raw glTF 2.0 binary (`.glb`) bytes:
/// - 12-byte header (`b"glTF"`, `version == 2`, `total_len == bytes.len()`)
/// - Chunk 0 (`0x4E4F534A` `JSON`) valid JSON with `asset.version == "2.0"`,
///   non-empty `meshes` containing `>= 1` primitive, and `accessors[..].count > 0`
/// - Chunk 1 (`0x004E4942` `BIN\0`) non-empty with `>= 4` distinct byte values.
pub fn verify_glb_bytes(bytes: &[u8], min_bytes: usize) -> (bool, String) {
    if bytes.len() < min_bytes.max(20) {
        return (
            false,
            format!(
                "GLB payload too small ({} bytes, min {})",
                bytes.len(),
                min_bytes.max(20)
            ),
        );
    }
    if &bytes[0..4] != b"glTF" {
        return (false, "missing glTF binary magic header".to_string());
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != 2 {
        return (
            false,
            format!("unsupported glTF binary version {version} (expected 2)"),
        );
    }
    let total_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    if total_len != bytes.len() {
        return (
            false,
            format!(
                "GLB header length mismatch (declared {total_len}, actual {})",
                bytes.len()
            ),
        );
    }

    let mut pos = 12usize;
    let mut chunk_idx = 0usize;
    let mut mesh_primitives = 0usize;
    let mut max_accessor_count = 0u64;
    let mut bin_total_bytes = 0usize;
    let mut bin_distinct = [false; 256];

    while pos < bytes.len() {
        if pos + 8 > bytes.len() {
            return (false, "truncated GLB chunk header".to_string());
        }
        let clen = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]);
        pos += 8;
        if pos + clen > bytes.len() {
            return (false, "truncated GLB chunk payload".to_string());
        }
        let cdata = &bytes[pos..pos + clen];
        pos += clen;

        if chunk_idx == 0 {
            if ctype != GLB_CHUNK_JSON {
                return (false, "GLB chunk 0 must be JSON (0x4E4F534A)".to_string());
            }
            let doc: Value = match serde_json::from_slice(cdata) {
                Ok(v) => v,
                Err(e) => return (false, format!("invalid GLB JSON chunk: {e}")),
            };
            let asset_ver = doc
                .pointer("/asset/version")
                .and_then(Value::as_str)
                .unwrap_or("");
            if asset_ver != "2.0" {
                return (
                    false,
                    format!("expected glTF asset.version '2.0', got '{asset_ver}'"),
                );
            }
            let Some(meshes) = doc.get("meshes").and_then(Value::as_array) else {
                return (false, "GLB JSON missing meshes array".to_string());
            };
            if meshes.is_empty() {
                return (false, "GLB meshes array is empty".to_string());
            }
            for m in meshes {
                if let Some(prims) = m.get("primitives").and_then(Value::as_array) {
                    mesh_primitives += prims.len();
                }
            }
            if mesh_primitives == 0 {
                return (false, "GLB meshes contain zero primitives".to_string());
            }
            let Some(accessors) = doc.get("accessors").and_then(Value::as_array) else {
                return (false, "GLB JSON missing accessors array".to_string());
            };
            if accessors.is_empty() {
                return (false, "GLB accessors array is empty".to_string());
            }
            for acc in accessors {
                let cnt = acc.get("count").and_then(Value::as_u64).unwrap_or(0);
                if cnt == 0 {
                    return (false, "GLB accessor has count == 0".to_string());
                }
                max_accessor_count = max_accessor_count.max(cnt);
            }
        } else if ctype == GLB_CHUNK_BIN {
            bin_total_bytes += cdata.len();
            for &b in cdata {
                bin_distinct[b as usize] = true;
            }
        }
        chunk_idx += 1;
    }

    if chunk_idx == 0 || max_accessor_count == 0 {
        return (false, "GLB missing valid geometry accessors".to_string());
    }
    if bin_total_bytes == 0 {
        return (
            false,
            "GLB missing non-empty BIN geometry chunk".to_string(),
        );
    }
    let distinct_vals = bin_distinct.iter().filter(|&&v| v).count();
    if distinct_vals < 4 {
        return (
            false,
            format!("GLB BIN chunk appears blank ({distinct_vals} distinct byte values)"),
        );
    }

    (
        true,
        format!(
            "valid glTF 2.0 GLB ({} bytes, {} primitives, max_count={}, bin={} bytes)",
            bytes.len(),
            mesh_primitives,
            max_accessor_count,
            bin_total_bytes
        ),
    )
}

/// Validate either raw `model/gltf-binary` bytes or a JSON response holding
/// `data[0].b64_json`.
pub fn verify_glb_response(raw: &[u8], min_bytes: usize) -> (bool, String) {
    if raw.len() >= 4 && &raw[0..4] == b"glTF" {
        return verify_glb_bytes(raw, min_bytes);
    }
    match decode_b64_media_envelope(raw, "GLB") {
        Ok(decoded) => verify_glb_bytes(&decoded, min_bytes),
        Err(e) => (false, e),
    }
}

type IsoBmffBox<'a> = ([u8; 4], &'a [u8], usize);

fn next_isobmff_box(buf: &[u8]) -> Result<Option<IsoBmffBox<'_>>, String> {
    if buf.is_empty() {
        return Ok(None);
    }
    if buf.len() < 8 {
        return Err("truncated ISO-BMFF box header".to_string());
    }
    let size32 = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let fourcc = [buf[4], buf[5], buf[6], buf[7]];
    let (hdr_len, box_len) = match size32 {
        0 => (8usize, buf.len()),
        1 => {
            if buf.len() < 16 {
                return Err("truncated 64-bit ISO-BMFF largesize box header".to_string());
            }
            let size64 = u64::from_be_bytes([
                buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
            ]);
            if size64 < 16 || size64 > (buf.len() as u64) {
                return Err(format!("invalid 64-bit ISO-BMFF box length {size64}"));
            }
            (16usize, size64 as usize)
        }
        s if (s as usize) < 8 || (s as usize) > buf.len() => {
            return Err(format!(
                "invalid ISO-BMFF box length {s} (remaining {})",
                buf.len()
            ));
        }
        s => (8usize, s as usize),
    };
    Ok(Some((fourcc, &buf[hdr_len..box_len], box_len)))
}

fn parse_mvhd_timescale_and_duration(payload: &[u8]) -> Result<(u32, u64), String> {
    if payload.len() < 20 {
        return Err("truncated mvhd box".to_string());
    }
    let version = payload[0];
    match version {
        0 => {
            let timescale =
                u32::from_be_bytes([payload[12], payload[13], payload[14], payload[15]]);
            let duration = u64::from(u32::from_be_bytes([
                payload[16],
                payload[17],
                payload[18],
                payload[19],
            ]));
            Ok((timescale, duration))
        }
        1 => {
            if payload.len() < 32 {
                return Err("truncated version-1 mvhd box".to_string());
            }
            let timescale =
                u32::from_be_bytes([payload[20], payload[21], payload[22], payload[23]]);
            let duration = u64::from_be_bytes([
                payload[24],
                payload[25],
                payload[26],
                payload[27],
                payload[28],
                payload[29],
                payload[30],
                payload[31],
            ]);
            Ok((timescale, duration))
        }
        other => Err(format!("unsupported mvhd version {other}")),
    }
}

/// Validate raw ISO-BMFF `.mp4` container bytes (32-bit and 64-bit `largesize` boxes):
/// - `ftyp` header box
/// - `moov` box containing `mvhd` (`timescale > 0` and `duration > 0`) and `>= 1` `trak`
/// - `mdat` box with non-empty payload and `>= 8` distinct byte values.
pub fn verify_mp4_bytes(bytes: &[u8], min_bytes: usize) -> (bool, String) {
    if bytes.len() < min_bytes.max(32) {
        return (
            false,
            format!(
                "MP4 payload too small ({} bytes, min {})",
                bytes.len(),
                min_bytes.max(32)
            ),
        );
    }

    let mut pos = 0usize;
    let mut has_ftyp = false;
    let mut mvhd_timing: Option<(u32, u64)> = None;
    let mut trak_count = 0usize;
    let mut mdat_bytes = 0usize;
    let mut mdat_distinct = [false; 256];

    while pos < bytes.len() {
        let (fourcc, payload, consumed) = match next_isobmff_box(&bytes[pos..]) {
            Ok(Some(t)) => t,
            Ok(None) => break,
            Err(e) => return (false, e),
        };
        pos += consumed;

        match &fourcc {
            b"ftyp" => {
                if payload.len() >= 4 {
                    has_ftyp = true;
                }
            }
            b"moov" => {
                let mut mpos = 0usize;
                while mpos < payload.len() {
                    let (sub_cc, sub_pay, sub_cons) = match next_isobmff_box(&payload[mpos..]) {
                        Ok(Some(t)) => t,
                        Ok(None) => break,
                        Err(e) => return (false, format!("moov child box error: {e}")),
                    };
                    mpos += sub_cons;
                    if &sub_cc == b"mvhd" {
                        match parse_mvhd_timescale_and_duration(sub_pay) {
                            Ok(td) => mvhd_timing = Some(td),
                            Err(e) => return (false, e),
                        }
                    } else if &sub_cc == b"trak" {
                        trak_count += 1;
                    }
                }
            }
            b"mdat" => {
                mdat_bytes += payload.len();
                for &b in payload {
                    mdat_distinct[b as usize] = true;
                }
            }
            _ => {}
        }
    }

    if !has_ftyp {
        return (false, "missing ISO-BMFF ftyp box".to_string());
    }
    let Some((timescale, duration)) = mvhd_timing else {
        return (false, "missing moov/mvhd header box".to_string());
    };
    if timescale == 0 || duration == 0 {
        return (
            false,
            format!("MP4 mvhd has zero duration (timescale={timescale}, duration={duration})"),
        );
    }
    if trak_count == 0 {
        return (false, "MP4 moov contains zero trak boxes".to_string());
    }
    if mdat_bytes == 0 {
        return (false, "MP4 missing non-empty mdat media box".to_string());
    }
    let distinct_vals = mdat_distinct.iter().filter(|&&v| v).count();
    if distinct_vals < 8 {
        return (
            false,
            format!(
                "MP4 mdat payload appears blank ({distinct_vals} distinct byte values, {} bytes)",
                distinct_byte_count(bytes)
            ),
        );
    }

    let dur_ms = (duration.saturating_mul(1000)) / u64::from(timescale);
    (
        true,
        format!(
            "valid ISO-BMFF MP4 ({} bytes, ~{dur_ms}ms, {trak_count} trak, mdat={mdat_bytes} bytes)",
            bytes.len()
        ),
    )
}

/// Validate either raw `video/mp4` bytes or a JSON response holding
/// `data[0].b64_json`.
pub fn verify_mp4_response(raw: &[u8], min_bytes: usize) -> (bool, String) {
    let trimmed = raw.trim_ascii_start();
    if trimmed.starts_with(b"{") {
        return match decode_b64_media_envelope(trimmed, "MP4") {
            Ok(decoded) => verify_mp4_bytes(&decoded, min_bytes),
            Err(e) => (false, e),
        };
    }
    verify_mp4_bytes(raw, min_bytes)
}

#[cfg(test)]
#[path = "media_probe_3d_video_tests.rs"]
mod tests;
