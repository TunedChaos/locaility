# src/locaility/rules_render.py
"""Render, apply and remove the managed locaility rules block.

The managed block is delimited by HTML comment markers so installers can
insert, replace and remove it inside user files without touching anything
else. All functions work on plain strings; file helpers follow symlinks,
back up before writing and write atomically. Standard library only,
Python 3.9+ compatible.
"""

import datetime
import difflib
import os
import re
import shutil
import tempfile
from typing import Any, Dict, List, Optional

BEGIN = ("<!-- BEGIN locaility rules "
         "(managed block: edit rules/local-first.md in the kit and "
         "re-run the installer) -->")
END = "<!-- END locaility rules -->"
MDC_FRONT_MATTER = "---\ndescription: Local-first AI rules\nalwaysApply: true\n---\n\n"

# Iteration levels: how far local models go before a cloud model is used.
LEVELS = ("single", "iterate", "local-only")
DEFAULT_LEVEL = "iterate"
DEFAULT_MAX_ROUNDS = 5
# Cloud-to-local send-backs for the iterate level; 0 disables them.
DEFAULT_MAX_SEND_BACKS = 3

BACKUP_SUFFIX = ".locaility-bak-"
TIMESTAMP_FORMAT = "%Y%m%d-%H%M%S"


class BlockError(Exception):
    """Raised when the managed block markers are missing or malformed."""


_LEVEL_ALIASES = {"1": "single", "2": "iterate", "3": "local-only"}
_LEVEL_BEGIN = re.compile(r"^<!--\s*level:([A-Za-z-]+)\s*-->$")
_LEVEL_END = re.compile(r"^<!--\s*/level\s*-->$")


def normalize_level(value):
    """Return the canonical iteration level id for ``value``.

    Accepts the canonical ids ("single", "iterate", "local-only"), the
    numeric aliases "1"/"2"/"3", plain ints, and any of these in mixed
    case. Raises ValueError for anything else.
    """
    if isinstance(value, bool):
        raise ValueError("invalid iteration level: %r" % (value,))
    if isinstance(value, int):
        key = str(value)
    elif isinstance(value, str):
        key = value.strip().lower()
    else:
        raise ValueError("invalid iteration level: %r" % (value,))
    if key in _LEVEL_ALIASES:
        return _LEVEL_ALIASES[key]
    if key in LEVELS:
        return key
    raise ValueError(
        "invalid iteration level: %r (expected one of: %s, or 1, 2, 3)"
        % (value, ", ".join(LEVELS))
    )


def _collapse_blank_runs(text):
    """Collapse runs of blank lines into a single blank line."""
    out = []
    run = 0
    for line in text.split("\n"):
        if line.strip():
            run = 0
            out.append(line)
        else:
            run += 1
            if run <= 1:
                out.append(line)
    return "\n".join(out)


def render_level(text, level, max_rounds, max_send_backs=DEFAULT_MAX_SEND_BACKS):
    """Return ``text`` rendered for the given iteration level.

    Keeps only the chosen variant's inner text, drops the level markers
    and the other variants, substitutes {max_rounds}, {max_send_backs}
    and {level} (in that order), and collapses runs of blank lines into
    one. Raises ValueError when ``max_rounds`` is below 1,
    ``max_send_backs`` is negative, or ``level`` is unknown. Text without
    any level markers is returned unchanged.
    """
    if isinstance(max_rounds, bool) or not isinstance(max_rounds, int) or max_rounds < 1:
        raise ValueError("max_rounds must be a positive integer, got %r" % (max_rounds,))
    if isinstance(max_send_backs, bool) or not isinstance(max_send_backs, int) or max_send_backs < 0:
        raise ValueError("max_send_backs must be a non-negative integer, got %r" % (max_send_backs,))
    level = normalize_level(level)

    lines = text.split("\n")
    out = []
    found = False
    i = 0
    while i < len(lines):
        begin = _LEVEL_BEGIN.match(lines[i])
        if begin is None:
            out.append(lines[i])
            i += 1
            continue
        found = True
        variant = normalize_level(begin.group(1))
        i += 1
        inner = []
        while i < len(lines) and not _LEVEL_END.match(lines[i]):
            inner.append(lines[i])
            i += 1
        if i < len(lines):
            i += 1  # skip the closing marker line
        if variant == level:
            out.extend(inner)
    if not found:
        return text
    result = "\n".join(out).replace("{max_rounds}", str(max_rounds)) \
        .replace("{max_send_backs}", str(max_send_backs)).replace("{level}", level)
    return _collapse_blank_runs(result)


def render_block(rules_text: str) -> str:
    """Render the managed block for ``rules_text``.

    Leading and trailing whitespace of ``rules_text`` is stripped; the
    result ends with a newline after the END marker.
    """
    return BEGIN + "\n" + rules_text.strip() + "\n" + END + "\n"


def _find_block(text: str) -> Dict[str, int]:
    """Validate markers in ``text`` and return their positions.

    Raises BlockError when only one marker is present, END comes before
    BEGIN, or a marker occurs more than once.
    """
    n_begin = text.count(BEGIN)
    n_end = text.count(END)
    if n_begin == 0 and n_end == 0:
        return {"begin": -1, "end": -1}
    if n_begin != 1 or n_end != 1:
        raise BlockError(
            "expected exactly one BEGIN and one END marker, found {} "
            "BEGIN and {} END".format(n_begin, n_end)
        )
    begin = text.find(BEGIN)
    end = text.find(END)
    if end < begin:
        raise BlockError("END marker appears before the BEGIN marker")
    return {"begin": begin, "end": end}


def _block_end_after_end_marker(text: str, end: int) -> int:
    """Index just past the END marker, including one newline right after it."""
    stop = end + len(END)
    if text[stop:stop + 1] == "\n":
        stop += 1
    return stop


def apply_block(existing: Optional[str], rules_text: str, fmt: str = "md") -> str:
    """Return ``existing`` with the managed block applied.

    - ``existing`` None or whitespace only: return the block, prefixed
      with the MDC front matter when ``fmt`` is "mdc".
    - Exactly one BEGIN and one END with BEGIN first: replace the region
      from BEGIN through END (including one newline right after END if
      present) with the new block; everything else stays byte-identical.
    - No markers: append the block after a blank line.

    Raises BlockError for malformed marker configurations.
    """
    if existing is None or not existing.strip():
        block = render_block(rules_text)
        if fmt == "mdc":
            return MDC_FRONT_MATTER + block
        return block

    block = render_block(rules_text)
    positions = _find_block(existing)
    if positions["begin"] < 0:
        return existing.rstrip() + "\n\n" + block

    new_content = (
        existing[:positions["begin"]]
        + block
        + existing[_block_end_after_end_marker(existing, positions["end"]):]
    )
    return new_content


def _strip_blank_separator(prefix: str) -> str:
    """Remove the blank-line separator apply_block inserts before a block."""
    if prefix.endswith("\n\n"):
        return prefix[:-1]
    return prefix


def _only_front_matter(text: str) -> bool:
    """True when ``text`` is nothing but (possibly padded) MDC front matter."""
    stripped = text.strip()
    if not stripped:
        return True
    if stripped == MDC_FRONT_MATTER.strip():
        return True
    return bool(
        stripped.startswith("---")
        and re.fullmatch(r"---.*?---", stripped, re.DOTALL)
    )


def remove_block(existing: Optional[str]) -> str:
    """Remove the managed block and the separator apply_block added.

    Returns "" when what remains is only whitespace or only MDC front
    matter. Raises BlockError for malformed marker configurations. When
    there are no markers, ``existing`` is returned unchanged.
    """
    if existing is None or not existing.strip():
        return ""

    positions = _find_block(existing)
    if positions["begin"] < 0:
        return existing

    prefix = _strip_blank_separator(existing[:positions["begin"]])
    suffix = existing[_block_end_after_end_marker(existing, positions["end"]):]
    result = prefix + suffix

    if not result.strip() or _only_front_matter(result):
        return ""
    return result


def _stamp(now: Optional[datetime.datetime]) -> str:
    return (now or datetime.datetime.now()).strftime(TIMESTAMP_FORMAT)


def _backup_name(path: str, stamp: str, backup_dir: Optional[str]) -> str:
    """Name of the backup file for ``path``.

    With ``backup_dir``: ``<backup_dir>/<sanitized>.<stamp>`` where
    sanitized is the absolute path with os.sep replaced by "_" and
    leading underscores stripped. Otherwise: ``<path>.locaility-bak-<stamp>``.
    """
    if backup_dir is not None:
        sanitized = os.path.abspath(path).replace(os.sep, "_").replace(":", "").lstrip("_")
        return os.path.join(backup_dir, sanitized + "." + stamp)
    return path + BACKUP_SUFFIX + stamp


def _backup_file(path: str, backup_dir: Optional[str], stamp: str) -> str:
    """Copy ``path`` to its backup location and return the backup path."""
    backup_path = _backup_name(path, stamp, backup_dir)
    parent = os.path.dirname(backup_path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    shutil.copy2(path, backup_path)
    return backup_path


def _read_existing(path: str) -> Optional[str]:
    """Read ``path`` as UTF-8 text, or None when it does not exist."""
    if not os.path.isfile(path):
        return None
    with open(path, "r", encoding="utf-8") as handle:
        return handle.read()


def _make_diff(old: Optional[str], new: str) -> str:
    """Unified diff of ``old`` (may be None) against ``new``."""
    old_lines = (old or "").splitlines(keepends=True)
    new_lines = new.splitlines(keepends=True)
    return "".join(difflib.unified_diff(
        old_lines,
        new_lines,
        fromfile="a",
        tofile="b",
    ))


def _write_atomic(path: str, content: str, mode: Optional[int]) -> None:
    """Write ``content`` to ``path`` atomically, keeping ``mode`` if given."""
    directory = os.path.dirname(path) or "."
    fd, tmp_path = tempfile.mkstemp(dir=directory, prefix=".locaility-tmp-")
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as handle:
            handle.write(content)
        if mode is not None:
            os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    except BaseException:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise


def write_target(
    path: str,
    rules_text: str,
    fmt: str = "md",
    dry_run: bool = False,
    backup_dir: Optional[str] = None,
    now: Optional[datetime.datetime] = None,
) -> Dict[str, Any]:
    """Write the managed block into the file at ``path``.

    Follows symlinks (operates on the real path). Returns a dict with
    ``path``, ``action`` ("create", "update" or "unchanged"), ``backup``
    (backup path string or None) and ``diff`` (unified diff text, empty
    when unchanged). Dry runs write nothing, create no directories and
    make no backup.
    """
    real_path = os.path.realpath(path)
    existing = _read_existing(real_path)
    new_content = apply_block(existing, rules_text, fmt)

    result: Dict[str, Any] = {
        "path": real_path,
        "action": "create",
        "backup": None,
        "diff": "",
    }

    if existing is not None and new_content == existing:
        result["action"] = "unchanged"
        return result

    result["diff"] = _make_diff(existing, new_content)
    if existing is not None:
        result["action"] = "update"

    if dry_run:
        return result

    backup_path: Optional[str] = None
    mode: Optional[int] = None
    if existing is not None:
        backup_path = _backup_file(real_path, backup_dir, _stamp(now))
        result["backup"] = backup_path
        try:
            mode = os.stat(real_path).st_mode
        except OSError:
            mode = None

    parent = os.path.dirname(real_path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    _write_atomic(real_path, new_content, mode)
    return result


def remove_target(
    path: str,
    dry_run: bool = False,
    backup_dir: Optional[str] = None,
    now: Optional[datetime.datetime] = None,
) -> Dict[str, Any]:
    """Remove the managed block from the file at ``path``.

    Returns the same dict shape as :func:`write_target` with action
    "remove" or "unchanged" (file missing or no block present). The file
    is backed up before it changes; when the remaining content is empty
    the file is deleted after the backup. Dry runs write nothing.
    """
    real_path = os.path.realpath(path)
    existing = _read_existing(real_path)

    result: Dict[str, Any] = {
        "path": real_path,
        "action": "unchanged",
        "backup": None,
        "diff": "",
    }

    if existing is None:
        return result

    new_content = remove_block(existing)
    if new_content == existing:
        return result

    result["action"] = "remove"
    result["diff"] = _make_diff(existing, new_content)

    if dry_run:
        return result

    backup_path = _backup_file(real_path, backup_dir, _stamp(now))
    result["backup"] = backup_path

    if not new_content.strip():
        os.unlink(real_path)
    else:
        mode: Optional[int] = None
        try:
            mode = os.stat(real_path).st_mode
        except OSError:
            mode = None
        _write_atomic(real_path, new_content, mode)
    return result