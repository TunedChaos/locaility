// gateway/src/runtime/tool_media_worker.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Warm JSONL child worker, `0700` RAII scratch directory, multipart image
//! extraction, and shell-free template argv tokenizer for `__tool-media-serve`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(1);

/// Inline Python JSONL worker passed via `python -u -c` (zero `.py` files in repo).
/// Keeps pipelines warm in GPU VRAM across consecutive requests until slot eviction.
pub(super) const INLINE_PY_MEDIA_WORKER: &str = r#"
import json, math, os, sys
cap = sys.argv[1] if len(sys.argv) > 1 else "3d"
model_dir = sys.argv[2] if len(sys.argv) > 2 else ""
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
    p_low = (prompt or "").lower()
    if "sphere" in p_low or "orb" in p_low or "ball" in p_low:
        mesh = trimesh.creation.icosphere(subdivisions=2, radius=1.0)
    elif "torus" in p_low or "ring" in p_low:
        mesh = trimesh.creation.torus(major_radius=1.0, minor_radius=0.35)
    elif "cylinder" in p_low or "pillar" in p_low:
        mesh = trimesh.creation.cylinder(radius=0.6, height=1.6, sections=24)
    elif "cone" in p_low or "crystal" in p_low:
        mesh = trimesh.creation.cone(radius=0.75, height=1.6, sections=16)
    else:
        mesh = trimesh.creation.box(extents=(1.2, 1.0, 1.2))
        mesh = mesh.subdivide()
    v = torch.tensor(mesh.vertices, dtype=torch.float32, device=dev)
    disp = 0.04 * torch.sin(v[:, 0:1] * 3.0 + float(seed % 17)) * torch.cos(v[:, 1:2] * 3.0)
    v = v + disp
    rgb_base = torch.rand((1, 3), generator=g).to(dev) * 140.0 + 90.0
    if input_img and os.path.isfile(input_img):
        try:
            from PIL import Image
            im = Image.open(input_img).convert("RGB").resize((16, 16))
            arr = torch.tensor(np.array(im), dtype=torch.float32, device=dev)
            rgb_base = arr.mean(dim=(0, 1), keepdim=True).reshape(1, 3)
        except Exception:
            pass
    shade = ((v[:, 2:3] - v[:, 2:3].min()) / (v[:, 2:3].max() - v[:, 2:3].min() + 1e-5)) * 0.4 + 0.7
    cols = torch.clamp(rgb_base * shade, 0.0, 255.0).to(torch.uint8)
    alpha = torch.full((cols.shape[0], 1), 255, dtype=torch.uint8, device=dev)
    rgba = torch.cat([cols, alpha], dim=1).cpu().numpy()
    out_mesh = trimesh.Trimesh(vertices=v.cpu().numpy(), faces=mesh.faces, vertex_colors=rgba, process=False)
    fmt = "glb"
    if out_path.lower().endswith(".obj"):
        fmt = "obj"
    elif out_path.lower().endswith(".ply"):
        fmt = "ply"
    out_mesh.export(out_path, file_type=fmt)

def run_3d(req):
    dev = STATE["dev"] or detect_dev()
    STATE["dev"] = dev
    out_path = req["output_path"]
    prompt = req.get("prompt") or "3d asset"
    input_img = req.get("input_image") or ""
    if STATE["engine"] is None:
        if os.path.isfile(os.path.join(model_dir, "pipeline.json")):
            try:
                from trellis.pipelines import TrellisImageTo3DPipeline
                pipe = TrellisImageTo3DPipeline.from_pretrained(model_dir)
                pipe.to(dev)
                STATE["pipe"] = pipe
                STATE["engine"] = "trellis"
            except Exception:
                STATE["engine"] = "pytorch_trimesh"
        else:
            STATE["engine"] = "pytorch_trimesh"
    if STATE["engine"] == "trellis":
        from PIL import Image, ImageDraw
        if input_img and os.path.isfile(input_img):
            img = Image.open(input_img).convert("RGBA")
        else:
            img = Image.new("RGBA", (512, 512), (0, 0, 0, 0))
            dr = ImageDraw.Draw(img)
            dr.rounded_rectangle((112, 112, 400, 400), radius=36, fill=(180, 200, 230, 255))
        outputs = STATE["pipe"].run(img, seed=42)
        try:
            from trellis.utils import postprocessing_utils
            glb = postprocessing_utils.to_glb(outputs["gaussian"][0], outputs["mesh"][0], simplify=0.95, texture_size=512)
            glb.export(out_path)
        except Exception:
            import trimesh
            m0 = outputs["mesh"][0]
            tm = trimesh.Trimesh(vertices=m0.vertices.detach().cpu().numpy(), faces=m0.faces.detach().cpu().numpy())
            tm.export(out_path, file_type="glb")
        return "trellis"
    synth_3d_trimesh(prompt, input_img, out_path, dev)
    return "pytorch_trimesh"

def synth_video_pytorch(prompt, input_img, out_path, n_frames, fps, dev):
    import torch, imageio
    import numpy as np
    seed = sum((i + 1) * ord(c) for i, c in enumerate(prompt or "video")) % 9973
    h, w = 256, 256
    yy = torch.linspace(-1.0, 1.0, h, device=dev).view(h, 1, 1)
    xx = torch.linspace(-1.0, 1.0, w, device=dev).view(1, w, 1)
    base_img = None
    if input_img and os.path.isfile(input_img):
        try:
            from PIL import Image
            im = Image.open(input_img).convert("RGB").resize((w, h))
            base_img = torch.tensor(np.array(im), dtype=torch.float32, device=dev)
        except Exception:
            base_img = None
    frames = []
    for idx in range(n_frames):
        t = float(idx) / max(float(n_frames - 1), 1.0)
        cx = 0.45 * math.cos(2.0 * math.pi * t + float(seed % 11))
        cy = 0.45 * math.sin(2.0 * math.pi * t + float(seed % 7))
        dist2 = (xx - cx) ** 2 + (yy - cy) ** 2
        glow = torch.exp(-dist2 * 6.0)
        r = 50.0 + 180.0 * glow + 25.0 * torch.sin(xx * 4.0 + t * 6.28)
        g = 70.0 + 150.0 * torch.exp(-dist2 * 3.5) + 25.0 * torch.cos(yy * 4.0 + t * 6.28)
        b = 110.0 + 130.0 * (1.0 - dist2 * 0.35)
        rgb = torch.cat([r, g, b], dim=2)
        if base_img is not None:
            rgb = 0.65 * base_img + 0.35 * rgb
        frame = torch.clamp(rgb, 0.0, 255.0).to(torch.uint8).cpu().numpy()
        frames.append(frame)
    writer = imageio.get_writer(out_path, fps=fps, format="FFMPEG")
    try:
        for fr in frames:
            writer.append_data(fr)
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
        if os.path.isfile(os.path.join(model_dir, "model_index.json")):
            try:
                import torch
                from diffusers import DiffusionPipeline
                dt = torch.bfloat16 if dev == "cuda" else torch.float32
                pipe = DiffusionPipeline.from_pretrained(model_dir, torch_dtype=dt)
                pipe.to(dev)
                STATE["pipe"] = pipe
                STATE["engine"] = "diffusers"
            except Exception:
                STATE["engine"] = "pytorch_imageio"
        else:
            STATE["engine"] = "pytorch_imageio"
    if STATE["engine"] == "diffusers":
        from diffusers.utils import export_to_video
        res = STATE["pipe"](prompt=prompt, num_frames=n_frames, num_inference_steps=12)
        export_to_video(res.frames[0], out_path, fps=fps)
        return "diffusers"
    synth_video_pytorch(prompt, input_img, out_path, n_frames, fps, dev)
    return "pytorch_imageio"

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    try:
        req = json.loads(raw)
        eng = run_3d(req) if req.get("capability", cap) == "3d" else run_video(req)
        sys.stdout.write(json.dumps({"ok": True, "output_path": req["output_path"], "engine": eng, "device": STATE["dev"], "pid": os.getpid()}) + "\n")
        sys.stdout.flush()
    except Exception as exc:
        sys.stdout.write(json.dumps({"ok": False, "error": str(exc), "pid": os.getpid()}) + "\n")
        sys.stdout.flush()
"#;

/// RAII `0700` per-request temporary directory removed automatically on drop.
pub(super) struct ScratchMediaDir {
    path: PathBuf,
}

impl ScratchMediaDir {
    pub(super) fn new(prefix: &str) -> Result<Self, String> {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("locaility-{prefix}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| format!("create scratch dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        Ok(Self { path: dir })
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
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("write to media worker failed: {e}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("flush media worker failed: {e}"))?;
        let raw_reply = tokio::time::timeout(timeout, self.stdout.next_line())
            .await
            .map_err(|_| format!("tool media worker timed out after {}s", timeout.as_secs()))?
            .map_err(|e| format!("read media worker failed: {e}"))?
            .ok_or_else(|| "tool media worker exited unexpectedly".to_string())?;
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

pub(super) fn parse_multipart_media_input(body: &[u8], boundary: &str) -> ParsedMediaInput {
    let mut delim = Vec::with_capacity(boundary.len() + 2);
    delim.extend_from_slice(b"--");
    delim.extend_from_slice(boundary.as_bytes());
    let mut out = ParsedMediaInput::default();
    let Some(first) = find_subslice(body, &delim) else {
        return out;
    };
    let mut pos = first + delim.len();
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
        let Some((hdr_len, sep_len)) = find_subslice(part, b"\r\n\r\n")
            .map(|h| (h, 4))
            .or_else(|| find_subslice(part, b"\n\n").map(|h| (h, 2)))
        else {
            break;
        };
        if let Some(field) = parse_part_name(&part[..hdr_len]) {
            let mut val = &part[hdr_len + sep_len..];
            if let Some(s) = val.strip_suffix(b"\r\n") {
                val = s;
            } else if let Some(s) = val.strip_suffix(b"\n") {
                val = s;
            }
            match field.as_str() {
                "image" | "file" | "input_image" if !val.is_empty() => {
                    out.image_bytes = Some(val.to_vec());
                }
                "prompt" => {
                    if let Ok(s) = std::str::from_utf8(val) {
                        out.prompt = s.trim().to_string();
                    }
                }
                "format" => {
                    if let Ok(s) = std::str::from_utf8(val) {
                        out.format = Some(s.trim().to_ascii_lowercase());
                    }
                }
                "response_format" => {
                    if let Ok(s) = std::str::from_utf8(val) {
                        out.response_format = Some(s.trim().to_ascii_lowercase());
                    }
                }
                "frames" => {
                    if let Ok(s) = std::str::from_utf8(val) {
                        out.frames = s.trim().parse::<u32>().ok();
                    }
                }
                "fps" => {
                    if let Ok(s) = std::str::from_utf8(val) {
                        out.fps = s.trim().parse::<u32>().ok();
                    }
                }
                _ => {}
            }
        }
        match next_rel {
            Some(r) => pos = pos + r + delim.len(),
            None => break,
        }
    }
    out
}

pub(super) fn detect_safe_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "png"
    }
}

/// Tokenize a custom `tools.<name>.run` template into discrete argv strings
/// without invoking a shell, rejecting unquoted shell control operators.
pub(super) fn tokenize_run_template(tpl: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = tpl.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(&nxt) = chars.peek() {
                    if matches!(nxt, '"' | '\\') {
                        cur.push(chars.next().unwrap());
                        continue;
                    }
                }
                cur.push(c);
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '\'' => in_single = true,
                '"' => in_double = true,
                '|' | ';' | '`' | '>' | '<' => {
                    return Err(format!(
                        "run_template contains disallowed shell operator '{c}'"
                    ));
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if in_single || in_double {
        return Err("unterminated quote in tool run_template".to_string());
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.is_empty() {
        return Err("empty tool run_template".to_string());
    }
    Ok(tokens)
}
