# src/locaility/hardware.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Hardware detection and model profile selection.

Parser functions are pure: they take strings and return data. Probe
functions run commands but never raise; on any error they return empty
results. Standard library only, Python 3.9+ compatible.
"""

import glob
import json
import os
import platform
import shutil
import subprocess
import sys
from typing import Any, Dict, List, Optional, Tuple

MIB = 1024 * 1024
GIB = 1024 * 1024 * 1024
MIN_DISCRETE_VRAM_BYTES = 1 * GIB
MIN_SINGLE_GPU_VRAM_MIB = 4 * 1024  # 4 GiB needed for "llamacpp-single"
COMMAND_TIMEOUT_S = 10

# GPU vendors that count toward a llama.cpp style local setup.
_ACCEL_VENDORS = ("nvidia", "amd")


# ---------------------------------------------------------------------------
# Pure parsers
# ---------------------------------------------------------------------------

def parse_nvidia_smi(text: str) -> List[Dict[str, Any]]:
    """Parse ``nvidia-smi --query-gpu=index,name,memory.total,memory.free
    --format=csv,noheader,nounits`` output into GPU dicts.

    Blank or malformed lines are skipped.
    """
    gpus: List[Dict[str, Any]] = []
    for raw in (text or "").splitlines():
        line = raw.strip()
        if not line:
            continue
        # Allow commas inside the GPU name: index is first, the two memory
        # values are last, everything between them is the name.
        parts = [part.strip() for part in line.split(",")]
        if len(parts) < 4:
            continue
        try:
            index = int(parts[0])
            total = int(parts[-2])
            free = int(parts[-1])
        except ValueError:
            continue
        name = ",".join(parts[1:-2]).strip()
        if not name:
            continue
        gpus.append({
            "vendor": "nvidia",
            "index": index,
            "name": name,
            "vram_total_mib": total,
            "vram_free_mib": free,
        })
    return gpus


def parse_rocm_smi_json(text: str) -> List[Dict[str, Any]]:
    """Parse ``rocm-smi --showproductname --showmeminfo vram --json`` output.

    The JSON object is keyed ``"card0"``, ``"card1"`` and so on. Cards with
    less than 1 GiB of total VRAM (integrated graphics) are skipped. Invalid
    JSON yields an empty list.
    """
    try:
        data = json.loads(text)
    except (TypeError, ValueError):
        return []
    if not isinstance(data, dict):
        return []

    gpus: List[Dict[str, Any]] = []
    for key, card in data.items():
        if not isinstance(card, dict):
            continue
        index = _card_index(key)
        if index is None:
            continue
        total_b = _to_int(card.get("VRAM Total Memory (B)"))
        if total_b is None or total_b < MIN_DISCRETE_VRAM_BYTES:
            continue
        used_b = _to_int(card.get("VRAM Total Used Memory (B)")) or 0
        name = card.get("Card Series") or card.get("Card series") or "AMD GPU"
        gpus.append({
            "vendor": "amd",
            "index": index,
            "name": str(name).strip(),
            "vram_total_mib": _mib(total_b),
            "vram_free_mib": _mib(max(0, total_b - used_b)),
        })
    gpus.sort(key=lambda gpu: gpu["index"])
    return gpus


def parse_amd_sysfs(
    entries: List[Tuple[str, str, str, str]],
) -> List[Dict[str, Any]]:
    """Parse sysfs AMD GPU entries into GPU dicts.

    Each entry is a tuple ``(card_name, total_bytes_str, used_bytes_str,
    product_name_or_empty)``. Cards with less than 1 GiB of total VRAM are
    skipped; the name defaults to ``"AMD GPU"`` when empty.
    """
    gpus: List[Dict[str, Any]] = []
    for card_name, total_str, used_str, product in entries or []:
        index = _card_index(str(card_name))
        if index is None:
            continue
        total_b = _to_int(total_str)
        if total_b is None or total_b < MIN_DISCRETE_VRAM_BYTES:
            continue
        used_b = _to_int(used_str) or 0
        name = (product or "").strip() or "AMD GPU"
        gpus.append({
            "vendor": "amd",
            "index": index,
            "name": name,
            "vram_total_mib": _mib(total_b),
            "vram_free_mib": _mib(max(0, total_b - used_b)),
        })
    gpus.sort(key=lambda gpu: gpu["index"])
    return gpus


def parse_macos(
    memsize_text: str,
    chip_text: str,
    gpu_fraction: float = 0.75,
) -> Optional[Dict[str, Any]]:
    """Build the unified-memory GPU entry for Apple Silicon Macs.

    ``memsize_text`` is the output of ``sysctl -n hw.memsize`` (bytes) and
    ``chip_text`` the output of ``sysctl -n machdep.cpu.brand_string``.
    Returns None when the chip is not Apple Silicon.
    """
    chip = (chip_text or "").strip()
    if not chip.startswith("Apple"):
        return None
    memsize_b = _to_int(memsize_text)
    if memsize_b is None:
        return None
    total_mib = int(memsize_b * gpu_fraction / MIB)
    return {
        "vendor": "apple",
        "index": 0,
        "name": chip,
        "vram_total_mib": total_mib,
        "vram_free_mib": total_mib,
        "unified": True,
    }


def parse_meminfo(text: str) -> Tuple[int, int]:
    """Parse ``/proc/meminfo`` content into ``(total_bytes, available_bytes)``.

    Values are reported in kB. Missing values yield 0.
    """
    totals: Dict[str, int] = {}
    for raw in (text or "").splitlines():
        key, sep, rest = raw.partition(":")
        if not sep:
            continue
        value = _to_int(rest.strip().split()[0] if rest.strip() else "")
        if value is not None:
            totals[key.strip()] = value
    total_bytes = totals.get("MemTotal", 0) * 1024
    available_bytes = totals.get("MemAvailable", 0) * 1024
    return total_bytes, available_bytes


# ---------------------------------------------------------------------------
# Profile selection and budgeting
# ---------------------------------------------------------------------------

def choose_profile(info: Dict[str, Any]) -> Tuple[str, List[str]]:
    """Pick a runtime profile from detected hardware.

    ``info`` needs ``os``, ``arch``, ``gpus`` (list of GPU dicts) and
    ``ram_total_bytes``. Returns ``(profile_name, reasons)`` where reasons
    are short human readable strings explaining the choice.
    """
    gpus = info.get("gpus") or []
    ram_gib = _gib_from_bytes(info.get("ram_total_bytes") or 0)

    apple_gpus = [gpu for gpu in gpus if gpu.get("vendor") == "apple"]
    accel_gpus = [
        gpu for gpu in gpus if gpu.get("vendor") in _ACCEL_VENDORS
    ]

    if apple_gpus:
        return "mlx-apple", [
            "Apple Silicon detected",
            "unified memory suits MLX",
        ]

    if len(accel_gpus) >= 2:
        return "multi-gpu", [
            "{} discrete GPUs detected".format(len(accel_gpus)),
            "tensor parallel layout can use all of them",
        ]

    if len(accel_gpus) == 1:
        gpu = accel_gpus[0]
        vram_mib = gpu.get("vram_total_mib") or 0
        if vram_mib >= MIN_SINGLE_GPU_VRAM_MIB:
            return "llamacpp-single", [
                "single {} GPU with {} MiB VRAM".format(
                    gpu.get("name", "accelerator"), vram_mib
                ),
                "llama.cpp single GPU layout",
            ]
        return "cpu", [
            "GPU {} has only {} MiB VRAM".format(
                gpu.get("name", "accelerator"), vram_mib
            ),
            "below the 4 GiB threshold for GPU offload",
        ]

    return "cpu", [
        "no discrete GPU detected",
        "falling back to CPU with {:.1f} GiB RAM".format(ram_gib),
    ]


def budgets(
    info: Dict[str, Any],
    profile: str,
    headroom_fraction: float = 0.15,
    min_headroom_gib: float = 2.0,
    disk_reserve_fraction: float = 0.10,
    min_disk_reserve_gib: float = 20.0,
) -> Dict[str, Any]:
    """Compute memory and disk budgets in GiB for a profile.

    ``info`` needs ``gpus``, ``ram_total_bytes`` and ``disk_free_bytes``.
    Returns float GiB values plus the GPU count.
    """
    gpus = info.get("gpus") or []
    accel_gpus = [
        gpu for gpu in gpus if gpu.get("vendor") in _ACCEL_VENDORS
    ]

    if profile == "multi-gpu":
        memory_total_gib = sum(
            _gib_from_mib(gpu.get("vram_total_mib") or 0)
            for gpu in accel_gpus
        )
    elif profile in ("llamacpp-single", "mlx-apple"):
        largest = max(
            (_gib_from_mib(gpu.get("vram_total_mib") or 0) for gpu in gpus),
            default=0.0,
        )
        memory_total_gib = largest
    else:  # "cpu" and anything unknown
        memory_total_gib = _gib_from_bytes(info.get("ram_total_bytes") or 0)

    # Configured reserves apply unless the caller passed explicit fractions.
    if (headroom_fraction, min_headroom_gib) == (0.15, 2.0):
        from locaility import resources
        res = resources.load()
        reserve = res["ram"] if profile == "cpu" else res["vram"]
        headroom_gib = resources.reserve_gib(reserve, memory_total_gib)
    else:
        headroom_gib = max(
            memory_total_gib * headroom_fraction,
            min_headroom_gib,
        )
    headroom_gib = min(headroom_gib, memory_total_gib)
    memory_budget_gib = memory_total_gib - headroom_gib

    disk_free_gib = _gib_from_bytes(info.get("disk_free_bytes") or 0)
    if (disk_reserve_fraction, min_disk_reserve_gib) == (0.10, 20.0):
        from locaility import resources
        disk_reserve_gib = resources.reserve_gib(resources.load()["disk"], disk_free_gib)
    else:
        disk_reserve_gib = max(
            disk_free_gib * disk_reserve_fraction,
            min_disk_reserve_gib,
        )
    disk_budget_gib = max(0.0, disk_free_gib - disk_reserve_gib)

    return {
        "memory_total_gib": memory_total_gib,
        "headroom_gib": headroom_gib,
        "memory_budget_gib": memory_budget_gib,
        "disk_free_gib": disk_free_gib,
        "disk_reserve_gib": disk_reserve_gib,
        "disk_budget_gib": disk_budget_gib,
        "gpu_count": len(accel_gpus),
    }


# ---------------------------------------------------------------------------
# Probes (never raise; errors degrade to empty results)
# ---------------------------------------------------------------------------

def _run_command(argv: List[str]) -> str:
    """Run a command and return stdout, or an empty string on any error."""
    try:
        result = subprocess.run(
            argv,
            capture_output=True,
            text=True,
            timeout=COMMAND_TIMEOUT_S,
        )
    except Exception:
        return ""
    if result.returncode != 0:
        return ""
    return result.stdout


def _which(name: str) -> Optional[str]:
    """Return the path to an executable on PATH, or None."""
    try:
        found = shutil.which(name)
    except Exception:
        return None
    return found


def _read_file(path: str) -> str:
    """Read a file as text, returning an empty string on any error."""
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            return handle.read()
    except OSError:
        return ""


def _detect_cpu_name(os_name: str) -> str:
    """Best effort CPU model name for the current platform."""
    if os_name == "linux":
        for raw in _read_file("/proc/cpuinfo").splitlines():
            if raw.startswith("model name"):
                _, _, value = raw.partition(":")
                value = value.strip()
                if value:
                    return value
        return ""
    if os_name == "darwin":
        return _run_command(
            ["sysctl", "-n", "machdep.cpu.brand_string"]
        ).strip()
    try:
        return (platform.processor() or "").strip()
    except Exception:
        return ""


def _detect_ram(os_name: str) -> Tuple[int, int]:
    """Return ``(total_bytes, available_bytes)`` for the current platform."""
    if os_name == "linux":
        return parse_meminfo(_read_file("/proc/meminfo"))
    if os_name == "darwin":
        memsize = _to_int(
            _run_command(["sysctl", "-n", "hw.memsize"])
        )
        return (memsize or 0), 0  # available memory is unknown on macOS
    return 0, 0


def _detect_nvidia() -> List[Dict[str, Any]]:
    text = _run_command([
        "nvidia-smi",
        "--query-gpu=index,name,memory.total,memory.free",
        "--format=csv,noheader,nounits",
    ])
    return parse_nvidia_smi(text)


def _detect_rocm() -> List[Dict[str, Any]]:
    text = _run_command([
        "rocm-smi", "--showproductname", "--showmeminfo", "vram", "--json",
    ])
    return parse_rocm_smi_json(text)


def _detect_amd_sysfs() -> List[Dict[str, Any]]:
    entries: List[Tuple[str, str, str, str]] = []
    for card_dir in sorted(glob.glob("/sys/class/drm/card*")):
        base = os.path.basename(card_dir)
        if not base.startswith("card"):
            continue
        device_dir = os.path.join(card_dir, "device")
        total_path = os.path.join(device_dir, "mem_info_vram_total")
        used_path = os.path.join(device_dir, "mem_info_vram_used")
        product_path = os.path.join(device_dir, "product_name")
        total_text = _read_file(total_path)
        if not total_text.strip():
            continue
        used_text = _read_file(used_path)
        product = _read_file(product_path).strip()
        entries.append((base, total_text.strip(), used_text.strip(), product))
    return parse_amd_sysfs(entries)


def _detect_macos_gpus() -> List[Dict[str, Any]]:
    memsize = _run_command(["sysctl", "-n", "hw.memsize"])
    chip = _run_command(["sysctl", "-n", "machdep.cpu.brand_string"])
    gpu = parse_macos(memsize, chip)
    return [gpu] if gpu else []


def _detect_gpus(os_name: str) -> List[Dict[str, Any]]:
    """Detect GPUs. Never raises; returns an empty list on failure."""
    if _which("nvidia-smi"):
        return _detect_nvidia()
    if _which("rocm-smi"):
        return _detect_rocm()
    if os_name == "linux":
        return _detect_amd_sysfs()
    if os_name == "darwin":
        return _detect_macos_gpus()
    return []


def _detect_disk_free(models_dir: Optional[str]) -> Tuple[int, Optional[str]]:
    """Free bytes on the filesystem holding ``models_dir`` (or the home
    directory), walking up to an existing parent. Returns ``(bytes, dir)``.
    """
    start = models_dir or os.path.expanduser("~")
    path = os.path.abspath(start)
    while path and not os.path.exists(path):
        parent = os.path.dirname(path)
        if parent == path:
            break
        path = parent
    try:
        usage = shutil.disk_usage(path)
    except OSError:
        return 0, None
    return usage.free, path


# ---------------------------------------------------------------------------
# Detection entry point
# ---------------------------------------------------------------------------

def detect(models_dir: Optional[str] = None) -> Dict[str, Any]:
    """Detect the local machine and choose a profile. Never raises."""
    fixture = os.environ.get("LOCAILITY_HARDWARE_JSON", "").strip()
    if fixture:  # test/override hook, same as the Rust hardware module
        with open(fixture, encoding="utf-8") as fh:
            info = json.load(fh)
        gpus = info.get("gpus") or []
        info["gpus"] = gpus
        info["gpu_count"] = sum(1 for g in gpus if g.get("vendor") in ("nvidia", "amd"))
        if not info.get("profile"):
            profile, reasons = choose_profile(info)
            info["profile"], info["reasons"] = profile, reasons
        return info
    os_name = platform.system().lower()
    arch = platform.machine()
    cpu = _detect_cpu_name(os_name)
    try:
        cpu_count = os.cpu_count() or 0
    except Exception:
        cpu_count = 0
    ram_total, ram_available = _detect_ram(os_name)
    gpus = _detect_gpus(os_name)
    disk_free_bytes, resolved_dir = _detect_disk_free(models_dir)

    info: Dict[str, Any] = {
        "os": os_name,
        "arch": arch,
        "cpu": cpu,
        "cpu_count": cpu_count,
        "ram_total_bytes": ram_total,
        "ram_available_bytes": ram_available,
        "gpus": gpus,
        "disk_free_bytes": disk_free_bytes,
    }
    profile, reasons = choose_profile(info)

    return {
        "os": os_name,
        "arch": arch,
        "cpu": cpu,
        "cpu_count": cpu_count,
        "ram_total_bytes": ram_total,
        "ram_available_bytes": ram_available,
        "gpus": gpus,
        "gpu_count": len([
            g for g in gpus if g.get("vendor") in _ACCEL_VENDORS
        ]),
        "disk_free_bytes": disk_free_bytes,
        "models_dir": resolved_dir if models_dir is None else models_dir,
        "profile": profile,
        "reasons": reasons,
    }


# Cached hardware profile (issue #27): the gateway and scheduler read this once
# at startup to resolve each slot's default device, and re-reading it should not
# re-run the GPU probes. Mirrors gateway/src/hardware.rs cached_profile().
_PROFILE_CACHE = None


def cached_profile():
    """The detected hardware profile string, computed once and cached for the
    life of the process. Never raises; returns "" on any detection failure."""
    global _PROFILE_CACHE
    if _PROFILE_CACHE is None:
        try:
            _PROFILE_CACHE = str(detect().get("profile") or "")
        except Exception:
            _PROFILE_CACHE = ""
    return _PROFILE_CACHE


def main(argv: Optional[List[str]] = None) -> int:
    """Print ``detect()`` plus ``budgets()`` as JSON."""
    argv = list(sys.argv[1:] if argv is None else argv)
    models_dir = argv[0] if argv else None
    info = detect(models_dir)
    profile = info["profile"]
    report = {
        "detect": info,
        "budgets": budgets(info, profile),
    }
    print(json.dumps(report, indent=2))
    return 0


# ---------------------------------------------------------------------------
# Small helpers
# ---------------------------------------------------------------------------

def _to_int(value: Any) -> Optional[int]:
    """Parse an int from a string or number, returning None on failure."""
    if value is None:
        return None
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, float):
        return int(value)
    text = str(value).strip()
    if not text:
        return None
    try:
        return int(text)
    except ValueError:
        pass
    try:
        return int(float(text))
    except ValueError:
        return None


def _card_index(card_name: str) -> Optional[int]:
    """Extract the numeric index from a ``card0``-style name."""
    text = (card_name or "").strip()
    if not text.startswith("card"):
        return None
    digits = text[len("card"):].strip()
    try:
        return int(digits)
    except ValueError:
        return None


def _mib(nbytes: int) -> int:
    return int(nbytes / MIB)


def _gib_from_bytes(nbytes: Any) -> float:
    value = _to_int(nbytes)
    if value is None:
        return 0.0
    return value / GIB


def _gib_from_mib(mib: Any) -> float:
    value = _to_int(mib)
    if value is None:
        return 0.0
    return value / 1024.0


if __name__ == "__main__":
    raise SystemExit(main())