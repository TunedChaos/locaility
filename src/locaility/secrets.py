"""Request secret guard for the Python backup gateway (parity with gateway/src/secrets.rs)."""
import re

_PATTERNS = [
    ("PRIVATE_KEY", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----")),
    ("ANTHROPIC_KEY", re.compile(r"sk-ant-[A-Za-z0-9_-]{16,}")),
    ("OPENAI_KEY", re.compile(r"sk-proj-[A-Za-z0-9_-]{16,}|sk-[A-Za-z0-9]{20,}")),
    ("GITHUB_TOKEN", re.compile(r"github_pat_[A-Za-z0-9_]{20,}|gh[pousr]_[A-Za-z0-9]{20,}")),
    ("AWS_ACCESS_KEY", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("HF_TOKEN", re.compile(r"\bhf_[A-Za-z0-9]{20,}\b")),
]


def _scan_string(text, redact):
    kinds = []
    count = 0
    out = text
    for kind, rx in _PATTERNS:
        matches = list(rx.finditer(out))
        if matches:
            kinds.append(kind)
            count += len(matches)
            if redact:
                out = rx.sub("[REDACTED:%s]" % kind, out)
    return out, count, kinds


def _walk(val, redact, kinds_set):
    if isinstance(val, str):
        out, count, kinds = _scan_string(val, redact)
        kinds_set.update(kinds)
        return out, count
    if isinstance(val, list):
        total = 0
        new_list = []
        for item in val:
            ni, c = _walk(item, redact, kinds_set)
            new_list.append(ni)
            total += c
        return new_list, total
    if isinstance(val, dict):
        total = 0
        new_dict = {}
        for k, v in val.items():
            nv, c = _walk(v, redact, kinds_set)
            new_dict[k] = nv
            total += c
        return new_dict, total
    return val, 0


def guard_body(body, mode="redact"):
    """Scan a parsed JSON request body.

    Returns (body, redacted_count, blocked_kinds_or_None).
    Unknown modes default to "redact".
    """
    m = (mode or "redact").lower()
    if m == "off":
        return body, 0, None
    kinds = set()
    if m == "block":
        _, count = _walk(body, False, kinds)
        if count > 0:
            return body, 0, sorted(kinds)
        return body, 0, None
    new_body, count = _walk(body, True, kinds)
    return new_body, count, None
