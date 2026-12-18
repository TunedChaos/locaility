# src/locaility/finder/state.py
"""Shared state for llm-find: constants, config access, quiet hours, locks, machine budgets.

Everything here is I/O-light and side-effect-free except the config backup/lock helpers.
Python 3.9+ compatible, standard library only.
"""

try:
    import fcntl
except ImportError:  # native Windows: no flock locks (use WSL)
    fcntl = None
import os
import re
import shutil
from datetime import datetime, timezone

from locaility import cli, hardware, paths, planner, runtime, slots

GIB = 1024 ** 3
USER_AGENT = "llm-find/2"
HTTP_TIMEOUT = 20
# Only these expand[] values are valid for the /api/models list endpoint.
EXPAND = ["downloads", "likes", "lastModified", "createdAt", "tags", "library_name",
          "gated", "pipeline_tag", "safetensors", "gguf"]
# Preference order for picking a GGUF quant that fits the memory budget.
QUANT_PREF = ["Q4_K_M", "UD-Q4_K_XL", "IQ4_XS", "Q4_K_S", "Q5_K_M", "UD-Q5_K_XL",
              "Q6_K", "Q8_0", "Q3_K_M"]
QUANT_RE = re.compile(r"(UD-)?(?:IQ|Q)[0-9]_[A-Z0-9_]+|BF16|F16|F32", re.IGNORECASE)
# Broad workload words spanning more than one capability.
BROAD_GROUPS = {"music": ["stem-separation"]}
MIN_WEIGHT_BYTES = 50 * 1024 * 1024
WEIGHT_EXT = (".safetensors", ".bin", ".pt", ".pth", ".ckpt", ".onnx", ".gguf", ".msgpack")
SMALL_SUFFIXES = (".json", ".txt", ".model", ".md")  # tool-repo config/tokenizer extras
DEFAULT_QUIET_HOURS = "02:00-08:00"
DEFAULT_LARGE_GIB = 5.0
DEFAULT_DISK_MARGIN_GIB = 30.0
# Ranking weights: fit dominates, then capability match, then recency, then popularity.
W_FIT, W_CAP, W_REC, W_POP = 0.40, 0.30, 0.20, 0.10
# Roles that count as general-purpose text work.
GENERAL_ROLE_CAPS = {"writing", "reasoning", "triage"}
_LOCK_FDS = []  # acquired download-lock fds stay open for the whole process lifetime
_BACKED_UP = set()


class FindError(Exception):
    def __init__(self, msg, code=3):
        super().__init__(msg)
        self.code = code


# --------------------------------------------------------------------------- catalog and config

def load_catalog():
    data = paths.load_json(paths.kit_path("rules", "capabilities.json"), {}) or {}
    return data.get("capabilities") or {}, data.get("recipes") or {}


def load_raw_config():
    return paths.load_json(paths.config_path(), {}) or {}


def models_of(cfg):
    """Configured models as a normalized list of dicts with "name" set."""
    return paths.normalize_config(dict(cfg))["models"]


def tools_of(cfg):
    t = cfg.get("tools")
    return t if isinstance(t, dict) else {}


def finder_cfg(cfg):
    f = dict(cfg.get("finder") or {})
    f.setdefault("quiet_hours", DEFAULT_QUIET_HOURS)
    f.setdefault("large_download_gib", DEFAULT_LARGE_GIB)
    f.setdefault("disk_margin_gib", DEFAULT_DISK_MARGIN_GIB)
    return f


def backup_config_once():
    """Copy config.json to config.json.bak-YYYYmmdd-HHMMSS before the first write of this run."""
    path = paths.config_path()
    if path in _BACKED_UP or not os.path.exists(path):
        _BACKED_UP.add(path)
        return
    ts = datetime.now().strftime("%Y%m%d-%H%M%S")
    try:
        shutil.copy2(path, path + ".bak-" + ts)
    except OSError:
        pass  # a failed backup must never block registration
    _BACKED_UP.add(path)


def save_config(cfg):
    backup_config_once()
    paths.save_json(paths.config_path(), cfg)


# --------------------------------------------------------------------------- quiet hours and clocks

def parse_window(spec):
    """("02:00", "08:00") -> (120, 480) in minutes; None when malformed."""
    m = re.match(r"^(\d{1,2}):(\d{2})-(\d{1,2}):(\d{2})$", str(spec or "").strip())
    if not m:
        return None
    h1, m1, h2, m2 = (int(x) for x in m.groups())
    if h1 > 23 or h2 > 23 or m1 > 59 or m2 > 59:
        return None
    return h1 * 60 + m1, h2 * 60 + m2


def in_window(now, spec):
    """True when now falls in the window. Windows may wrap past midnight ("22:00-06:00").
    A start equal to the end means the window is open all day."""
    w = parse_window(spec)
    if not w:
        return False
    start, end = w
    t = now.hour * 60 + now.minute
    if start == end:
        return True
    if start < end:
        return start <= t < end
    return t >= start or t < end


# --------------------------------------------------------------------------- locks and machine state

def download_lock_path():
    return paths.state_path("download.lock")


def download_lock_held():
    """True if another process holds the download lock (never blocks)."""
    if fcntl is None:  # native Windows: no flock, so no lock can be held
        return False
    path = download_lock_path()
    try:
        os.makedirs(paths.state_dir(), exist_ok=True)
        fd = os.open(path, os.O_RDWR | os.O_CREAT, 0o644)
    except OSError:
        return False
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(fd)
        return True
    fcntl.flock(fd, fcntl.LOCK_UN)
    os.close(fd)
    return False


def acquire_lock():
    """Guard: flock the download lock (never wait) and keep it for the whole operation."""
    if fcntl is None:  # native Windows: no flock, so nothing to acquire (use WSL)
        return
    path = download_lock_path()
    try:
        os.makedirs(paths.state_dir(), exist_ok=True)
        fd = os.open(path, os.O_RDWR | os.O_CREAT, 0o644)
    except OSError as e:
        raise FindError("cannot open download lock %s: %s" % (path, e), 4)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(fd)
        raise FindError("another download is in progress", 4)
    _LOCK_FDS.append(fd)


def release_locks():
    """Close every download lock this process acquired (clean shutdown, tests)."""
    if fcntl is None:
        return
    while _LOCK_FDS:
        fd = _LOCK_FDS.pop()
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            pass
        try:
            os.close(fd)
        except OSError:
            pass


def _disk_margin(cfg, f, b):
    """finder.disk_margin_gib (default 30); a configured resources section raises it
    to its disk reserve, matching the Rust finder."""
    margin = float(f["disk_margin_gib"])
    explicit = isinstance(cfg.get("finder"), dict) and cfg["finder"].get("disk_margin_gib") is not None
    if isinstance(cfg.get("resources"), dict) and not explicit:
        from locaility import resources
        margin = max(margin, resources.reserve_gib(resources.from_config(cfg)["disk"], b["disk_free_gib"]))
    return margin


def machine(cfg, now=None, max_gb=None):
    """Budgets, slots and quiet-hours state for this machine. Uses cli.detect_info, so
    LOCAILITY_HARDWARE_JSON swaps in a saved detect result (tests, remote planning)."""
    info = cli.detect_info()
    profile = info.get("profile") or "cpu"
    b = hardware.budgets(info, profile)
    f = finder_cfg(cfg)
    now = now or datetime.now().astimezone()
    runtime_name = planner.PROFILE_RUNTIME.get(profile, "llamacpp")
    return {
        "hub": runtime.hf_hub_dir(),
        "profile": profile,
        "memory_budget_gib": b["memory_budget_gib"],
        "disk_free_gib": b["disk_free_gib"],
        "ram_free_gib": (info.get("ram_available_bytes") or 0) / GIB,
        "slots": _finder_slots(cfg, b["memory_budget_gib"], max_gb),
        "kv_factor": planner.KV_FACTOR.get(runtime_name, 1.0),
        "quiet_hours": f["quiet_hours"],
        "inside_quiet": in_window(now, f["quiet_hours"]),
        "large_download_gib": float(f["large_download_gib"]),
        "disk_margin_gib": _disk_margin(cfg, f, b),
        "usable_disk_gib": max(0.0, b["disk_free_gib"] - _disk_margin(cfg, f, b)),
        "download_running": download_lock_held(),
        "local_time": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S+00:00"),
    }


def _finder_slots(cfg, budget_gib, max_gb):
    """Configured slots; with none configured, one general slot sized to the memory budget
    (never unbounded). --max-gb replaces every slot budget."""
    found = slots.slot_list(cfg) if cfg.get("slots") else [
        {"name": "slot1", "role": "general", "memory_gib": round(budget_gib, 1), "max_concurrency": 1}]
    if max_gb is not None:
        found = [dict(x, memory_gib=float(max_gb)) for x in found]
    # Report the same slot fields as the Rust finder status.
    return [{"name": x.get("name"), "role": x.get("role"), "memory_gib": x.get("memory_gib"),
             "max_concurrency": x.get("max_concurrency", 1)} for x in found]


def fmt_gib(x):
    return "%.1f" % float(x or 0)
