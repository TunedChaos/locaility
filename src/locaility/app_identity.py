# src/locaility/app_identity.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Software identity lookup and caching for app_guard (issue #37).

Pure standard-library parity with gateway/src/app_identity.rs. Prevents false
positives such as matching Linux's ``systemd-resolve`` to ``davinci-resolve``
or ``obsidian`` to ``obs``, and automatically resolves software names, versions,
and categories from OS reference materials (.desktop files, macOS Info.plist,
pacman/dpkg/rpm package databases) with a persistent disk cache keyed by
``(exe_path, mtime_ns, size)``. Python 3.9+ compatible.
"""
import json
import os
import plistlib
import re
import shlex
import subprocess
from dataclasses import dataclass, field
from typing import Dict, List, Optional, Sequence, Tuple

DAEMON_PREFIXES: Tuple[str, ...] = (
    "systemd-",
    "kworker",
    "dbus-",
    "gvfs-",
    "xdg-",
    "polkit",
    "pipewire",
    "wireplumber",
    "pulseaudio",
)
SYSTEM_PATH_MARKERS: Tuple[str, ...] = (
    "/lib/systemd/",
    "/usr/lib/systemd/",
    "/usr/libexec/systemd/",
)
MEDIA_CATEGORIES = frozenset({
    "audiovideo",
    "video",
    "graphics",
    "3dgraphics",
    "game",
    "photography",
    "recorder",
    "2dgraphics",
    "vectorgraphics",
    "rastergraphics",
})
SYSTEM_PACKAGES = frozenset({
    "systemd",
    "dbus",
    "polkit",
    "networkmanager",
    "openssh",
})
IGNORED_DESKTOP_VERSIONS = frozenset({"1.0", "1.1", "1.2", "1.4", "1.5"})
SHELL_WRAPPERS = frozenset({"env", "sh", "bash", "dash", "zsh"})
BOUNDARY_CHARS = "abcdefghijklmnopqrstuvwxyz0123456789_"
CACHE_MAX_ENTRIES = 512
_PKG_ENV = "LOCAILITY_DISABLE_PKG_LOOKUP"


def _opt_str(value: object) -> Optional[str]:
    if value is None:
        return None
    text = str(value).strip()
    return text or None


def _base_name(path: str) -> str:
    """Return the final path component, handling '/' and '\\' on any OS."""
    return path.replace("\\", "/").rsplit("/", 1)[-1]


def _file_signature(exe_path: str) -> Optional[Tuple[int, int]]:
    try:
        st = os.stat(exe_path)
    except OSError:
        return None
    return (int(st.st_mtime_ns), int(st.st_size))


@dataclass
class SoftwareIdentity:
    """Resolved metadata for one executable on disk."""

    exe_path: str
    mtime_ns: int = 0
    size: int = 0
    app_name: Optional[str] = None
    package: Optional[str] = None
    version: Optional[str] = None
    summary: Optional[str] = None
    categories: List[str] = field(default_factory=list)
    source: str = "none"
    is_system_service: bool = False

    def to_dict(self) -> Dict[str, object]:
        return {
            "exe_path": self.exe_path,
            "mtime_ns": int(self.mtime_ns),
            "size": int(self.size),
            "app_name": self.app_name,
            "package": self.package,
            "version": self.version,
            "summary": self.summary,
            "categories": list(self.categories),
            "source": self.source,
            "is_system_service": bool(self.is_system_service),
        }

    @staticmethod
    def from_dict(data: Dict[str, object]) -> "SoftwareIdentity":
        raw_cats = data.get("categories")
        if not isinstance(raw_cats, (list, tuple)):
            raw_cats = []
        return SoftwareIdentity(
            exe_path=str(data.get("exe_path") or ""),
            mtime_ns=int(data.get("mtime_ns") or 0),
            size=int(data.get("size") or 0),
            app_name=_opt_str(data.get("app_name")),
            package=_opt_str(data.get("package")),
            version=_opt_str(data.get("version")),
            summary=_opt_str(data.get("summary")),
            categories=[str(c).lower() for c in raw_cats if c],
            source=str(data.get("source") or "none"),
            is_system_service=bool(data.get("is_system_service")),
        )


def is_system_daemon_name(proc_name: str) -> bool:
    if not proc_name:
        return False
    lowered = proc_name.strip().lower()
    return any(lowered.startswith(prefix) for prefix in DAEMON_PREFIXES)


def is_system_service_path(exe_path: str) -> bool:
    if not exe_path:
        return False
    normalized = exe_path.replace("\\", "/")
    if any(marker in normalized for marker in SYSTEM_PATH_MARKERS):
        return True
    if normalized.startswith("/sbin/") or normalized.startswith("/usr/sbin/"):
        return True
    return _base_name(normalized).startswith("systemd-")


def matches_process_name(proc_name: str, pattern: str) -> bool:
    """Match a process name on exact equality or prefix + delimiter/digit."""
    name = (proc_name or "").strip().lower()
    if name.endswith(".exe"):
        name = name[:-4]
    target = (pattern or "").strip().lower()
    if not name or not target or is_system_daemon_name(name):
        return False
    if name == target:
        return True
    if not name.startswith(target):
        return False
    tail = name[len(target):]
    if not tail:
        return False
    ch = tail[0]
    return ch in "-_." or ch.isdigit()


def _contains_token(haystack: str, needle: str) -> bool:
    if not haystack or not needle:
        return False
    expr = (
        r"(?<![" + BOUNDARY_CHARS + r"])"
        + re.escape(needle.lower())
        + r"(?![" + BOUNDARY_CHARS + r"])"
    )
    return re.search(expr, haystack) is not None


def identity_allows_profile(
    identity: SoftwareIdentity,
    profile_name: str,
    match_names: Sequence[str],
) -> bool:
    if identity.is_system_service or not profile_name:
        return False
    if identity.source == "none":
        return True
    parts = [identity.app_name, identity.package, identity.summary]
    haystack = " ".join(p for p in parts if p).lower()
    if _contains_token(haystack, profile_name):
        return True
    for extra in match_names:
        if extra and _contains_token(haystack, extra):
            return True
    if {c.lower() for c in identity.categories} & MEDIA_CATEGORIES:
        return True
    if identity.app_name is None and identity.package is None:
        return True
    return False


def _extract_exec_command(value: str) -> Optional[str]:
    try:
        tokens = shlex.split(value, comments=False, posix=(os.name != "nt"))
    except ValueError:
        tokens = value.split()
    for token in tokens:
        if not token:
            continue
        cleaned = token.strip('"\'')
        if not cleaned or cleaned.startswith("%") or cleaned.startswith("-"):
            continue
        base = _base_name(cleaned).lower()
        if base in SHELL_WRAPPERS:
            continue
        if "=" in _base_name(cleaned):
            continue
        return cleaned
    return None


def _exec_matches(exec_cmd: Optional[str], target_exe: str, target_base: str) -> bool:
    if not exec_cmd:
        return False
    if exec_cmd == target_exe:
        return True
    return _base_name(exec_cmd).lower() == target_base.lower()


def parse_desktop_file(
    path: str,
    target_exe: str,
    target_base: str,
) -> Optional[SoftwareIdentity]:
    if not path or not os.path.isfile(path):
        return None
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            lines = handle.readlines()
    except OSError:
        return None
    in_entry = False
    exec_cmd: Optional[str] = None
    app_name: Optional[str] = None
    summary: Optional[str] = None
    categories: List[str] = []
    version: Optional[str] = None
    for raw in lines:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            in_entry = line == "[Desktop Entry]"
            continue
        if not in_entry or "=" not in line:
            continue
        key, value = line.split("=", 1)
        key = key.strip()
        value = value.strip()
        if not value:
            continue
        if key == "Exec" and exec_cmd is None:
            exec_cmd = _extract_exec_command(value)
        elif key == "Name" and app_name is None:
            app_name = value
        elif key == "Comment" and summary is None:
            summary = value
        elif key == "Categories" and not categories:
            categories = [c.strip().lower() for c in value.split(";") if c.strip()]
        elif key == "X-AppImage-Version":
            version = value
        elif key == "Version" and version is None and value not in IGNORED_DESKTOP_VERSIONS:
            version = value
    if not _exec_matches(exec_cmd, target_exe, target_base):
        return None
    sig = _file_signature(target_exe) or (0, 0)
    return SoftwareIdentity(
        exe_path=target_exe,
        mtime_ns=sig[0],
        size=sig[1],
        app_name=app_name,
        version=version,
        summary=summary,
        categories=categories,
        source="desktop",
    )


def _default_desktop_dirs() -> List[str]:
    dirs: List[str] = []
    xdg = os.environ.get("XDG_DATA_DIRS", "")
    for entry in xdg.split(os.pathsep):
        if entry:
            dirs.append(os.path.join(entry, "applications"))
    home = os.environ.get("HOME", "")
    if home:
        dirs.append(os.path.join(home, ".local", "share", "applications"))
    dirs.append("/usr/local/share/applications")
    dirs.append("/usr/share/applications")
    return dirs


def _lookup_desktop(exe_path: str, desktop_dirs: Sequence[str]) -> Optional[SoftwareIdentity]:
    target_base = _base_name(exe_path)
    for directory in desktop_dirs:
        try:
            entries = sorted(os.listdir(directory))
        except OSError:
            continue
        for entry in entries:
            if not entry.endswith(".desktop"):
                continue
            found = parse_desktop_file(
                os.path.join(directory, entry), exe_path, target_base
            )
            if found is not None:
                return found
    return None


def parse_macos_plist(exe_path: str) -> Optional[SoftwareIdentity]:
    # Normalize backslashes so Windows paths (e.g. C:\...) match the marker.
    norm = exe_path.replace("\\", "/")
    marker = ".app/Contents/MacOS/"
    idx = norm.find(marker)
    if idx < 0:
        return None
    app_root = exe_path[: idx + len(".app")]
    plist_path = os.path.join(app_root, "Contents", "Info.plist")
    try:
        with open(plist_path, "rb") as handle:
            data = plistlib.load(handle)
    except (OSError, ValueError, plistlib.InvalidFileException):
        return None
    if not isinstance(data, dict):
        return None
    sig = _file_signature(exe_path) or (0, 0)
    return SoftwareIdentity(
        exe_path=exe_path,
        mtime_ns=sig[0],
        size=sig[1],
        app_name=_opt_str(data.get("CFBundleName")),
        package=_opt_str(data.get("CFBundleIdentifier")),
        version=_opt_str(data.get("CFBundleShortVersionString")),
        source="plist",
    )


def _run_cmd(args: Sequence[str]) -> Optional[str]:
    try:
        proc = subprocess.run(
            list(args),
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            timeout=2.0,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if proc.returncode != 0:
        return None
    return proc.stdout.decode("utf-8", "replace")


def _is_system_package(package: str, summary: Optional[str], exe_path: str) -> bool:
    lower_pkg = package.lower()
    if lower_pkg in SYSTEM_PACKAGES or lower_pkg.startswith("systemd-"):
        return True
    if summary and "system and service manager" in summary.lower():
        return True
    return is_system_service_path(exe_path)


def _parse_field_lines(output: str, key: str) -> Optional[str]:
    for line in output.splitlines():
        if ":" not in line:
            continue
        k, v = line.split(":", 1)
        if k.strip() != key:
            continue
        value = v.strip()
        if value:
            return value
    return None


def _pacman_query(exe_path: str) -> Optional[Tuple[str, str, Optional[str], Optional[str], bool]]:
    raw = _run_cmd(("pacman", "-Qoq", exe_path))
    if not raw:
        return None
    package = raw.strip().splitlines()[0].strip() if raw.strip() else ""
    if not package:
        return None
    info = _run_cmd(("pacman", "-Qi", package)) or ""
    version = _parse_field_lines(info, "Version")
    summary = _parse_field_lines(info, "Description")
    return ("pacman", package, version, summary, _is_system_package(package, summary, exe_path))


def _dpkg_query(exe_path: str) -> Optional[Tuple[str, str, Optional[str], Optional[str], bool]]:
    raw = _run_cmd(("dpkg", "-S", exe_path))
    if not raw:
        return None
    first = raw.splitlines()[0]
    if ": " not in first:
        return None
    package = first.split(": ", 1)[0].split()[0].strip()
    if not package:
        return None
    info = _run_cmd(("dpkg-query", "-W", "-f=${Version}\n${binary:Summary}\n", package)) or ""
    lines = info.splitlines()
    version = lines[0].strip() if len(lines) > 0 and lines[0].strip() else None
    summary = lines[1].strip() if len(lines) > 1 and lines[1].strip() else None
    return ("dpkg", package, version, summary, _is_system_package(package, summary, exe_path))


def _rpm_query(exe_path: str) -> Optional[Tuple[str, str, Optional[str], Optional[str], bool]]:
    raw = _run_cmd(("rpm", "-qf", "--qf", "%{NAME}\t%{VERSION}-%{RELEASE}\t%{SUMMARY}\n", exe_path))
    if not raw:
        return None
    parts = raw.splitlines()[0].split("\t")
    package = parts[0].strip() if parts else ""
    if not package:
        return None
    raw_ver = parts[1].strip() if len(parts) > 1 else ""
    version = raw_ver if raw_ver and raw_ver != "(none)" else None
    summary = parts[2].strip() if len(parts) > 2 and parts[2].strip() else None
    return ("rpm", package, version, summary, _is_system_package(package, summary, exe_path))


def _query_package_manager(
    exe_path: str,
) -> Optional[Tuple[str, str, Optional[str], Optional[str], bool]]:
    if os.environ.get(_PKG_ENV) == "1":
        return None
    return _pacman_query(exe_path) or _dpkg_query(exe_path) or _rpm_query(exe_path)


class IdentityCache:
    """Disk-backed cache of executable identities keyed by (exe_path, mtime_ns, size)."""

    def __init__(self, state_dir: str) -> None:
        self._cache_path = os.path.join(state_dir, "app-identity-cache.json")
        self._entries: Dict[str, SoftwareIdentity] = {}
        try:
            with open(self._cache_path, "r", encoding="utf-8") as handle:
                raw = json.load(handle)
        except (OSError, ValueError, TypeError):
            raw = None
        if isinstance(raw, dict):
            for key, val in raw.items():
                if isinstance(key, str) and isinstance(val, dict):
                    self._entries[key] = SoftwareIdentity.from_dict(val)

    @classmethod
    def open(cls, state_dir: str) -> "IdentityCache":
        return cls(state_dir)

    def lookup(self, exe_path: str) -> Optional[SoftwareIdentity]:
        return self.lookup_with_desktop_dirs(exe_path, _default_desktop_dirs())

    def lookup_with_desktop_dirs(
        self,
        exe_path: str,
        desktop_dirs: Sequence[str],
    ) -> Optional[SoftwareIdentity]:
        if not exe_path:
            return None
        sig = _file_signature(exe_path)
        if sig is None:
            if not is_system_service_path(exe_path):
                return None
            return SoftwareIdentity(
                exe_path=exe_path,
                source="path",
                categories=["system"],
                is_system_service=True,
            )
        mtime_ns, size = sig
        cached = self._entries.get(exe_path)
        if cached is not None and cached.mtime_ns == mtime_ns and cached.size == size:
            return cached

        resolved = _lookup_desktop(exe_path, desktop_dirs) or parse_macos_plist(exe_path)
        if resolved is None:
            source = "path" if is_system_service_path(exe_path) else "none"
            resolved = SoftwareIdentity(
                exe_path=exe_path, mtime_ns=mtime_ns, size=size, source=source
            )
        resolved.mtime_ns = mtime_ns
        resolved.size = size
        if is_system_service_path(exe_path):
            resolved.is_system_service = True
            if "system" not in resolved.categories:
                resolved.categories.append("system")
        pkg = _query_package_manager(exe_path)
        if pkg is not None:
            pkg_source, pkg_name, pkg_ver, pkg_sum, pkg_service = pkg
            if resolved.source in ("none", "path"):
                resolved.source = pkg_source
            if resolved.package is None:
                resolved.package = pkg_name
            if resolved.version is None:
                resolved.version = pkg_ver
            if resolved.summary is None:
                resolved.summary = pkg_sum
            if pkg_service:
                resolved.is_system_service = True

        if len(self._entries) >= CACHE_MAX_ENTRIES and exe_path not in self._entries:
            evict_key = next(iter(self._entries))
            del self._entries[evict_key]
        self._entries[exe_path] = resolved
        self._save()
        return resolved

    def _save(self) -> None:
        parent = os.path.dirname(self._cache_path)
        try:
            if parent:
                os.makedirs(parent, exist_ok=True)
            payload = {k: v.to_dict() for k, v in self._entries.items()}
            tmp_path = "%s.tmp.%d" % (self._cache_path, os.getpid())
            with open(tmp_path, "w", encoding="utf-8") as handle:
                json.dump(payload, handle, indent=2, sort_keys=True)
                handle.write("\n")
            os.replace(tmp_path, self._cache_path)
        except OSError:
            pass
