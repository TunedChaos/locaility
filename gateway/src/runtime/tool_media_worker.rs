// gateway/src/runtime/tool_media_worker.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Warm JSONL child worker, atomic `0700` CSPRNG RAII scratch directory,
//! multipart image extraction, and shell-free template argv tokenizer for
//! `__tool-media-serve`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Inline Python JSONL worker passed via `python -u -c` (zero `.py` files in repo).
/// Duplicates `fd 1` to an isolated `proto_out` control pipe and redirects `fd 1` /
/// `sys.stdout` to `sys.stderr` so library progress prints never corrupt JSONL framing.
/// Fails closed on missing or broken neural pipelines unless `LOCAILITY_MEDIA_SYNTH_FALLBACK=1`.
pub(super) const INLINE_PY_MEDIA_WORKER: &str = r#"
import json, math, os, sys, traceback
proto_out = os.fdopen(os.dup(1), "w", buffering=1)
os.dup2(2, 1)
sys.stdout = sys.stderr

cap = sys.argv[1] if len(sys.argv) > 1 else "3d"
model_dir = sys.argv[2] if len(sys.argv) > 2 else ""
ALLOW_SYNTH = os.environ.get("LOCAILITY_MEDIA_SYNTH_FALLBACK") == "1"
STATE = {"engine": None, "pipe": None, "dev": None}

def detect_dev():
    try:
        import torch
        if torch.cuda.is_available():
            return "cuda"
        if hasattr(torch.backends, "mps") and torch.backends.mps.is_available():
            return "mps"
    except Exception:
        pass
    return "cpu"

def synth_3d_trimesh(prompt, input_img, out_path, dev):
    import torch, trimesh
    import numpy as np
    seed = sum((i + 1) * ord(c) for i, c in enumerate(prompt or "mesh")) % 10007
    g = torch.Generator(device="cpu").manual_seed(seed)
    mesh = trimesh.creation.icosphere(subdivisions=2, radius=1.0) if "sphere" in (prompt or "").lower() else trimesh.creation.box(extents=(1.2, 1.0, 1.2)).subdivide()
    v = torch.tensor(mesh.vertices, dtype=torch.float32, device=dev)
    v = v + 0.04 * torch.sin(v[:, 0:1] * 3.0 + float(seed % 17))
    rgb_base = torch.rand((1, 3), generator=g).to(dev) * 140.0 + 90.0
    cols = torch.clamp(rgb_base.expand(v.shape[0], 3), 0.0, 255.0).to(torch.uint8)
    alpha = torch.full((cols.shape[0], 1), 255, dtype=torch.uint8, device=dev)
    rgba = torch.cat([cols, alpha], dim=1).cpu().numpy()
    out_mesh = trimesh.Trimesh(vertices=v.cpu().numpy(), faces=mesh.faces, vertex_colors=rgba, process=False)
    fmt = "obj" if out_path.lower().endswith(".obj") else ("ply" if out_path.lower().endswith(".ply") else "glb")
    out_mesh.export(out_path, file_type=fmt)

def run_3d(req):
    dev = STATE["dev"] or detect_dev()
    STATE["dev"] = dev
    out_path = req["output_path"]
    prompt = req.get("prompt") or "3d asset"
    input_img = req.get("input_image") or ""
    if STATE["engine"] is None:
        pjson = os.path.join(model_dir, "pipeline.json")
        mjson = os.path.join(model_dir, "model_index.json")
        if os.path.isfile(pjson):
            try:
                from trellis.pipelines import TrellisImageTo3DPipeline
                pipe = TrellisImageTo3DPipeline.from_pretrained(model_dir)
                pipe.to(dev)
                STATE["pipe"] = pipe
                STATE["engine"] = "trellis"
            except Exception as exc:
                traceback.print_exc(file=sys.stderr)
                if not ALLOW_SYNTH:
                    raise RuntimeError(f"failed to load TRELLIS 3D pipeline from {model_dir}: {exc}") from exc
                STATE["engine"] = "synthetic_pytorch_trimesh"
        elif os.path.isfile(mjson):
            try:
                import torch
                from diffusers import DiffusionPipeline
                dt = torch.float16 if dev == "cuda" else torch.float32
                pipe = DiffusionPipeline.from_pretrained(model_dir, torch_dtype=dt)
                pipe.to(dev)
                STATE["pipe"] = pipe
                STATE["engine"] = "diffusers_3d"
            except Exception as exc:
                traceback.print_exc(file=sys.stderr)
                if not ALLOW_SYNTH:
                    raise RuntimeError(f"failed to load Diffusers 3D pipeline from {model_dir}: {exc}") from exc
                STATE["engine"] = "synthetic_pytorch_trimesh"
        elif ALLOW_SYNTH:
            STATE["engine"] = "synthetic_pytorch_trimesh"
        else:
            raise RuntimeError(f"incomplete 3D model snapshot in {model_dir}: missing pipeline.json or model_index.json")
    if STATE["engine"] == "trellis":
        from PIL import Image, ImageDraw
        if input_img and os.path.isfile(input_img):
            img = Image.open(input_img).convert("RGBA")
        else:
            img = Image.new("RGBA", (512, 512), (0, 0, 0, 0))
            ImageDraw.Draw(img).rounded_rectangle((112, 112, 400, 400), radius=36, fill=(180, 200, 230, 255))
        outputs = STATE["pipe"].run(img, seed=42)
        try:
            from trellis.utils import postprocessing_utils
            glb = postprocessing_utils.to_glb(outputs["gaussian"][0], outputs["mesh"][0], simplify=0.95, texture_size=512)
            glb.export(out_path)
        except Exception:
            import trimesh
            m0 = outputs["mesh"][0]
            trimesh.Trimesh(vertices=m0.vertices.detach().cpu().numpy(), faces=m0.faces.detach().cpu().numpy()).export(out_path, file_type="glb")
        return "trellis"
    if STATE["engine"] == "diffusers_3d":
        from diffusers.utils import export_to_ply
        import trimesh
        ply_tmp = out_path + ".tmp.ply"
        images = STATE["pipe"](prompt, guidance_scale=15.0, num_inference_steps=32, frame_size=128, output_type="mesh").images
        export_to_ply(images[0], ply_tmp)
        trimesh.load(ply_tmp).export(out_path)
        return "diffusers_3d"
    synth_3d_trimesh(prompt, input_img, out_path, dev)
    return "synthetic_pytorch_trimesh"

def synth_video_pytorch(prompt, input_img, out_path, n_frames, fps, dev):
    import torch, imageio
    seed = sum((i + 1) * ord(c) for i, c in enumerate(prompt or "video")) % 9973
    h, w = 256, 256
    yy = torch.linspace(-1.0, 1.0, h, device=dev).view(h, 1, 1)
    xx = torch.linspace(-1.0, 1.0, w, device=dev).view(1, w, 1)
    writer = imageio.get_writer(out_path, fps=fps, format="FFMPEG")
    try:
        for idx in range(n_frames):
            t = float(idx) / max(float(n_frames - 1), 1.0)
            cx = 0.45 * math.cos(2.0 * math.pi * t + float(seed % 11))
            cy = 0.45 * math.sin(2.0 * math.pi * t + float(seed % 7))
            dist2 = (xx - cx) ** 2 + (yy - cy) ** 2
            rgb = torch.cat([50.0 + 180.0 * torch.exp(-dist2 * 6.0), 70.0 + 150.0 * torch.exp(-dist2 * 3.5), 110.0 + 130.0 * (1.0 - dist2 * 0.35)], dim=2)
            writer.append_data(torch.clamp(rgb, 0.0, 255.0).to(torch.uint8).cpu().numpy())
    finally:
        writer.close()

def run_video(req):
    dev = STATE["dev"] or detect_dev()
    STATE["dev"] = dev
    out_path = req["output_path"]
    prompt = req.get("prompt") or "cinematic motion clip"
    input_img = req.get("input_image") or ""
    n_frames = max(8, min(int(req.get("frames") or 25), 81))
    fps = max(4, min(int(req.get("fps") or 16), 60))
    if STATE["engine"] is None:
        mjson = os.path.join(model_dir, "model_index.json")
        if os.path.isfile(mjson):
            try:
                import torch
                from diffusers import DiffusionPipeline
                dt = torch.bfloat16 if dev == "cuda" else torch.float32
                pipe = DiffusionPipeline.from_pretrained(model_dir, torch_dtype=dt)
                pipe.to(dev)
                STATE["pipe"] = pipe
                STATE["engine"] = "diffusers"
            except Exception as exc:
                traceback.print_exc(file=sys.stderr)
                if not ALLOW_SYNTH:
                    raise RuntimeError(f"failed to load Diffusers video pipeline from {model_dir}: {exc}") from exc
                STATE["engine"] = "synthetic_pytorch_imageio"
        elif ALLOW_SYNTH:
            STATE["engine"] = "synthetic_pytorch_imageio"
        else:
            raise RuntimeError(f"incomplete video model snapshot in {model_dir}: missing model_index.json (full Diffusers pipeline required)")
    if STATE["engine"] == "diffusers":
        from diffusers.utils import export_to_video
        res = STATE["pipe"](prompt=prompt, num_frames=n_frames, num_inference_steps=16)
        export_to_video(res.frames[0], out_path, fps=fps)
        return "diffusers"
    synth_video_pytorch(prompt, input_img, out_path, n_frames, fps, dev)
    return "synthetic_pytorch_imageio"

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    try:
        req = json.loads(raw)
        eng = run_3d(req) if req.get("capability", cap) == "3d" else run_video(req)
        proto_out.write(json.dumps({"ok": True, "output_path": req["output_path"], "engine": eng, "device": STATE["dev"], "pid": os.getpid()}) + "\n")
        proto_out.flush()
    except Exception as exc:
        proto_out.write(json.dumps({"ok": False, "error": str(exc), "pid": os.getpid()}) + "\n")
        proto_out.flush()
"#;

/// Create a per-request scratch directory atomically with `0700` permissions
/// and 128 bits of CSPRNG hex entropy, rejecting pre-existing dirs or symlinks.
pub(crate) fn create_atomic_0700_scratch_dir(prefix: &str) -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..16 {
        let nonce = crate::node_transport::generate_nonce();
        let candidate = base.join(format!("locaility-{prefix}-{pid}-{nonce}"));
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut b = fs::DirBuilder::new();
            b.mode(0o700);
            b
        };
        #[cfg(not(unix))]
        let builder = fs::DirBuilder::new();
        match builder.create(&candidate) {
            Ok(()) => {
                let meta = fs::symlink_metadata(&candidate).map_err(|e| {
                    let _ = fs::remove_dir_all(&candidate);
                    format!("stat scratch dir {}: {e}", candidate.display())
                })?;
                if !meta.is_dir() || meta.file_type().is_symlink() {
                    let _ = fs::remove_dir(&candidate);
                    return Err("scratch path is not a regular directory".to_string());
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = meta.permissions().mode() & 0o777;
                    if mode != 0o700 {
                        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o700))
                            .map_err(|e| {
                                let _ = fs::remove_dir_all(&candidate);
                                format!("chmod 0700 scratch dir {}: {e}", candidate.display())
                            })?;
                    }
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!("create scratch dir {}: {e}", candidate.display()));
            }
        }
    }
    Err("exhausted retries creating unique 0700 scratch directory".to_string())
}

/// RAII `0700` per-request temporary directory removed automatically on drop.
pub(super) struct ScratchMediaDir {
    path: PathBuf,
}

impl ScratchMediaDir {
    pub(super) fn new(prefix: &str) -> Result<Self, String> {
        Ok(Self {
            path: create_atomic_0700_scratch_dir(prefix)?,
        })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchMediaDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(super) struct WarmMediaWorker {
    child: Child,
    pid: u32,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
}

impl WarmMediaWorker {
    pub(super) fn spawn(
        venv_dir: &Path,
        capability: &str,
        model_dir: &Path,
    ) -> Result<Self, String> {
        let py = crate::finder::tool_recipe::venv_python_path(venv_dir);
        if !py.is_file() {
            return Err(format!(
                "tool virtualenv python not found at {}",
                py.display()
            ));
        }
        let mut cmd = Command::new(&py);
        cmd.args([
            "-u",
            "-c",
            INLINE_PY_MEDIA_WORKER,
            capability,
            &model_dir.to_string_lossy(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn tool media worker {}: {e}", py.display()))?;
        let pid = child.id().unwrap_or(0);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "missing worker stdin".to_string())?;
        let out = child
            .stdout
            .take()
            .ok_or_else(|| "missing worker stdout".to_string())?;
        Ok(Self {
            child,
            pid,
            stdin,
            stdout: BufReader::new(out).lines(),
        })
    }

    pub(super) fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub(super) async fn execute(
        &mut self,
        req: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
        line.push('\n');
        let raw_reply = tokio::time::timeout(timeout, async {
            self.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("write to media worker failed: {e}"))?;
            self.stdin
                .flush()
                .await
                .map_err(|e| format!("flush media worker failed: {e}"))?;
            loop {
                let next = self
                    .stdout
                    .next_line()
                    .await
                    .map_err(|e| format!("read media worker failed: {e}"))?
                    .ok_or_else(|| "tool media worker exited unexpectedly".to_string())?;
                let trimmed = next.trim();
                if trimmed.starts_with('{') {
                    return Ok::<String, String>(trimmed.to_string());
                }
            }
        })
        .await
        .map_err(|_| format!("tool media worker timed out after {}s", timeout.as_secs()))??;

        let mut parsed: Value = serde_json::from_str(&raw_reply)
            .map_err(|e| format!("malformed worker JSON reply '{raw_reply}': {e}"))?;
        if parsed.get("pid").is_none() {
            parsed["pid"] = json!(self.pid);
        }
        if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = parsed
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("tool media generation failed");
            return Err(err.to_string());
        }
        Ok(parsed)
    }
}

#[derive(Debug, Default)]
pub(super) struct ParsedMediaInput {
    pub prompt: String,
    pub format: Option<String>,
    pub response_format: Option<String>,
    pub frames: Option<u32>,
    pub fps: Option<u32>,
    pub image_bytes: Option<Vec<u8>>,
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_part_name(headers_bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(headers_bytes).ok()?;
    for line in text.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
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

pub(super) fn parse_multipart_media_input(body: &[u8], boundary: &str) -> ParsedMediaInput {
    let mut delim = Vec::with_capacity(boundary.len() + 2);
    delim.extend_from_slice(b"--");
    delim.extend_from_slice(boundary.as_bytes());
    let mut out = ParsedMediaInput::default();

    let mut cursor = match find_subslice(body, &delim) {
        Some(pos) => pos + delim.len(),
        None => return out,
    };

    while cursor < body.len() {
        if body[cursor..].starts_with(b"--") {
            break;
        }
        if body[cursor..].starts_with(b"\r\n") {
            cursor += 2;
        } else if body[cursor..].starts_with(b"\n") {
            cursor += 1;
        }
        let rest = &body[cursor..];
        let (hdr_end, sep_len) = if let Some(p) = find_subslice(rest, b"\r\n\r\n") {
            (p, 4)
        } else if let Some(p) = find_subslice(rest, b"\n\n") {
            (p, 2)
        } else {
            break;
        };
        let hdr_bytes = &rest[..hdr_end];
        let content_start = cursor + hdr_end + sep_len;
        let after_headers = &body[content_start..];
        let part_end_rel = find_subslice(after_headers, &delim).unwrap_or(after_headers.len());
        let mut part_data = &after_headers[..part_end_rel];
        if part_data.ends_with(b"\r\n") {
            part_data = &part_data[..part_data.len() - 2];
        } else if part_data.ends_with(b"\n") {
            part_data = &part_data[..part_data.len() - 1];
        }

        if let Some(field_name) = parse_part_name(hdr_bytes) {
            match field_name.as_str() {
                "image" | "file" | "input_image" => {
                    if !part_data.is_empty() {
                        out.image_bytes = Some(part_data.to_vec());
                    }
                }
                "prompt" => {
                    out.prompt = String::from_utf8_lossy(part_data).trim().to_string();
                }
                "format" => {
                    let v = String::from_utf8_lossy(part_data)
                        .trim()
                        .to_ascii_lowercase();
                    if !v.is_empty() {
                        out.format = Some(v);
                    }
                }
                "response_format" => {
                    let v = String::from_utf8_lossy(part_data)
                        .trim()
                        .to_ascii_lowercase();
                    if !v.is_empty() {
                        out.response_format = Some(v);
                    }
                }
                "frames" => {
                    out.frames = String::from_utf8_lossy(part_data).trim().parse().ok();
                }
                "fps" => {
                    out.fps = String::from_utf8_lossy(part_data).trim().parse().ok();
                }
                _ => {}
            }
        }
        cursor = content_start + part_end_rel + delim.len();
    }
    out
}

pub(super) fn detect_safe_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "png"
    }
}

/// Tokenize a command template into discrete argv strings without `sh -c`.
/// Rejects unclosed quotes and shell redirection/pipeline operators outside quotes.
pub(super) fn tokenize_run_template(tpl: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = tpl.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                if let Some(&nxt) = chars.peek() {
                    if matches!(nxt, '"' | '\\') {
                        cur.push(chars.next().unwrap());
                        continue;
                    }
                }
                cur.push(ch);
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            c if c.is_ascii_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            '|' | ';' | '&' | '>' | '<' | '`' => {
                return Err(format!(
                    "unsafe unquoted shell operator '{ch}' in tool run template"
                ));
            }
            _ => cur.push(ch),
        }
    }
    if in_single || in_double {
        return Err("unclosed quote in tool run template".to_string());
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.is_empty() {
        return Err("empty tool run template".to_string());
    }
    Ok(tokens)
}
