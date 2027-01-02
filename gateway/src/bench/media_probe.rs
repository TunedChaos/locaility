// gateway/src/bench/media_probe.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end binary media benchmark probes and pure-Rust verifiers for:
//! - `POST /v1/audio/transcriptions` (multipart WAV upload -> transcript check)
//! - `POST /v1/audio/speech` (JSON request -> RIFF/WAVE header + 16-bit PCM RMS check)
//! - `POST /v1/images/generations` (JSON request -> `b64_json` PNG signature/IHDR/IDAT/IEND check)

use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};

use crate::bench::stream::{estimate_tokens, CaseResult, CASE_TIMEOUT_S};
use crate::bench::suites::BenchCase;
use crate::bench::verify::{self, Verifier};
use crate::licensing::sidecar::b64_decode;
use crate::state::BackendClient;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MULTIPART_BOUNDARY: &str = "----LocailityBenchBoundary7f3a9c";

/// Deterministic 16 kHz mono 16-bit PCM RIFF/WAVE generator for unit tests.
#[cfg(test)]
pub fn synthesize_sine_wav_16k_mono(freq_hz: f64, duration_ms: u32, amplitude: f64) -> Vec<u8> {
    let sample_rate: u32 = 16_000;
    let num_samples = ((u64::from(sample_rate) * u64::from(duration_ms)) / 1000) as usize;
    let data_len = (num_samples * 2) as u32;
    let riff_len = 36u32.saturating_add(data_len);
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    let amp = amplitude.clamp(0.0, 1.0);
    for i in 0..num_samples {
        let t = i as f64 / f64::from(sample_rate);
        let s = (amp * 32767.0 * (2.0 * std::f64::consts::PI * freq_hz * t).sin()) as i16;
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Verify RIFF/WAVE 16-bit PCM header, sample rate, duration, and normalized RMS amplitude.
pub fn verify_wav_bytes(
    bytes: &[u8],
    min_duration_ms: u32,
    min_sample_rate: u32,
    min_rms: f64,
) -> (bool, String) {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return (false, "missing RIFF/WAVE header".to_string());
    }
    let mut pos = 12usize;
    let mut fmt_info: Option<(u16, u32, u16)> = None;
    let mut pcm_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let cid = &bytes[pos..pos + 4];
        let clen = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        let avail = bytes.len().saturating_sub(pos);
        let take = clen.min(avail);
        let cdata = &bytes[pos..pos + take];
        if cid == b"fmt " {
            if cdata.len() < 16 {
                return (false, "truncated WAV fmt chunk".to_string());
            }
            let audio_fmt = u16::from_le_bytes([cdata[0], cdata[1]]);
            let channels = u16::from_le_bytes([cdata[2], cdata[3]]);
            let sr = u32::from_le_bytes([cdata[4], cdata[5], cdata[6], cdata[7]]);
            let bps = u16::from_le_bytes([cdata[14], cdata[15]]);
            if audio_fmt != 1 {
                return (
                    false,
                    format!("unsupported WAV format {audio_fmt} (expected PCM 1)"),
                );
            }
            if !(1..=2).contains(&channels) {
                return (false, format!("invalid WAV channel count {channels}"));
            }
            if sr < min_sample_rate {
                return (
                    false,
                    format!("WAV sample_rate {sr} Hz < min {min_sample_rate} Hz"),
                );
            }
            if bps != 16 {
                return (
                    false,
                    format!("unsupported WAV bits_per_sample {bps} (expected 16)"),
                );
            }
            fmt_info = Some((channels, sr, bps));
        } else if cid == b"data" {
            pcm_slice = Some(cdata);
            break;
        }
        let step = clen.saturating_add(clen & 1);
        if pos.saturating_add(step) > bytes.len() {
            break;
        }
        pos += step;
    }

    let Some((channels, sr, _)) = fmt_info else {
        return (false, "WAV missing fmt chunk".to_string());
    };
    let Some(pcm) = pcm_slice else {
        return (false, "WAV missing data chunk".to_string());
    };
    let frame_bytes = 2 * usize::from(channels);
    let frames = pcm.len() / frame_bytes;
    if frames == 0 {
        return (false, "WAV data chunk contains 0 audio frames".to_string());
    }
    let duration_ms = (frames as f64 / f64::from(sr)) * 1000.0;
    if duration_ms + 1e-6 < f64::from(min_duration_ms) {
        return (
            false,
            format!("WAV duration {duration_ms:.1}ms < min {min_duration_ms}ms"),
        );
    }
    let mut sum_sq = 0.0f64;
    let mut sample_count = 0usize;
    for &pair in pcm.as_chunks::<2>().0 {
        let s = i16::from_le_bytes(pair);
        let norm = f64::from(s) / 32768.0;
        sum_sq += norm * norm;
        sample_count += 1;
    }
    let rms = if sample_count > 0 {
        (sum_sq / sample_count as f64).sqrt()
    } else {
        0.0
    };
    let eff_min_rms = if min_rms.is_finite() {
        min_rms.max(1e-5)
    } else {
        1e-5
    };
    if rms < eff_min_rms {
        return (
            false,
            format!("WAV audio RMS {rms:.4} < min {eff_min_rms:.4} (silent output)"),
        );
    }
    (
        true,
        format!("valid WAV ({sr} Hz, {duration_ms:.0}ms, rms={rms:.3})"),
    )
}

/// Verify raw PNG bytes: signature, `IHDR` dimensions/color metadata, non-trivial `IDAT`, and `IEND`.
pub fn verify_png_bytes(
    bytes: &[u8],
    expected_width: u32,
    expected_height: u32,
    min_bytes: usize,
) -> (bool, String) {
    if bytes.len() < min_bytes {
        return (
            false,
            format!("PNG length {} < min_bytes {min_bytes}", bytes.len()),
        );
    }
    if bytes.len() < 33 || bytes[0..8] != PNG_SIG {
        return (false, "invalid PNG 8-byte signature".to_string());
    }
    let mut pos = 8usize;
    let mut found_ihdr = false;
    let mut idat_bytes = 0usize;
    let mut idat_bitmap = [0u64; 4];
    let mut found_iend = false;

    while pos + 12 <= bytes.len() {
        let clen = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let Some(data_end) = data_start.checked_add(clen) else {
            return (false, "PNG chunk length overflow".to_string());
        };
        let Some(chunk_end) = data_end.checked_add(4) else {
            return (false, "PNG chunk CRC overflow".to_string());
        };
        if chunk_end > bytes.len() {
            return (false, "truncated PNG chunk".to_string());
        }
        let cdata = &bytes[data_start..data_end];
        if ctype == b"IHDR" {
            if clen != 13 {
                return (false, format!("invalid IHDR length {clen}"));
            }
            let w = u32::from_be_bytes([cdata[0], cdata[1], cdata[2], cdata[3]]);
            let h = u32::from_be_bytes([cdata[4], cdata[5], cdata[6], cdata[7]]);
            let depth = cdata[8];
            let color = cdata[9];
            let comp = cdata[10];
            let filt = cdata[11];
            let interlace = cdata[12];
            if w != expected_width || h != expected_height {
                return (
                    false,
                    format!(
                        "PNG dimensions {w}x{h} != expected {expected_width}x{expected_height}"
                    ),
                );
            }
            if !matches!(depth, 8 | 16)
                || !matches!(color, 0 | 2 | 3 | 4 | 6)
                || comp != 0
                || filt != 0
                || !matches!(interlace, 0 | 1)
            {
                return (
                    false,
                    "invalid PNG IHDR color/filter parameters".to_string(),
                );
            }
            found_ihdr = true;
        } else if ctype == b"IDAT" {
            idat_bytes = idat_bytes.saturating_add(clen);
            for &b in cdata {
                idat_bitmap[(b >> 6) as usize] |= 1u64 << (b & 63);
            }
        } else if ctype == b"IEND" {
            found_iend = true;
            break;
        }
        pos = chunk_end;
    }

    let distinct_bytes: u32 = idat_bitmap.iter().map(|w| w.count_ones()).sum();
    if !found_ihdr {
        return (false, "PNG missing IHDR chunk".to_string());
    }
    if idat_bytes == 0 || distinct_bytes < 4 {
        return (false, "PNG IDAT payload is empty or degenerate".to_string());
    }
    if !found_iend {
        return (false, "PNG missing IEND trailer".to_string());
    }
    (
        true,
        format!(
            "valid {expected_width}x{expected_height} PNG ({} bytes, {distinct_bytes} distinct IDAT symbols)",
            bytes.len()
        ),
    )
}

/// Verify either raw PNG bytes or an OpenAI `/v1/images/generations` JSON payload
/// (`{"data":[{"b64_json":"..."}]}`).
pub fn verify_png_response(
    raw_or_json: &[u8],
    expected_width: u32,
    expected_height: u32,
    min_bytes: usize,
) -> (bool, String) {
    if raw_or_json.starts_with(&PNG_SIG) {
        return verify_png_bytes(raw_or_json, expected_width, expected_height, min_bytes);
    }
    let val: Value = match serde_json::from_slice(raw_or_json) {
        Ok(v) => v,
        Err(e) => return (false, format!("response is not valid PNG or JSON: {e}")),
    };
    let Some(raw_b64) = val
        .get("data")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|item| item.get("b64_json"))
        .and_then(Value::as_str)
    else {
        return (false, "JSON response missing data[0].b64_json".to_string());
    };
    let stripped = raw_b64
        .trim()
        .strip_prefix("data:image/png;base64,")
        .unwrap_or(raw_b64.trim());
    let compact: String = stripped
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let decoded = match b64_decode(&compact) {
        Ok(b) => b,
        Err(e) => return (false, format!("invalid b64_json PNG payload: {e}")),
    };
    verify_png_bytes(&decoded, expected_width, expected_height, min_bytes)
}

fn build_stt_multipart_body(model: &str, prompt: &str, wav_bytes: &[u8]) -> (String, Vec<u8>) {
    let bnd = MULTIPART_BOUNDARY;
    let mut buf = Vec::with_capacity(wav_bytes.len() + 512);
    buf.extend_from_slice(format!("--{bnd}\r\n").as_bytes());
    buf.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"bench.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
    );
    buf.extend_from_slice(wav_bytes);
    buf.extend_from_slice(format!("\r\n--{bnd}\r\n").as_bytes());
    buf.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\n");
    buf.extend_from_slice(model.as_bytes());
    buf.extend_from_slice(format!("\r\n--{bnd}\r\n").as_bytes());
    buf.extend_from_slice(
        b"Content-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n",
    );
    let trimmed_prompt = prompt.trim();
    if !trimmed_prompt.is_empty() && !trimmed_prompt.eq_ignore_ascii_case("transcribe") {
        buf.extend_from_slice(format!("--{bnd}\r\n").as_bytes());
        buf.extend_from_slice(b"Content-Disposition: form-data; name=\"prompt\"\r\n\r\n");
        buf.extend_from_slice(trimmed_prompt.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    buf.extend_from_slice(format!("--{bnd}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={bnd}"), buf)
}

fn media_failed(case: &BenchCase, model: &str, start: Instant, error: String) -> CaseResult {
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    CaseResult {
        case_id: case.id.clone(),
        model: model.to_string(),
        passed: false,
        detail: error.clone(),
        ttft_ms: 0.0,
        elapsed_ms,
        completion_tokens: 0,
        tok_s: 0.0,
        error: Some(error),
    }
}

/// Execute a non-chat binary/JSON media [`BenchCase`] against `/v1/audio/transcriptions`,
/// `/v1/audio/speech`, or `/v1/images/generations`.
#[cfg(test)]
pub async fn run_media_case(
    client: &BackendClient,
    gateway_url: &str,
    model: &str,
    case: &BenchCase,
) -> CaseResult {
    run_media_case_with_headers(client, gateway_url, &[], model, case).await
}

/// Execute a non-chat binary/JSON media [`BenchCase`] forwarding optional gateway headers
/// (such as `Authorization`, `X-LOCAILITY-Task`, and `X-LOCAILITY-Node`).
pub async fn run_media_case_with_headers(
    client: &BackendClient,
    gateway_url: &str,
    headers: &[(String, String)],
    model: &str,
    case: &BenchCase,
) -> CaseResult {
    let start = Instant::now();
    let endpoint = case
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/v1/images/generations");

    let (content_type, payload) = match endpoint {
        "/v1/audio/transcriptions" | "/v1/audio/translations" => {
            let Some(raw_b64) = case
                .audio_wav_base64
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return media_failed(
                    case,
                    model,
                    start,
                    "audio_wav_base64 fixture is required for STT bench case".to_string(),
                );
            };
            let compact: String = raw_b64
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .collect();
            let wav_bytes = match b64_decode(&compact) {
                Ok(b) => b,
                Err(e) => {
                    return media_failed(
                        case,
                        model,
                        start,
                        format!("invalid audio_wav_base64 fixture: {e}"),
                    )
                }
            };
            build_stt_multipart_body(model, &case.prompt, &wav_bytes)
        }
        "/v1/audio/speech" => {
            let body = serde_json::to_vec(&json!({
                "model": model,
                "input": case.prompt,
                "voice": "alloy",
                "response_format": "wav",
            }))
            .unwrap_or_default();
            ("application/json".to_string(), body)
        }
        "/v1/images/generations" => {
            let size = case
                .image_size
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("128x128");
            let body = serde_json::to_vec(&json!({
                "model": model,
                "prompt": case.prompt,
                "size": size,
                "n": 1,
                "response_format": "b64_json",
            }))
            .unwrap_or_default();
            ("application/json".to_string(), body)
        }
        "/v1/3d/generations" => {
            let body = serde_json::to_vec(&json!({
                "model": model,
                "prompt": case.prompt,
                "format": "glb",
            }))
            .unwrap_or_default();
            ("application/json".to_string(), body)
        }
        "/v1/videos/generations" => {
            let body = serde_json::to_vec(&json!({
                "model": model,
                "prompt": case.prompt,
                "frames": 17,
                "fps": 12,
                "width": 256,
                "height": 256,
            }))
            .unwrap_or_default();
            ("application/json".to_string(), body)
        }
        other => {
            return media_failed(
                case,
                model,
                start,
                format!("unsupported media bench endpoint '{other}'"),
            )
        }
    };

    let url = format!("{}{endpoint}", gateway_url.trim_end_matches('/'));
    let mut builder = hyper::http::Request::builder()
        .method(hyper::http::Method::POST)
        .uri(&url)
        .header("content-type", content_type);
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("content-type") {
            builder = builder.header(k.as_str(), v.as_str());
        }
    }
    let req = match builder.body(Full::new(Bytes::from(payload))) {
        Ok(r) => r,
        Err(e) => return media_failed(case, model, start, format!("bad request: {e}")),
    };

    let resp =
        match tokio::time::timeout(Duration::from_secs_f64(CASE_TIMEOUT_S), client.request(req))
            .await
        {
            Err(_) => return media_failed(case, model, start, "request timed out".to_string()),
            Ok(Err(e)) => {
                return media_failed(case, model, start, format!("gateway request failed: {e}"))
            }
            Ok(Ok(r)) => r,
        };
    let status = resp.status().as_u16();
    let collected = match tokio::time::timeout(
        Duration::from_secs_f64(CASE_TIMEOUT_S),
        resp.into_body().collect(),
    )
    .await
    {
        Err(_) => return media_failed(case, model, start, "response body timed out".to_string()),
        Ok(Err(e)) => return media_failed(case, model, start, format!("body read failed: {e}")),
        Ok(Ok(c)) => c.to_bytes(),
    };
    if !(200..300).contains(&status) {
        return media_failed(
            case,
            model,
            start,
            format!("gateway returned HTTP {status}"),
        );
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let (passed, detail, units) = match (&case.verifier, endpoint) {
        (
            Verifier::WavAudio {
                min_duration_ms,
                min_sample_rate,
                min_rms,
            },
            _,
        ) => {
            let (ok, det) =
                verify_wav_bytes(&collected, *min_duration_ms, *min_sample_rate, *min_rms);
            let audio_units = ((collected.len() / 3200).max(1)) as u64;
            (ok, det, audio_units)
        }
        (
            Verifier::PngImage {
                width,
                height,
                min_bytes,
            },
            _,
        ) => {
            let (ok, det) = verify_png_response(&collected, *width, *height, *min_bytes);
            let img_units = ((u64::from(*width) * u64::from(*height)) / 256).max(1);
            (ok, det, img_units)
        }
        (Verifier::MediaGlb { min_bytes }, _) => {
            let (ok, det) =
                crate::bench::media_probe_3d_video::verify_glb_response(&collected, *min_bytes);
            let mesh_units = ((collected.len() / 64).max(1)) as u64;
            (ok, det, mesh_units)
        }
        (Verifier::MediaMp4 { min_bytes }, _) => {
            let (ok, det) =
                crate::bench::media_probe_3d_video::verify_mp4_response(&collected, *min_bytes);
            let vid_units = ((collected.len() / 128).max(1)) as u64;
            (ok, det, vid_units)
        }
        (ver, "/v1/audio/transcriptions" | "/v1/audio/translations") => {
            let transcript = serde_json::from_slice::<Value>(&collected)
                .ok()
                .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| String::from_utf8_lossy(&collected).to_string());
            let (ok, det) = verify::check(ver, &transcript);
            (ok, det, estimate_tokens(&transcript).max(1))
        }
        (ver, _) => {
            let text = String::from_utf8_lossy(&collected);
            let (ok, det) = verify::check(ver, &text);
            (ok, det, estimate_tokens(&text).max(1))
        }
    };
    let elapsed_s = elapsed_ms / 1000.0;
    let tok_s = if elapsed_s > 0.0 {
        units as f64 / elapsed_s
    } else {
        0.0
    };
    CaseResult {
        case_id: case.id.clone(),
        model: model.to_string(),
        passed,
        detail,
        ttft_ms: elapsed_ms,
        elapsed_ms,
        completion_tokens: units,
        tok_s,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::header::CONTENT_TYPE;
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::Response;
    use axum::routing::post;
    use axum::{Json, Router};
    use bytes::Bytes;
    use serde_json::json;
    use tokio::net::TcpListener;

    use super::*;
    use crate::bench::verify::Verifier;
    use crate::state::build_backend_client;

    const VALID_64X64_RED_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAT0lEQVR42u3PQQkAAAgEsAtx/eOZwwi+hcEKLNO+FgEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQGBywItD+Dx+ECPrQAAAABJRU5ErkJggg==";

    #[test]
    fn wav_verifier_checks_riff_pcm_duration_and_rejects_silence() {
        let tone = synthesize_sine_wav_16k_mono(440.0, 250, 0.5);
        let (ok, detail) = verify_wav_bytes(&tone, 200, 16_000, 0.05);
        assert!(ok, "expected valid tone WAV, got: {detail}");

        let silent = synthesize_sine_wav_16k_mono(440.0, 250, 0.0);
        let (ok_silent, detail_silent) = verify_wav_bytes(&silent, 200, 16_000, 0.01);
        assert!(!ok_silent, "silent WAV must fail: {detail_silent}");
        let (ok_zero_floor, detail_zero) = verify_wav_bytes(&silent, 200, 16_000, 0.0);
        assert!(
            !ok_zero_floor,
            "all-zero PCM WAV must fail even when min_rms is 0.0: {detail_zero}"
        );

        let (ok_short, _) = verify_wav_bytes(&tone, 500, 16_000, 0.05);
        assert!(!ok_short, "duration below threshold must fail");

        let (ok_trunc, _) = verify_wav_bytes(b"RIFF\x10\x00\x00\x00WAVE", 10, 8_000, 0.01);
        assert!(!ok_trunc, "truncated WAV header must fail");
    }

    #[test]
    fn png_verifier_validates_b64_json_ihdr_dimensions_idat_and_iend() {
        let payload = serde_json::to_vec(&json!({
            "created": 1,
            "data": [{ "b64_json": VALID_64X64_RED_PNG_B64 }]
        }))
        .unwrap();

        let (ok, detail) = verify_png_response(&payload, 64, 64, 80);
        assert!(ok, "expected valid 64x64 PNG, got: {detail}");

        let (wrong_dim, detail_dim) = verify_png_response(&payload, 128, 128, 80);
        assert!(
            !wrong_dim,
            "mismatched IHDR dimensions must fail: {detail_dim}"
        );

        let bad_b64 = serde_json::to_vec(&json!({
            "data": [{ "b64_json": "not-base64!!!" }]
        }))
        .unwrap();
        assert!(!verify_png_response(&bad_b64, 64, 64, 10).0);
    }

    #[tokio::test]
    async fn run_media_case_executes_stt_multipart_tts_wav_and_image_b64_endpoints() {
        let app = Router::new()
            .route(
                "/v1/audio/transcriptions",
                post(|body: Bytes| async move {
                    let has_riff = body.windows(4).any(|w| w == b"RIFF");
                    assert!(has_riff, "multipart upload must carry raw RIFF WAV bytes");
                    Json(json!({ "text": "System ready." }))
                }),
            )
            .route(
                "/v1/audio/speech",
                post(|| async move {
                    let wav = synthesize_sine_wav_16k_mono(440.0, 300, 0.4);
                    let mut r = Response::new(Body::from(wav));
                    *r.status_mut() = StatusCode::OK;
                    r.headers_mut()
                        .insert(CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
                    r
                }),
            )
            .route(
                "/v1/images/generations",
                post(|| async move {
                    Json(json!({
                        "created": 1,
                        "data": [{ "b64_json": VALID_64X64_RED_PNG_B64 }]
                    }))
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = format!("http://{addr}");
        let client = build_backend_client();

        let wav_bytes = synthesize_sine_wav_16k_mono(440.0, 120, 0.3);
        let wav_b64 = crate::licensing::sidecar::encode_raw_b64_for_test(&wav_bytes);
        let stt_case = BenchCase {
            id: "stt-1".into(),
            prompt: "transcribe".into(),
            verifier: Verifier::ContainsAll {
                contains: vec!["system".into(), "ready".into()],
                not_contains: vec![],
                case_sensitive: false,
                max_words: None,
            },
            tier: None,
            image_data_url: None,
            endpoint: Some("/v1/audio/transcriptions".into()),
            audio_wav_base64: Some(wav_b64),
            image_size: None,
        };
        let stt_res = run_media_case(&client, &base, "whisper-turbo", &stt_case).await;
        assert!(stt_res.passed, "stt failed: {:?}", stt_res);
        assert!(stt_res.completion_tokens > 0);

        let tts_case = BenchCase {
            id: "tts-1".into(),
            prompt: "System ready.".into(),
            verifier: Verifier::WavAudio {
                min_duration_ms: 200,
                min_sample_rate: 16_000,
                min_rms: 0.05,
            },
            tier: None,
            image_data_url: None,
            endpoint: Some("/v1/audio/speech".into()),
            audio_wav_base64: None,
            image_size: None,
        };
        let tts_res = run_media_case(&client, &base, "piper-lessac", &tts_case).await;
        assert!(tts_res.passed, "tts failed: {:?}", tts_res);
        assert!(tts_res.completion_tokens > 0);

        let img_case = BenchCase {
            id: "img-1".into(),
            prompt: "solid red square".into(),
            verifier: Verifier::PngImage {
                width: 64,
                height: 64,
                min_bytes: 80,
            },
            tier: None,
            image_data_url: None,
            endpoint: Some("/v1/images/generations".into()),
            audio_wav_base64: None,
            image_size: Some("64x64".into()),
        };
        let img_res = run_media_case(&client, &base, "sd15-q4", &img_case).await;
        assert!(img_res.passed, "img failed: {:?}", img_res);
        assert!(img_res.completion_tokens > 0);

        srv.abort();
    }
}
