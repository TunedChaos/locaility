"""Deterministic error slicer for build and test logs (Python parity for gateway/src/error_slice.rs)."""
import re

MAX_LINES = 80

_RUST_ERR = re.compile(r"^(error(\[E\d+\])?:|warning:.*denied|thread '.*' panicked at)")
_PY_TB = re.compile(r"^Traceback \(most recent call last\):")
_PY_EXC = re.compile(r"^([A-Za-z_][A-Za-z0-9_.]*(Error|Exception|Warning)|AssertionError|SyntaxError):")
_GENERIC_ERR = re.compile(
    r"(^\s*FAIL\b|^FAILED\b|\.\.\. FAILED$|\bERROR:\s|\berror TS\d+:|:\d+:\d+:\s*(fatal )?error:|\bSyntaxError:|\bTypeError:|\bReferenceError:|\bpanic:)",
)


def extract_errors(text, max_lines=MAX_LINES):
    """Return deduplicated, bounded error lines with minimal context."""
    lines = (text or "").splitlines()
    out = []
    seen = set()

    def push(line):
        if len(out) >= max_lines:
            return
        if line not in seen:
            seen.add(line)
            out.append(line)

    i = 0
    n = len(lines)
    while i < n and len(out) < max_lines:
        line = lines[i]
        if _RUST_ERR.search(line):
            push(line)
            for j in range(1, 5):
                if i + j >= n:
                    break
                nxt = lines[i + j]
                if not nxt.strip() or _RUST_ERR.search(nxt):
                    break
                push(nxt)
            i += 1
            continue
        if _PY_TB.search(line):
            push(line)
            i += 1
            while i < n and len(out) < max_lines:
                cur = lines[i]
                push(cur)
                if _PY_EXC.search(cur):
                    i += 1
                    break
                i += 1
            continue
        if _GENERIC_ERR.search(line) or _PY_EXC.search(line):
            push(line)
        i += 1
    return out
