# src/locaility/review_packet.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""locaility review-packet: a compact markdown review packet for the cloud pass.

Python parity for gateway/src/cli_review.rs. Shows what changed against a base
ref (staged, unstaged, and untracked files), the last saved run's test/clippy
results from <state-dir>/logs/last-run.log, TODO/FIXME/unsafe markers on added
lines, and optionally a local-model risk summary of a bounded diff.
"""
import os
import subprocess
import sys

from . import error_slice, paths

# Markers on added lines are capped so the packet stays compact.
MARKER_CAP = 30
# The risk ask only sees at most this many diff lines.
RISK_DIFF_CAP = 400
RISK_MAX_TOKENS = 512
# Marker text is trimmed to this many characters.
MARKER_TEXT_CAP = 120


class PacketError(Exception):
    pass


def git(repo, *args):
    """Run git with argument lists (never through a shell) inside repo."""
    try:
        proc = subprocess.run(["git", "-C", repo, *args],
                              capture_output=True, text=True, timeout=60)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise PacketError("cannot run git: %s" % e)
    if proc.returncode != 0:
        raise PacketError("git %s failed: %s" % (" ".join(args), proc.stderr.strip()))
    return proc.stdout


def short_sha(repo, rev):
    """Short sha for a ref that must exist; unknown refs raise PacketError."""
    try:
        proc = subprocess.run(["git", "-C", repo, "rev-parse", "--verify", "--quiet",
                               "%s^{commit}" % rev],
                              capture_output=True, text=True, timeout=60)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise PacketError("cannot run git: %s" % e)
    full = proc.stdout.strip()
    if not full:
        raise PacketError("unknown base ref '%s'" % rev)
    return git(repo, "rev-parse", "--short", full).strip()


def count_lines(data):
    """Count lines deterministically: newline bytes, plus one for a trailing
    partial line (matches the Rust side for text files)."""
    n = data.count(b"\n")
    if data and not data.endswith(b"\n"):
        n += 1
    return n


def _truncate(text):
    if len(text) <= MARKER_TEXT_CAP:
        return text
    return text[:MARKER_TEXT_CAP] + "..."


def _is_marker(line):
    # Skip prose that merely names the markers (docs and the scanner itself).
    if "TODO/FIXME" in line:
        return False
    return "TODO" in line or "FIXME" in line or "unsafe" in line


def scan_diff_markers(diff):
    """Scan a unified diff for markers on added lines, tracking the file from
    `+++ b/...` headers and the line number from `@@` hunk headers."""
    out = []
    file = ""
    new_line = 0
    for line in diff.splitlines():
        if line.startswith("+++ "):
            p = line[4:]
            file = p[1:].lstrip("/") if p.startswith("b") else p
        elif line.startswith("@@ "):
            h = line[3:]
            pos = h.find("+")
            if pos >= 0:
                try:
                    new_line = int(h[pos + 1:].split(",")[0])
                except ValueError:
                    new_line = 1
        elif line.startswith("+"):
            added = line[1:]
            if len(out) < MARKER_CAP and _is_marker(added):
                out.append((file, new_line, _truncate(added.strip())))
            new_line += 1
        elif not line.startswith("-"):
            new_line += 1
    return out


def scan_file_markers(repo, rel, out):
    """Every line of an untracked file counts as added; scan it for markers too.
    Binary or unreadable files are skipped."""
    if len(out) >= MARKER_CAP:
        return
    try:
        with open(os.path.join(repo, rel), "rb") as f:
            data = f.read()
    except OSError:
        return
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return
    for i, line in enumerate(text.splitlines()):
        if len(out) >= MARKER_CAP:
            break
        if _is_marker(line):
            out.append((rel, i + 1, _truncate(line.strip())))


def untracked(repo):
    return git(repo, "ls-files", "--others", "--exclude-standard").splitlines()


def _stat_num(line, label):
    """The number that precedes a label in a summary line, e.g. `12 passed`."""
    idx = line.find(label)
    if idx < 0:
        return 0
    toks = line[:idx].split()
    try:
        return int(toks[-1])
    except (IndexError, ValueError):
        return 0


def run_log_section(state_dir):
    """Summarize <state-dir>/logs/last-run.log (written by `llm-use run`):
    cargo test result lines, python unittest Ran/OK/FAILED lines, and the
    error slicer output when the run failed."""
    path = os.path.join(state_dir, "logs", "last-run.log")
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            text = f.read()
    except OSError:
        return "no saved run log at %s (run `llm-use run -- <cmd>` first)" % path
    lines = ["source: %s" % path]
    passed = failed = 0
    cargo, ran, verdict = [], None, None
    for line in text.splitlines():
        if line.startswith("test result:"):
            rest = line[len("test result:"):]
            cargo.append(line.strip())
            passed += _stat_num(rest, " passed")
            failed += _stat_num(rest, " failed")
        elif line.startswith("Ran "):
            toks = line[4:].split()
            if toks and toks[0].isdigit():
                ran = int(toks[0])
        elif line.startswith("FAILED"):
            verdict = line.strip()
        elif line.startswith("OK"):
            verdict = "OK"
    found = False
    if cargo:
        found = True
        lines.append("- cargo test: %d passed, %d failed (%d suite line(s))"
                     % (passed, failed, len(cargo)))
        lines.extend("  %s" % c for c in cargo)
    if ran is not None:
        found = True
        lines.append("- python unittest: ran %d tests, %s"
                     % (ran, verdict or "no verdict found"))
    errs = error_slice.extract_errors(text)
    if errs:
        found = True
        lines.append("- errors in log (sliced):")
        lines.extend("  %s" % e for e in errs)
    if not found:
        lines.append("- no test result lines found in log")
    return "\n".join(lines)


def fetch_risk_summary(diff):
    """Ask the local model (the llm-ask path) for a short risk summary of a
    bounded diff. Never raises: failures become an 'unavailable' note, so the
    packet is still produced, mirroring the Rust side."""
    bounded = "\n".join(diff.splitlines()[:RISK_DIFF_CAP])
    prompt = ("You are preparing a review for a cloud reviewer. Summarize the risks in this diff "
              "in at most 6 short bullets: behavior changes, risky or untested areas, and anything "
              "the reviewer should check closely. If the diff is empty, say there is nothing to review.\n\n"
              + bounded)
    try:
        from . import llm_ask

        session = llm_ask.Session("review-packet")
        model = llm_ask.resolve_step_model(session, "auto")
        answer, _ = session.ask(model, None, prompt, RISK_MAX_TOKENS, None, False, "review-packet")
        answer = answer.strip()
        return answer or "risk summary unavailable: empty answer"
    except Exception as e:  # graceful degradation is the contract here
        return "risk summary unavailable: %s" % e


def build_packet(repo, base="HEAD", state_dir=None, risk_text=None):
    """Build the full markdown packet. risk_text is not None only when --risk
    was requested: either the model's summary or an 'unavailable' note."""
    state_dir = state_dir or paths.state_dir()
    try:
        head = short_sha(repo, "HEAD")
    except PacketError:
        raise PacketError("repository has no commits; nothing to review")
    base_sha = short_sha(repo, base)
    stat = git(repo, "diff", "--stat", base).strip()
    diff = git(repo, "diff", base)
    untracked_files = untracked(repo)

    out = ["# Review packet", ""]
    out.append("- base: %s (%s)" % (base, base_sha))
    out.append("- head: %s" % head)
    out.append("- scope: staged and unstaged changes vs base; untracked files count as added")
    out.append("")
    out.append("## Changed files")
    out.append("")
    if stat:
        out.append("```")
        out.append(stat)
        out.append("```")
    else:
        out.append("(no tracked changes vs base)")
    if untracked_files:
        out.append("")
        out.append("Untracked (added):")
        for rel in untracked_files:
            try:
                with open(os.path.join(repo, rel), "rb") as f:
                    n = count_lines(f.read())
            except OSError:
                n = 0
            out.append("- %s (%d lines)" % (rel, n))
    else:
        out.append("")
        out.append("Untracked: none")
    out.append("")
    out.append("## Last run (tests / clippy)")
    out.append("")
    out.append(run_log_section(state_dir))
    markers = scan_diff_markers(diff)
    for rel in untracked_files:
        if len(markers) >= MARKER_CAP:
            break
        scan_file_markers(repo, rel, markers)
    out.append("")
    out.append("## Markers in added lines (TODO/FIXME/unsafe)")
    out.append("")
    if not markers:
        out.append("(none)")
    else:
        for f, ln, t in markers:
            out.append("- %s:%d: %s" % (f, ln, t))
        if len(markers) == MARKER_CAP:
            out.append("(capped at 30 markers)")
    if risk_text is not None:
        out.append("")
        out.append("## Risk summary (local model)")
        out.append("")
        out.append(risk_text.strip())
    return "\n".join(out) + "\n"


def cmd_review_packet(args):
    repo = os.getcwd()
    risk_text = None
    try:
        if args.risk:
            try:
                risk_text = fetch_risk_summary(git(repo, "diff", args.base))
            except PacketError as e:
                risk_text = "risk summary unavailable: %s" % e
        packet = build_packet(repo, base=args.base, risk_text=risk_text)
    except PacketError as e:
        print("locaility review-packet: %s" % e, file=sys.stderr)
        return 2
    if args.out:
        try:
            parent = os.path.dirname(args.out)
            if parent:
                os.makedirs(parent, exist_ok=True)
            with open(args.out, "w", encoding="utf-8") as f:
                f.write(packet)
        except OSError as e:
            print("locaility review-packet: cannot write %s: %s" % (args.out, e), file=sys.stderr)
            return 2
        print("wrote %s" % args.out)
    else:
        sys.stdout.write(packet)
    return 0