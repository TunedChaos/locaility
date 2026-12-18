# src/locaility/finder/actions.py
"""Side-effecting pieces of llm-find: name/file planning, the download commands, config
registration, and the pending-download queue (downloads table, gateway-spec 7.3)."""

import json
import os
import re
import shutil
import subprocess
from datetime import datetime

from locaility import gwclient, paths, runtime, usage_db

from .state import (GIB, FindError, QUANT_RE, SMALL_SUFFIXES, WEIGHT_EXT,
                    models_of, save_config, tools_of)

def derive_name(repo):
    """Lower-cased repo basename, trailing -gguf removed, other chars -> '-'."""
    base = repo.rsplit("/", 1)[-1].lower()
    if base.endswith("-gguf"):
        base = base[:-len("-gguf")]
    return re.sub(r"[^a-z0-9._-]", "-", base)


def name_taken(name, cfg):
    if any(m.get("name") == name for m in models_of(cfg)):
        return True
    return name in tools_of(cfg)


def repo_slug(repo):
    return "models--" + repo.replace("/", "--")


def _quant_match(path, quant):
    m = QUANT_RE.search(os.path.basename(path))
    return m is not None and m.group(0).upper() == quant


def quant_size(siblings, quant):
    return sum(int(s.get("size") or 0) for s in siblings
               if s["rfilename"].lower().endswith(".gguf") and _quant_match(s["rfilename"], quant))


def gguf_files(siblings, quant, want_mmproj):
    """Exact repo paths belonging to `quant` (+ mmproj files when the capability is vision)."""
    files = [s["rfilename"] for s in siblings
             if s["rfilename"].lower().endswith(".gguf") and _quant_match(s["rfilename"], quant)]
    if want_mmproj:
        files += [s["rfilename"] for s in siblings
                  if "mmproj" in s["rfilename"].lower() and s["rfilename"].endswith(".gguf")]
    return files


def tool_files(siblings, includes):
    """Exact repo paths to download: the --include paths when given, else the weight set from
    tool_size (safetensors if any, else other weights) plus small config files."""
    if includes:
        wanted = set(includes)
        return [s["rfilename"] for s in siblings if s["rfilename"] in wanted]
    weights = [s for s in siblings if s["rfilename"].lower().endswith(WEIGHT_EXT)]
    st = [s for s in weights if s["rfilename"].lower().endswith(".safetensors")]
    chosen = st if st else weights
    chosen_ids = {id(s) for s in chosen}
    extra = [s for s in siblings if id(s) not in chosen_ids
             and (s["rfilename"].lower().endswith(SMALL_SUFFIXES)
                  or s["rfilename"].lower().startswith("tokenizer"))]
    return [s["rfilename"] for s in chosen + extra]


def hf_cmd(repo, files, extra_env=""):
    env = "env HF_HUB_DISABLE_TELEMETRY=1 " + (extra_env + " " if extra_env else "")
    inc = " ".join('--include "%s"' % f for f in files)
    return "%snice -n 19 ionice -c3 hf download %s %s" % (env, repo, inc)


def tool_cmds(name, py, pip, repo, files):
    """[(command, extra env)] for the tool kind: venv, optional pip install, weight download."""
    venv = paths.state_path("tools", name)
    nice = "nice -n 19 " if shutil.which("nice") else ""
    io = "ionice -c3 " if shutil.which("ionice") else ""
    if shutil.which("uv"):  # uv: fast, and can fetch the Python version a recipe asks for
        cmds = [("%suv venv --python %s %s" % (nice, py or "python3", venv), None)]
        if pip:
            cmds.append(("env UV_CONCURRENT_DOWNLOADS=1 %s%suv pip install --python %s/bin/python %s"
                         % (nice, io, venv, pip), {"UV_CONCURRENT_DOWNLOADS": "1"}))
    else:
        pybin = shutil.which(py or "python3") or "python3"
        cmds = [("%s%s -m venv %s" % (nice, pybin, venv), None)]
        if pip:
            cmds.append(("%s%s%s/bin/python -m pip install %s" % (nice, io, venv, pip), None))
    cmds.append((hf_cmd(repo, files, "HF_XET_NUM_CONCURRENT_RANGE_GETS=4"), None))
    return cmds


def _run(cmd, env_extra=None):
    env = dict(os.environ)
    env.update({"HF_HUB_DISABLE_TELEMETRY": "1"})
    env.pop("HF_HUB_ENABLE_HF_TRANSFER", None)
    if env_extra:
        env.update(env_extra)
    print("+ %s" % cmd)
    return subprocess.run(cmd, shell=True, env=env).returncode


def verify_files(slug, files):
    """files: [(repo-relative path, expected bytes)]. Every file must exist under some snapshot
    dir (symlinks to blobs are followed) with its expected size. Returns (ok, first_bad)."""
    snaps_dir = os.path.join(runtime.hf_hub_dir(), slug, "snapshots")
    try:
        snaps = os.listdir(snaps_dir)
    except OSError:
        snaps = []
    for rel, size in files:
        ok = any(os.path.isfile(os.path.join(snaps_dir, s, rel))
                 and os.path.getsize(os.path.join(snaps_dir, s, rel)) == size for s in snaps)
        if not ok:
            return False, rel
    return True, None


# --------------------------------------------------------------------------- get: registration

def register_gguf(cfg, name, repo, quant, size_bytes, cap, date, ctx, est, slot=None, params_b=None):
    """Add the model to the config "models" map (dict form, the documented format)."""
    from locaility import selector

    models = cfg.get("models")
    if not isinstance(models, dict):
        models = {m["name"]: {k: v for k, v in m.items() if k != "name"}
                  for m in (models or []) if isinstance(m, dict) and m.get("name")}
    entry = {
        "source": "%s:%s" % (repo, quant),
        "memory_gib": round(float(est["total_gib"]), 2) if est else None,
        "size_gib": round(size_bytes / GIB, 2),
        "context": ctx,
        "roles": [cap],
        "capabilities": [cap],
        "pick": "added for %s on %s; not benchmarked" % (cap, date),
        "added_by": "llm-find",
        "added": date,
    }
    if params_b:
        entry["params_b"] = round(float(params_b), 2)
    entry["tier"] = selector.infer_tier(name, entry)
    if slot:
        entry["pin"] = slot
    models[name] = entry
    cfg["models"] = models
    save_config(cfg)


def register_tool(cfg, name, repo, size_bytes, cap, run, date):
    """Add the tool to the config "tools" map. The venv directory was created by tool_cmds."""
    tools = cfg.get("tools") if isinstance(cfg.get("tools"), dict) else {}
    tools[name] = {
        "capabilities": [cap],
        "runtime": "python-venv",
        "venv": paths.state_path("tools", name),
        "model_repo": repo,
        "size_gib": round(size_bytes / GIB, 2),
        "run": run,
        "added_by": "llm-find",
        "added": date,
    }
    cfg["tools"] = tools
    save_config(cfg)


def notify_gateway(cfg):
    """Ask a running gateway to re-read the config; otherwise note that llm-use up will."""
    if gwclient.is_up(cfg):
        try:
            res = gwclient.request(cfg, "/admin/reload", {}, timeout=5)
            print("gateway:     reloaded (%s)" % json.dumps(res))
        except Exception as e:  # a gateway hiccup must never fail the registration
            print("gateway:     reload failed (%s); restart it to apply the change" % e)
    else:
        print("note:        the gateway is not running; the next \"llm-use up\" picks this up")


def log_download(name, repo, cap, kind, size_bytes, quant, agent):
    rec = {"ts": datetime.now().astimezone().isoformat(timespec="seconds"),
           "agent": agent or "unknown", "name": name, "repo": repo,
           "capability": cap, "kind": kind,
           "size_gib": round(size_bytes / GIB, 3), "quant": quant}
    try:
        os.makedirs(paths.state_dir(), exist_ok=True)
        with open(paths.state_path("downloads.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps(rec) + "\n")
    except OSError:
        pass  # the log must never fail an otherwise successful operation



# --------------------------------------------------------------------------- pending queue (downloads table)

def downloads_db():
    """Open the usage DB and ensure the downloads table exists (gateway-spec 7.3)."""
    con = usage_db.connect()
    con.execute("""CREATE TABLE IF NOT EXISTS downloads (
  id           INTEGER PRIMARY KEY,
  model        TEXT NOT NULL,
  source       TEXT NOT NULL,
  state        TEXT NOT NULL CHECK (state IN ('pending', 'running', 'done', 'failed', 'cancelled')),
  bytes_total  INTEGER,
  bytes_done   INTEGER,
  started_at   TEXT,
  finished_at  TEXT,
  error        TEXT
)""")
    con.commit()
    return con


def queue_pending(plan):
    con = downloads_db()
    try:
        con.execute(
            "INSERT INTO downloads (model, source, state, bytes_total) VALUES (?, ?, 'pending', ?)",
            (plan["name"], json.dumps(plan), plan["size_bytes"]))
        con.commit()
    finally:
        con.close()


def pending_rows():
    con = downloads_db()
    try:
        con.row_factory = None
        cur = con.execute(
            "SELECT id, model, source, state, bytes_total FROM downloads "
            "WHERE state IN ('pending', 'running') ORDER BY id")
        return [dict(zip(("id", "model", "source", "state", "bytes_total"), r)) for r in cur]
    finally:
        con.close()

