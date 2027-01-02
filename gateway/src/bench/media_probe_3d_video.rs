// gateway/src/bench/media_probe_3d_video.rs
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
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, RwLock};

    use axum::body::Body;
    use axum::http::header::CONTENT_TYPE;
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::Response;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::json;
    use tokio::net::TcpListener;

    use super::*;
    use crate::bench::calibrate;
    use crate::bench::stream::run_case_with_headers;
    use crate::bench::suites::load_suites;
    use crate::config::{Config, ModelSpec, SlotConfig};
    use crate::kit::test_env::unique_temp_dir;
    use crate::licensing::sidecar::b64_encode;
    use crate::scorecard::fingerprint::local_hardware_fingerprint;
    use crate::scorecard::store::open_readonly;
    use crate::scorecard::ScorecardKey;
    use crate::selector::Tier;
    use crate::state::{build_backend_client, AppState};

    fn build_glb_from_parts(json_val: &serde_json::Value, bin_chunk: Option<&[u8]>) -> Vec<u8> {
        let mut json_bytes = serde_json::to_vec(json_val).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(0x20);
        }
        let mut bin_padded: Option<Vec<u8>> = bin_chunk.map(|b| {
            let mut v = b.to_vec();
            while v.len() % 4 != 0 {
                v.push(0);
            }
            v
        });
        let total_len = 12 + 8 + json_bytes.len() + bin_padded.as_ref().map_or(0, |b| 8 + b.len());
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total_len as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        out.extend_from_slice(&json_bytes);
        if let Some(bin) = bin_padded.take() {
            out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
            out.extend_from_slice(&0x004E4942u32.to_le_bytes());
            out.extend_from_slice(&bin);
        }
        out
    }

    pub(super) fn synthesize_valid_glb_triangle() -> Vec<u8> {
        let verts: [f32; 9] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.25, 0.0, 1.5, -0.5];
        let mut bin = Vec::with_capacity(36);
        for v in verts {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        let gltf = json!({
            "asset": {"version": "2.0", "generator": "locaility-test"},
            "buffers": [{"byteLength": bin.len()}],
            "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": bin.len()}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}],
            "meshes": [{"name": "Tri", "primitives": [{"attributes": {"POSITION": 0}}]}]
        });
        build_glb_from_parts(&gltf, Some(&bin))
    }

    fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    fn mp4_box_64(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (16 + payload.len()) as u64;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn build_mvhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
        let mut p = Vec::with_capacity(100);
        p.extend_from_slice(&[0, 0, 0, 0]);
        p.extend_from_slice(&0u32.to_be_bytes());
        p.extend_from_slice(&0u32.to_be_bytes());
        p.extend_from_slice(&timescale.to_be_bytes());
        p.extend_from_slice(&duration.to_be_bytes());
        p.resize(100, 0);
        mp4_box(b"mvhd", &p)
    }

    pub(super) fn synthesize_valid_mp4_clip(
        timescale: u32,
        duration: u32,
        include_trak: bool,
        mdat_payload: Option<&[u8]>,
        use_64bit_mdat: bool,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&mp4_box(b"ftyp", b"isom\x00\x00\x02\x00isomiso2mp41"));
        let mut moov_payload = build_mvhd_v0(timescale, duration);
        if include_trak {
            moov_payload.extend_from_slice(&mp4_box(b"trak", &[0u8; 24]));
        }
        out.extend_from_slice(&mp4_box(b"moov", &moov_payload));
        if let Some(mdat) = mdat_payload {
            if use_64bit_mdat {
                out.extend_from_slice(&mp4_box_64(b"mdat", mdat));
            } else {
                out.extend_from_slice(&mp4_box(b"mdat", mdat));
            }
        }
        out
    }

    #[test]
    fn verify_glb_bytes_accepts_valid_gltf2_and_rejects_bad_magic_truncated_empty_meshes_and_zero_bin(
    ) {
        let valid = synthesize_valid_glb_triangle();
        let (ok, det) = verify_glb_bytes(&valid, 64);
        assert!(ok, "valid GLB must pass: {det}");

        let wrapped = serde_json::to_vec(&json!({
            "created": 1700000000,
            "data": [{"b64_json": b64_encode(&valid), "format": "glb"}]
        }))
        .unwrap();
        let (ok_wrap, det_wrap) = verify_glb_response(&wrapped, 64);
        assert!(ok_wrap, "b64_json GLB response must pass: {det_wrap}");

        let mut bad_magic = valid.clone();
        bad_magic[0..4].copy_from_slice(b"NOTG");
        assert!(!verify_glb_bytes(&bad_magic, 16).0);

        assert!(!verify_glb_bytes(&valid[..valid.len() - 6], 16).0);

        let empty_meshes = build_glb_from_parts(
            &json!({
                "asset": {"version": "2.0"},
                "accessors": [{"count": 3}],
                "meshes": []
            }),
            Some(&[1, 2, 3, 4, 5, 6, 7, 8]),
        );
        assert!(!verify_glb_bytes(&empty_meshes, 16).0);

        let zero_acc = build_glb_from_parts(
            &json!({
                "asset": {"version": "2.0"},
                "accessors": [{"count": 0}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]
            }),
            Some(&[1, 2, 3, 4, 5, 6, 7, 8]),
        );
        assert!(!verify_glb_bytes(&zero_acc, 16).0);

        let zero_bin = build_glb_from_parts(
            &json!({
                "asset": {"version": "2.0"},
                "accessors": [{"count": 3}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]
            }),
            Some(&[0u8; 48]),
        );
        assert!(!verify_glb_bytes(&zero_bin, 16).0);
    }

    #[test]
    fn verify_mp4_bytes_accepts_32bit_and_64bit_isobmff_and_rejects_zero_duration_missing_trak_or_empty_mdat(
    ) {
        let nontrivial_mdat: Vec<u8> = (0u8..128u8).map(|i| i.wrapping_mul(17)).collect();
        let valid32 = synthesize_valid_mp4_clip(1000, 2000, true, Some(&nontrivial_mdat), false);
        let (ok32, det32) = verify_mp4_bytes(&valid32, 64);
        assert!(ok32, "valid 32-bit MP4 must pass: {det32}");

        let valid64 = synthesize_valid_mp4_clip(1000, 2000, true, Some(&nontrivial_mdat), true);
        let (ok64, det64) = verify_mp4_bytes(&valid64, 64);
        assert!(ok64, "valid 64-bit largesize MP4 must pass: {det64}");

        let wrapped = serde_json::to_vec(&json!({
            "created": 1700000000,
            "data": [{"b64_json": b64_encode(&valid32), "format": "mp4"}]
        }))
        .unwrap();
        let (ok_wrap, det_wrap) = verify_mp4_response(&wrapped, 64);
        assert!(ok_wrap, "b64_json MP4 response must pass: {det_wrap}");

        let zero_dur = synthesize_valid_mp4_clip(1000, 0, true, Some(&nontrivial_mdat), false);
        assert!(!verify_mp4_bytes(&zero_dur, 32).0);

        let no_trak = synthesize_valid_mp4_clip(1000, 1500, false, Some(&nontrivial_mdat), false);
        assert!(!verify_mp4_bytes(&no_trak, 32).0);

        let no_mdat = synthesize_valid_mp4_clip(1000, 1500, true, None, false);
        assert!(!verify_mp4_bytes(&no_mdat, 32).0);

        let zero_mdat = synthesize_valid_mp4_clip(1000, 1500, true, Some(&[0u8; 64]), false);
        assert!(!verify_mp4_bytes(&zero_mdat, 32).0);
    }

    #[tokio::test]
    async fn calibrate_3d_gen_and_video_gen_probe_gateway_endpoints_end_to_end_and_populate_facet_scorecards(
    ) {
        let glb = synthesize_valid_glb_triangle();
        let mdat: Vec<u8> = (0u8..160u8)
            .map(|i| i.wrapping_mul(31).wrapping_add(7))
            .collect();
        let mp4 = synthesize_valid_mp4_clip(1000, 1200, true, Some(&mdat), false);

        let mock_backend = Router::new()
            .route(
                "/v1/3d/generations",
                post({
                    let glb = glb.clone();
                    move || {
                        let glb = glb.clone();
                        async move {
                            let mut resp = Response::new(Body::from(glb));
                            *resp.status_mut() = StatusCode::OK;
                            resp.headers_mut().insert(
                                CONTENT_TYPE,
                                HeaderValue::from_static("model/gltf-binary"),
                            );
                            resp
                        }
                    }
                }),
            )
            .route(
                "/v1/videos/generations",
                post({
                    let mp4_b64 = b64_encode(&mp4);
                    move || {
                        let mp4_b64 = mp4_b64.clone();
                        async move {
                            Json(json!({
                                "created": 1700000000,
                                "data": [{"b64_json": mp4_b64, "format": "mp4"}]
                            }))
                        }
                    }
                }),
            );
        let bl = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_url = format!("http://{}", bl.local_addr().unwrap());
        let bsrv = tokio::spawn(async move {
            let _ = axum::serve(bl, mock_backend).await;
        });

        let dir = unique_temp_dir("locaility-3d-video-probe");
        let mut models = BTreeMap::new();
        models.insert(
            "trellis-image-large".to_string(),
            ModelSpec {
                runtime: Some("tool_venv".to_string()),
                url: Some(backend_url.clone()),
                memory_gib: 8.0,
                modalities: vec!["mesh_3d_out".to_string()],
                facets: vec!["spatial-3d/mesh/generation".to_string()],
                ..ModelSpec::default()
            },
        );
        models.insert(
            "wan2.2-ti2v-5b".to_string(),
            ModelSpec {
                runtime: Some("tool_venv".to_string()),
                url: Some(backend_url),
                memory_gib: 12.0,
                modalities: vec!["video_out".to_string()],
                facets: vec!["video/generative/clip".to_string()],
                ..ModelSpec::default()
            },
        );
        let cfg = Config {
            runtime: "static".to_string(),
            slots: vec![SlotConfig {
                name: "gpu0".to_string(),
                memory_gib: 24.0,
                ..SlotConfig::default()
            }],
            models,
            ..Config::default()
        };
        let cfg_arc = Arc::new(RwLock::new(cfg.clone()));
        let sched = crate::scheduler::Scheduler::new(
            Arc::clone(&cfg_arc),
            crate::controller::Controller::Static,
        );
        let usage = Arc::new(crate::usage::UsageDb::new(&dir).unwrap());
        let holds = crate::task_holds::TaskHolds::new(&dir.join("holds.db"), 3600, 60, 120, 300, 5)
            .unwrap();
        let state = AppState::new(
            cfg_arc,
            sched,
            crate::controller::Controller::Static,
            usage,
            holds,
            None,
        );
        let app = crate::router(state);
        let gl = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_url = format!("http://{}", gl.local_addr().unwrap());
        let gsrv = tokio::spawn(async move {
            let _ = axum::serve(gl, app).await;
        });

        let suites = load_suites(&dir, None).expect("embedded bench suites load");
        let client = build_backend_client();
        let hw_fp = local_hardware_fingerprint(&cfg, &[]);

        for (role, model, tier, expected_facet) in [
            (
                "3d-gen",
                "trellis-image-large",
                Tier::Medium,
                "spatial-3d/mesh/generation",
            ),
            (
                "video-gen",
                "wan2.2-ti2v-5b",
                Tier::Large,
                "video/generative/clip",
            ),
        ] {
            let cases = suites
                .cases_for(role)
                .unwrap_or_else(|e| panic!("missing suite role {role}: {e}"));
            let mut results = Vec::new();
            for case in cases {
                let res = run_case_with_headers(&client, &gw_url, &[], model, case).await;
                assert!(
                    res.passed,
                    "role {role} case {} failed: {} ({:?})",
                    case.id, res.detail, res.error
                );
                results.push(res);
            }
            calibrate::record_bench_cases_with_role(
                &dir,
                &cfg,
                &ScorecardKey::new("local", &hw_fp, model, tier),
                Some(role),
                &results,
                None,
            );
            let conn = open_readonly(&dir).unwrap().unwrap();
            let cnt: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM facet_scorecards WHERE model_id = ?1 AND facet = ?2 AND total_runs > 0",
                    rusqlite::params![model, expected_facet],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            assert!(
                cnt >= 1,
                "expected facet_scorecards row for ({model}, {expected_facet})"
            );
        }

        gsrv.abort();
        bsrv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
