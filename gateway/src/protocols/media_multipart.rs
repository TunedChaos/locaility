// gateway/src/protocols/media_multipart.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Streaming/zero-copy helpers for multipart/form-data media uploads:
//! boundary parsing, lightweight model/prompt header extraction without touching
//! binary payload bytes, and byte-level model field rewriting.

use bytes::{Bytes, BytesMut};

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MultipartAudioFields {
    pub model: Option<String>,
    pub prompt: Option<String>,
}

/// Extract the `boundary=...` parameter from a `multipart/form-data` `Content-Type`.
pub(crate) fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for seg in content_type.split(';').skip(1) {
        let trimmed = seg.trim();
        let (k, v) = trimmed.split_once('=')?;
        if k.trim().eq_ignore_ascii_case("boundary") {
            let unquoted = v.trim().trim_matches('"').trim();
            if !unquoted.is_empty() && unquoted.len() <= 200 {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_part_field_name(headers_bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(headers_bytes).ok()?;
    for line in text.lines() {
        let (name, rest) = line.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("content-disposition") {
            continue;
        }
        for param in rest.split(';').skip(1) {
            if let Some((pk, pv)) = param.trim().split_once('=') {
                if pk.trim().eq_ignore_ascii_case("name") {
                    return Some(pv.trim().trim_matches('"').to_string());
                }
            }
        }
    }
    None
}

/// Scan `multipart/form-data` parts as raw bytes to read optional `model` and
/// `prompt` text fields without touching binary `file` upload bytes.
pub(crate) fn inspect_multipart_fields(body: &[u8], boundary: &[u8]) -> MultipartAudioFields {
    let mut delim = Vec::with_capacity(boundary.len() + 2);
    delim.extend_from_slice(b"--");
    delim.extend_from_slice(boundary);
    let mut out = MultipartAudioFields::default();

    let mut pos = match find_subslice(body, &delim) {
        Some(i) => i + delim.len(),
        None => return out,
    };
    while pos < body.len() {
        if body[pos..].starts_with(b"--") {
            break;
        }
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        } else if body[pos..].starts_with(b"\n") {
            pos += 1;
        }
        let next_rel = find_subslice(&body[pos..], &delim);
        let part_end = next_rel.map_or(body.len(), |r| pos + r);
        let part = &body[pos..part_end];

        let (hdr_len, sep_len) = if let Some(h) = find_subslice(part, b"\r\n\r\n") {
            (h, 4)
        } else if let Some(h) = find_subslice(part, b"\n\n") {
            (h, 2)
        } else {
            break;
        };
        if let Some(field_name) = parse_part_field_name(&part[..hdr_len]) {
            let mut val_bytes = &part[hdr_len + sep_len..];
            if let Some(stripped) = val_bytes.strip_suffix(b"\r\n") {
                val_bytes = stripped;
            } else if let Some(stripped) = val_bytes.strip_suffix(b"\n") {
                val_bytes = stripped;
            }
            if field_name == "model" && val_bytes.len() <= 256 {
                if let Ok(s) = std::str::from_utf8(val_bytes) {
                    out.model = Some(s.trim().to_string());
                }
            } else if field_name == "prompt" && val_bytes.len() <= 4096 {
                if let Ok(s) = std::str::from_utf8(val_bytes) {
                    out.prompt = Some(s.trim().to_string());
                }
            }
        }
        match next_rel {
            Some(r) => pos = pos + r + delim.len(),
            None => break,
        }
    }
    out
}

/// Replace (or insert) the `name="model"` form part in a `multipart/form-data`
/// payload while preserving binary file upload bytes bit-for-bit.
pub(crate) fn rewrite_multipart_model_field(
    body: &Bytes,
    boundary: &[u8],
    new_model: &str,
) -> Bytes {
    let mut delim = Vec::with_capacity(boundary.len() + 2);
    delim.extend_from_slice(b"--");
    delim.extend_from_slice(boundary);

    let Some(first_idx) = find_subslice(body, &delim) else {
        return body.clone();
    };
    let mut buf = BytesMut::with_capacity(body.len() + new_model.len() + 96);
    buf.extend_from_slice(&body[..first_idx]);

    let mut pos = first_idx + delim.len();
    let mut replaced = false;

    while pos <= body.len() {
        if body[pos..].starts_with(b"--") {
            if !replaced {
                buf.extend_from_slice(&delim);
                buf.extend_from_slice(
                    b"\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n",
                );
                buf.extend_from_slice(new_model.as_bytes());
                buf.extend_from_slice(b"\r\n");
            }
            buf.extend_from_slice(&delim);
            buf.extend_from_slice(&body[pos..]);
            return buf.freeze();
        }
        let line_break: &[u8] = if body[pos..].starts_with(b"\r\n") {
            pos += 2;
            b"\r\n"
        } else if body[pos..].starts_with(b"\n") {
            pos += 1;
            b"\n"
        } else {
            b"\r\n"
        };
        let Some(next_rel) = find_subslice(&body[pos..], &delim) else {
            buf.extend_from_slice(&delim);
            buf.extend_from_slice(line_break);
            buf.extend_from_slice(&body[pos..]);
            return buf.freeze();
        };
        let part = &body[pos..pos + next_rel];
        let hdr_opt = find_subslice(part, b"\r\n\r\n")
            .map(|h| (h, 4))
            .or_else(|| find_subslice(part, b"\n\n").map(|h| (h, 2)));
        let is_model_part = hdr_opt
            .and_then(|(h, _)| parse_part_field_name(&part[..h]))
            .is_some_and(|n| n == "model");

        buf.extend_from_slice(&delim);
        buf.extend_from_slice(line_break);
        if is_model_part {
            let (h, sep) = hdr_opt.unwrap_or((0, 0));
            buf.extend_from_slice(&part[..h + sep]);
            buf.extend_from_slice(new_model.as_bytes());
            buf.extend_from_slice(line_break);
            replaced = true;
        } else {
            buf.extend_from_slice(part);
        }
        pos = pos + next_rel + delim.len();
    }
    buf.freeze()
}
