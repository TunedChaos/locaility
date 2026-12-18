# src/locaility/finder/hf.py
"""Capability coverage, Hugging Face API access (fixture-backed in tests), and candidate
ranking for llm-find. Pure functions plus fixture-or-HTTP reads; no downloads."""

import json
import math
import os
import re
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime

from locaility import finder_estimate, paths, planner, runtime

from .state import (BROAD_GROUPS, EXPAND, FindError, GIB, GENERAL_ROLE_CAPS, HTTP_TIMEOUT,
                    MIN_WEIGHT_BYTES, QUANT_PREF, QUANT_RE, USER_AGENT, W_CAP, W_FIT, W_POP,
                    W_REC, WEIGHT_EXT, models_of, tools_of)

# --------------------------------------------------------------------------- capability coverage

def model_caps(m):
    """Capabilities a configured model covers: its roles plus explicit capabilities.
    The "general" role covers general text work."""
    caps = set(m.get("capabilities") or []) | set(m.get("roles") or [])
    if "general" in caps:
        caps |= GENERAL_ROLE_CAPS
    return caps


def tool_installed(t):
    venv = t.get("venv")
    return bool(venv) and os.path.isdir(venv)


def providers(cap, cfg):
    """Installed models/tools that provide `cap`."""
    out = []
    for m in models_of(cfg):
        if cap in model_caps(m) and runtime.is_downloaded(m):
            out.append(m.get("name"))
    for name, t in tools_of(cfg).items():
        if cap in (t.get("capabilities") or []) and tool_installed(t):
            out.append(name)
    return out


def _term_matches(term, text):
    """Whole-word/phrase match in either direction (word boundaries keep short keywords like
    'script'/'art' from matching inside unrelated words such as 'transcription'/'start')."""
    if not term:
        return False
    if term == text:
        return True
    if re.search(r"\b" + re.escape(term) + r"\b", text):
        return True
    if re.search(r"\b" + re.escape(text) + r"\b", term):
        return True
    return False


def resolve(words, caps):
    """Resolve workload words to a list of capability names. Raises FindError(code=2) if none."""
    text = " ".join(words).lower().strip()
    if text in caps:
        return [text]
    matched = []
    for name, spec in caps.items():
        terms = [name] + list(spec.get("keywords", []))
        if any(_term_matches(t.lower(), text) for t in terms if t):
            matched.append(name)
    for key, extras in BROAD_GROUPS.items():
        if _term_matches(key, text):
            matched.extend(e for e in extras if e not in matched)
    if matched:
        return matched
    pipelines = {}
    for name, spec in caps.items():
        pipelines.setdefault(spec.get("pipeline", ""), []).append(name)
    if text in pipelines:
        return pipelines[text]
    raise FindError("no capability matches '%s'. Known capabilities: %s"
                    % (text, ", ".join(sorted(caps))), 2)


# --------------------------------------------------------------------------- HF API (fixtures in tests)

def _fx_name(s):
    return re.sub(r"[^A-Za-z0-9._-]+", "_", s)


def _fixture_path(url):
    """Map an HF API URL to a fixture file when LOCAILITY_HF_FIXTURES is set."""
    fx = os.environ.get("LOCAILITY_HF_FIXTURES")
    if not fx:
        return None
    parsed = urllib.parse.urlparse(url)
    q = urllib.parse.parse_qs(parsed.query)
    if parsed.path.rstrip("/") == "/api/models":
        parts = [q.get("pipeline_tag", [""])[0] or "none",
                 q.get("sort", ["downloads"])[0],
                 q.get("search", [""])[0] or "none"]
        return os.path.join(fx, "search_" + "__".join(_fx_name(p) for p in parts) + ".json")
    if parsed.path.startswith("/api/models/"):
        mid = parsed.path[len("/api/models/"):]
        return os.path.join(fx, "model_" + _fx_name(mid) + ".json")
    return None


def _http_get_json(url):
    fx = _fixture_path(url)
    if fx is not None:
        data = paths.load_json(fx)
        if data is None:
            raise FindError("no HF fixture for %s (looked for %s)" % (url, fx), 3)
        return data
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    last = None
    for _ in range(2):  # one retry
        try:
            with urllib.request.urlopen(req, timeout=HTTP_TIMEOUT) as r:
                return json.loads(r.read().decode("utf-8", "replace"))
        except urllib.error.HTTPError as e:
            last = "HTTP %d" % e.code
            if 400 <= e.code < 500:
                break
        except (urllib.error.URLError, TimeoutError, ValueError) as e:
            last = str(e)
    raise FindError("HF API request failed: %s" % last, 3)


def search_models(pipeline, search, gguf, gated, sort, limit=30):
    params = [("pipeline_tag", pipeline), ("sort", sort), ("direction", "-1"),
              ("limit", str(limit))] + [("expand[]", e) for e in EXPAND]
    if gguf:
        params.append(("filter", "gguf"))
    if search:
        params.append(("search", search))
    url = "https://huggingface.co/api/models?" + urllib.parse.urlencode(params)
    rows = _http_get_json(url)
    out = []
    for i, m in enumerate(rows if isinstance(rows, list) else []):
        if m.get("private") or m.get("disabled"):
            continue
        if m.get("gated") and not gated:
            continue
        out.append((i, m.get("id")))
    return out


def fetch_details(mid):
    # Keep "/" in the repo id (facebook/model); quote only other special characters.
    return _http_get_json("https://huggingface.co/api/models/%s?blobs=true"
                          % urllib.parse.quote(mid, safe="/"))


def _safe_details(mid):
    try:
        return fetch_details(mid)
    except FindError:
        return None


def rank_candidates(lists, limit=12):
    """Merge ranked lists by id; rank by summed position, with a penalty for each list an id
    is missing from."""
    penalty = 30
    ids = {mid for lst in lists for _, mid in lst}
    pos = [dict((mid, i) for i, mid in lst) for lst in lists]
    score = {mid: sum(p.get(mid, penalty) for p in pos) for mid in ids}
    ranked = sorted(score.items(), key=lambda kv: kv[1])
    return [mid for mid, _ in ranked[:limit]]


# --------------------------------------------------------------------------- quant pick and candidate rows

def _is_aux(name):
    low = name.lower()
    return "mmproj" in low or "mtp/" in low or low.startswith("mtp-") or low.startswith("dflash-")


def quant_groups(siblings):
    """Group *.gguf siblings into {quant: total_bytes}; returns (groups, has_mmproj)."""
    groups, has_mmproj = {}, False
    for s in siblings:
        name = s.get("rfilename", "")
        if not name.endswith(".gguf"):
            continue
        if _is_aux(name):
            if "mmproj" in name.lower():
                has_mmproj = True
            continue
        m = QUANT_RE.search(os.path.basename(name))
        label = m.group(0).upper() if m else "UNKNOWN"
        groups[label] = groups.get(label, 0) + int(s.get("size") or 0)
    return groups, has_mmproj


def pick_quant(groups, budget_bytes):
    """First preferred quant that fits; else the largest known quant that fits; else the
    smallest, flagged too big."""
    groups = {k: v for k, v in groups.items() if k != "UNKNOWN" and v >= MIN_WEIGHT_BYTES} or groups
    for label in QUANT_PREF:
        if label in groups and groups[label] <= budget_bytes:
            return label, groups[label], False
    if not groups:
        return None, 0, True
    fitting = {k: v for k, v in groups.items() if v <= budget_bytes}
    if fitting:
        best = max(fitting.items(), key=lambda kv: kv[1])
        return best[0], best[1], False
    smallest = min(groups.items(), key=lambda kv: kv[1])
    return smallest[0], smallest[1], True


def tool_size(siblings):
    weights = [s for s in siblings
               if s.get("rfilename", "").lower().endswith(WEIGHT_EXT)]
    st = [s for s in weights if s["rfilename"].lower().endswith(".safetensors")]
    chosen = st if st else weights
    return sum(int(s.get("size") or 0) for s in chosen)


# --------------------------------------------------------------------------- ranking

def recency_score(date_str, now):
    """1.0 within 90 days, decaying linearly to 0 at 730 days; 0.3 when the date is unknown."""
    try:
        d = datetime.fromisoformat(str(date_str)[:10]).date()
    except (TypeError, ValueError):
        return 0.3
    days = max(0, (now.date() - d).days)
    if days <= 90:
        return 1.0
    return max(0.0, 1.0 - (days - 90) / 640.0)


def popularity_score(downloads, likes=0):
    """Log scale, 80 percent downloads (1M reaches 1.0) and 20 percent likes (10k reaches 1.0)."""
    try:
        dl = min(1.0, math.log10(int(downloads or 0) + 1) / 6.0)
        lk = min(1.0, math.log10(int(likes or 0) + 1) / 4.0)
    except (TypeError, ValueError):
        return 0.0
    return 0.8 * dl + 0.2 * lk


ROLE_CAPS = {"general": {"writing", "reasoning", "triage", "long-context", "text-generation"},
             "code": {"code"}, "embeddings": {"embeddings"}, "rerank": {"rerank"}, "vision": {"vision"}}


def role_matches(role, cap):
    return bool(role) and (role == cap or cap in ROLE_CAPS.get(role, set()))


def fit_score(row):
    """1.0 fits a slot whose role matches the capability, 0.8 fits another slot, 0.4 only with
    MoE expert offload, 0.3 size unknown, 0 does not fit."""
    fitres = row.get("fit") or {}
    kind = fitres.get("fits")
    if kind == "slot":
        return 1.0 if role_matches(fitres.get("role"), row.get("capability")) else 0.8
    if kind == "offload":
        return 0.4
    if kind == "unknown" or not row.get("size_known", True):
        return 0.3
    return 0.0


def cap_score_of(row):
    return float(row.get("cap_score") if row.get("cap_score") is not None else 0.0)


def score_parts(row, now):
    return {"fit": fit_score(row), "capability": cap_score_of(row),
            "recency": recency_score(row.get("last_modified"), now),
            "popularity": popularity_score(row.get("downloads"), row.get("likes"))}


def rank_score(row, now):
    """0.40 fit + 0.30 capability + 0.20 recency + 0.10 popularity, each in [0, 1]."""
    p = score_parts(row, now)
    return W_FIT * p["fit"] + W_CAP * p["capability"] + W_REC * p["recency"] + W_POP * p["popularity"]


def _cap_score(detail, spec):
    """1.0 pipeline match plus a catalog keyword or search word in the name or tags; 0.7
    pipeline match only; 0.3 otherwise."""
    text = ((detail.get("id") or "") + " " + " ".join(detail.get("tags") or [])).lower()
    text = text.replace("/", " ").replace("_", " ")
    words = [w.lower() for w in (spec.get("keywords") or []) if w]
    words += [w.lower() for w in (spec.get("search") or "").split("|") if w]
    words += [str(spec.get("name") or "").lower()]
    keyword = any(_term_matches(w, text) for w in words if w)
    if detail.get("pipeline_tag") == spec.get("pipeline"):
        return 1.0 if keyword else 0.7
    return 0.3


def pick_quant_by_estimate(groups, params, st, context=None):
    """Quant choice by estimated resident memory (params x bits per weight + KV cache +
    overhead), not file size. Returns (label, file_bytes, too_big, est, fit) or None when no
    estimate is possible. Order: first preferred quant that fits a slot; else the largest quant
    that fits a slot; else the first preferred quant that fits with MoE expert offload; else
    the smallest quant, flagged too big."""
    context = context or planner.DEFAULT_CONTEXT
    groups = {k: v for k, v in groups.items() if k != "UNKNOWN" and v >= MIN_WEIGHT_BYTES} or groups
    rows = []
    for label, size in groups.items():
        bpw = finder_estimate.bpw_for(label)
        total_b = params.get("total_b") if bpw else None
        try:
            est = finder_estimate.estimate(total_b, bpw or 8.0, context, active_b=params.get("active_b"),
                                           kv_factor=st["kv_factor"], file_bytes=size)
        except ValueError:
            continue
        rows.append((label, size, est, finder_estimate.fit(est, st["slots"], st["ram_free_gib"])))
    if not rows:
        return None
    pref = {q: i for i, q in enumerate(QUANT_PREF)}
    in_slot = [r for r in rows if r[3]["fits"] == "slot"]
    for r in sorted(in_slot, key=lambda r: pref.get(r[0], 99)):
        if r[0] in pref:
            return r[0], r[1], False, r[2], r[3]
    if in_slot:
        r = max(in_slot, key=lambda r: r[1])
        return r[0], r[1], False, r[2], r[3]
    offload = sorted([r for r in rows if r[3]["fits"] == "offload"], key=lambda r: (pref.get(r[0], 99), r[1]))
    if offload:
        r = offload[0]
        return r[0], r[1], False, r[2], r[3]
    r = min(rows, key=lambda r: r[1])
    return r[0], r[1], True, r[2], r[3]


def build_candidate(mid, detail, kind, budget_bytes, spec, st):
    """One candidate row: size, quant pick, memory estimate, and fit against the slots."""
    siblings = detail.get("siblings", [])
    params = finder_estimate.parse_params(mid, detail)
    quant, size_bytes, too_big, est, fitres = None, 0, False, None, None
    if kind == "gguf":
        groups, has_mmproj = quant_groups(siblings)
        picked = pick_quant_by_estimate(groups, params, st)
        if picked:
            quant, size_bytes, too_big, est, fitres = picked
        else:
            quant, size_bytes, too_big = pick_quant(groups, budget_bytes)
        if quant is None:
            return None
        label = quant
        if has_mmproj:
            quant = quant + " (+mmproj)"
    else:
        size_bytes = tool_size(siblings)
        label = None
        if params["total_b"] or size_bytes >= MIN_WEIGHT_BYTES:
            try:  # tools usually run at 16-bit
                est = finder_estimate.estimate(params["total_b"], 16.0, 2048, kv_factor=0.0, file_bytes=size_bytes)
                fitres = finder_estimate.fit(est, st["slots"], st["ram_free_gib"])
            except ValueError:
                est = None
    if fitres is None:
        fitres = {"slot": None, "role": None, "fits": "unknown"}
    size_gib = size_bytes / GIB
    fits = fitres["fits"] in ("slot", "offload") if est else size_bytes <= budget_bytes
    return {
        "id": mid,
        "kind": kind,
        "capability": spec.get("name"),
        "downloads": detail.get("downloads", 0),
        "likes": detail.get("likes", 0),
        "last_modified": (detail.get("lastModified") or "")[:10],
        "size_gib": size_gib,
        "size_known": size_bytes >= MIN_WEIGHT_BYTES or bool(est and est["method"] == "params"),
        "quant": quant,
        "quant_label": label,
        "params_b": params["total_b"],
        "active_params_b": params["active_b"],
        "moe": params["moe"],
        "library_name": detail.get("library_name") or ("gguf" if kind == "gguf" else None),
        "vram_ok": fits,
        "too_big": too_big or not fits,
        "disk_ok": size_gib + st["disk_margin_gib"] <= st["disk_free_gib"],
        "est_gib": round(est["total_gib"], 2) if est else None,
        "est_method": est["method"] if est else None,
        "fit": fitres,
        "cap_score": _cap_score(detail, spec or {}),
    }


def find_candidates(spec, kind, budget_bytes, gated, st, top_n=12):
    """Two ranked list queries, merged; fetch details for the top top_n; rank by score."""
    gguf = kind == "gguf"
    searches = (spec.get("search") or "").split("|") if spec.get("search") else [None]
    lists = [search_models(spec.get("pipeline", ""), q, gguf, gated, srt)
             for q in searches for srt in ("downloads", "trendingScore")]
    top = rank_candidates(lists, top_n)
    if not top:
        return []
    with ThreadPoolExecutor(max_workers=4) as ex:
        details = list(ex.map(_safe_details, top))
    now = datetime.now().astimezone()
    rows = []
    for mid, detail in zip(top, details):
        if detail is None:
            continue
        row = build_candidate(mid, detail, kind, budget_bytes, spec, st)
        if row is not None:
            rows.append(row)
    for r in rows:
        r["score_parts"] = score_parts(r, now)
        r["score"] = round(rank_score(r, now), 3)
    rows.sort(key=lambda r: (fit_flag(r, st) == "FITS", r["score"]), reverse=True)
    return rows


def fit_flag(row, st):
    if not row.get("size_known", True):
        return "size unknown"
    if not row.get("vram_ok"):
        return "too big for memory"
    if not row.get("disk_ok", True):
        return "not enough disk"
    return "FITS"

