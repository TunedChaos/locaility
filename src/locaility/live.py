# src/locaility/live.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Live view of the slots that are running right now (Python parity for
gateway/src/live.rs, issue #17 part 3A).

Every proxied request is tapped for its prompt and its streamed (or final)
output, and the result is kept per slot in memory only: bounded buffers,
never written to the usage database, never logged, and gone when the gateway
process exits. The dashboard reads the snapshot over GET /admin/live or the
/dashboard/ws stream; the access rules live in is_live_allowed."""
import ipaddress
import json
import math
import threading
import time
from datetime import datetime, timezone

# Per-slot prompt and output buffers are capped so a long session cannot
# grow memory without bound.
MAX_PROMPT_BYTES = 16 * 1024
MAX_OUTPUT_BYTES = 16 * 1024
# The prompt preview shows the start and the end of the prompt with the
# middle trimmed once the text is longer than this many characters.
PREVIEW_MAX_CHARS = 400
# Characters kept at the start and at the end of the trimmed preview.
PREVIEW_HEAD_CHARS = 200
PREVIEW_TAIL_CHARS = 150
# Saturating ceiling for token counters, mirroring Rust u64::MAX.
_U64_MAX = (1 << 64) - 1
# Default line cap per live pane (dashboard.live_max_lines).
DEFAULT_MAX_LINES = 500
# Hard byte ceiling per buffer, a safety net for pathological single lines.
HARD_MAX_BYTES = 1024 * 1024
# Seconds a finished non-streamed request stays visible with its final output.
DONE_KEEP_S = 60


def _utc_now_iso():
    """UTC timestamp with second precision, matching clock::utc_now_iso."""
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S+00:00")


def _is_char_boundary(data, index):
    """True when byte offset `index` starts a UTF-8 character (or is the end)."""
    return index == len(data) or (data[index] & 0xC0) != 0x80


def truncate_bounded(text, max_bytes, keep):
    """Trim text to at most max_bytes, keeping the head or the tail and never
    splitting a UTF-8 character. `keep` is "head" (prompts do not change once
    started) or "tail" (output grows; the newest text matters)."""
    data = text.encode("utf-8")
    if len(data) <= max_bytes:
        return text
    if keep == "head":
        end = max_bytes
        while end > 0 and not _is_char_boundary(data, end):
            end -= 1
        return data[:end].decode("utf-8")
    start = max(0, len(data) - max_bytes)
    while start < len(data) and not _is_char_boundary(data, start):
        start += 1
    return data[start:].decode("utf-8")


def trim_lines_tail(s, max_lines):
    """Keep at most max_lines lines, dropping the oldest ones from the top."""
    if max_lines <= 0:
        return s
    lines = s.split("\n")
    # A trailing newline does not start an extra line.
    trailing = s.endswith("\n")
    body = lines[:-1] if trailing else lines
    if len(body) <= max_lines:
        return s
    kept = body[len(body) - max_lines:]
    return "\n".join(kept) + ("\n" if trailing else "")


def _count_lines(s):
    return len(s.splitlines())


def count_delta_pieces(chunk):
    """Number of streamed pieces in a chunk that carry output. Used as a
    token estimate while the backend has not reported completion tokens."""
    if isinstance(chunk, bytes):
        try:
            text = chunk.decode("utf-8")
        except UnicodeDecodeError:
            return 0
    else:
        text = str(chunk)
    n = 0
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("data:"):
            line = line[5:].strip()
        if not line or line == "[DONE]":
            continue
        try:
            value = json.loads(line)
        except ValueError:
            continue
        d = _delta_text_of(value)
        if d:
            n += 1
    return n


def prompt_parts(captured):
    """Split a captured prompt into (most recent user or tool message, full
    labeled transcript). captured is the raw JSON request body (bytes or
    text); plain text that is not a JSON object is used as-is for both."""
    if isinstance(captured, bytes):
        captured_text = captured.decode("utf-8", "replace")
    else:
        captured_text = str(captured or "")
    obj = _loads_object(captured)
    if obj is None:
        return captured_text, captured_text
    parts = []
    latest = None
    last_any = None
    system = obj.get("system")
    if system is not None:
        text = _content_text(system)
        if text is not None:
            parts.append("system: " + text)
    messages = obj.get("messages")
    if isinstance(messages, list):
        for message in messages:
            if not isinstance(message, dict):
                continue
            role = message.get("role") if isinstance(message.get("role"), str) else "message"
            text = _content_text(message.get("content")) or ""
            if not text and isinstance(message.get("tool_calls"), list):
                names = []
                for call in message["tool_calls"]:
                    f = call.get("function") if isinstance(call, dict) else None
                    if isinstance(f, dict):
                        names.append("%s(%s)" % (f.get("name") or "tool", f.get("arguments") or ""))
                text = "\n".join(names)
            if not text:
                continue
            if role in ("user", "tool"):
                latest = text
            last_any = text
            parts.append("%s: %s" % (role, text))
    if not parts:
        prompt = obj.get("prompt")
        if isinstance(prompt, str):
            return prompt, prompt
        return "", ""
    full = "\n\n".join(parts)
    if latest is None:
        latest = last_any or ""
    return latest, full


def preview_trim(prompt):
    """The start and end of the prompt with the middle trimmed, once the prompt
    is longer than PREVIEW_MAX_CHARS characters. Short prompts pass through."""
    chars = prompt
    if len(chars) <= PREVIEW_MAX_CHARS:
        return prompt
    head = chars[:PREVIEW_HEAD_CHARS]
    tail = chars[-PREVIEW_TAIL_CHARS:] if PREVIEW_TAIL_CHARS else ""
    trimmed = len(chars) - PREVIEW_HEAD_CHARS - PREVIEW_TAIL_CHARS
    return f"{head}\n... [{trimmed} characters trimmed] ...\n{tail}"


def _round_half_up(value):
    """Round half away from zero, matching Rust f64::round for non-negative
    values (Python's built-in round() is banker's rounding)."""
    if value >= 0:
        return math.floor(value + 0.5)
    return math.ceil(value - 0.5)


def _content_text(content):
    """The text of a message or system content value: a bare string, or an
    array of blocks with a "text" field (OpenAI and Anthropic block shapes).
    Returns None when the value carries no text."""
    if isinstance(content, str):
        return content if content != "" else None
    if isinstance(content, list):
        texts = [
            block["text"]
            for block in content
            if isinstance(block, dict) and isinstance(block.get("text"), str)
        ]
        if texts:
            return "".join(texts)
    return None


def _loads_object(body):
    """Parse body as a JSON object, or return None for anything else."""
    try:
        value = json.loads(body)
    except (ValueError, TypeError):
        return None
    return value if isinstance(value, dict) else None


def extract_prompt_text(body):
    """The prompt text of a request body, for OpenAI chat-completions,
    Anthropic messages, and Ollama generate/completions. Anything unparseable
    yields an empty string: the live view is best-effort and never blocks a
    request. `body` is raw bytes or text."""
    obj = _loads_object(body)
    if obj is None:
        return ""
    # Anthropic system prompt first, then the messages array (OpenAI chat and
    # Anthropic messages share the same shape: string or text-block content).
    parts = []
    system = obj.get("system")
    if system is not None:
        text = _content_text(system)
        if text is not None:
            parts.append(f"system: {text}")
    messages = obj.get("messages")
    if isinstance(messages, list):
        for message in messages:
            if not isinstance(message, dict):
                continue
            content = _content_text(message.get("content"))
            if content is not None:
                parts.append(content)
    if parts:
        return "\n\n".join(parts)
    # Ollama /api/generate and /api/chat (non-message) carry a plain prompt.
    prompt = obj.get("prompt")
    if isinstance(prompt, str):
        return prompt
    return ""


def _delta_text_of(value):
    """The text carried by one parsed stream chunk, across the three wire
    protocols the gateway speaks."""
    if not isinstance(value, dict):
        return None
    # OpenAI chat-completions chunk: choices[].delta.content / reasoning_content.
    choices = value.get("choices")
    if isinstance(choices, list):
        texts = []
        for choice in choices:
            if not isinstance(choice, dict):
                continue
            delta = choice.get("delta")
            if not isinstance(delta, dict):
                continue
            for key in ("content", "reasoning_content"):
                piece = delta.get(key)
                if isinstance(piece, str):
                    texts.append(piece)
        for choice in choices:
            delta = choice.get("delta") if isinstance(choice, dict) else None
            calls = delta.get("tool_calls") if isinstance(delta, dict) else None
            if isinstance(calls, list):
                for call in calls:
                    f = call.get("function") if isinstance(call, dict) else None
                    if isinstance(f, dict):
                        for key in ("name", "arguments"):
                            t = f.get(key)
                            if isinstance(t, str):
                                texts.append(t)
        if texts:
            return "".join(texts)
    # Anthropic content_block_delta: delta.text or delta.thinking.
    if value.get("type") == "content_block_delta":
        delta = value.get("delta")
        if isinstance(delta, dict):
            for key in ("text", "thinking"):
                text = delta.get(key)
                if isinstance(text, str):
                    return text
    # Ollama: {"response": "..."} for generate, {"message": {"content": ...}}.
    response = value.get("response")
    if isinstance(response, str):
        return response
    message = value.get("message")
    if isinstance(message, dict):
        content = message.get("content")
        if isinstance(content, str):
            return content
    return None


def extract_delta_text(chunk):
    """The output text of one streamed chunk, which may be a single JSON
    object, several JSONL lines, or SSE "data:" lines. Handles OpenAI
    chat-completions deltas (content and reasoning_content), Anthropic
    content_block_delta events, and Ollama response/message.content.
    Unparseable chunks yield an empty string. `chunk` is raw bytes or text."""
    try:
        text = chunk.decode("utf-8") if isinstance(chunk, (bytes, bytearray)) else chunk
    except UnicodeDecodeError:
        return ""
    out = []
    for line in text.split("\n"):
        if line.endswith("\r"):
            line = line[:-1]
        line = line.strip()
        if line.startswith("data:"):
            line = line[len("data:"):].strip()
        if line == "" or line == "[DONE]":
            continue
        try:
            value = json.loads(line)
        except ValueError:
            continue
        delta = _delta_text_of(value)
        if delta:
            # Deltas concatenate: each line carries the next piece of the
            # same output, so no separator is inserted.
            out.append(delta)
    return "".join(out)


def extract_response_text(body):
    """The assistant text of a complete (non-streamed) reply: OpenAI
    chat-completions choices[0].message.content, OpenAI completions
    choices[0].text, or an Anthropic messages content block array. Empty when
    the reply carries no text (errors, embeddings). `body` is raw bytes or
    text."""
    obj = _loads_object(body)
    if obj is None:
        return ""
    choices = obj.get("choices")
    if isinstance(choices, list) and choices:
        choice = choices[0]
        if isinstance(choice, dict):
            message = choice.get("message")
            if isinstance(message, dict):
                text = _content_text(message.get("content"))
                if text is not None:
                    return text
            text = choice.get("text")
            if isinstance(text, str):
                return text
    # Anthropic messages: content is an array of text blocks.
    content = obj.get("content")
    if content is not None:
        text = _content_text(content)
        if text is not None:
            return text
    return ""


class LiveSlot:
    """One slot's live view. All content is in memory only and bounded."""

    def __init__(self, slot, model, task=None, step=None, steps_declared=None,
                 round_num=0, node="local", prompt_text="", request_id=0):
        self.request_id = request_id
        self.slot = slot
        self.model = model
        self.task = task
        self.step = step
        self.steps_declared = steps_declared
        # Fix round of the task (issue #16); 0 when no hold reports one.
        self.round = round_num or 0
        # Node that owns the slot (issue #50); "local" for the coordinator host.
        self.node = node or "local"
        # When the tracked request started, as a UTC ISO timestamp.
        self.started_at = _utc_now_iso()
        # Wall-clock start of the tracked request, for elapsed and rate math.
        self.started = time.monotonic()
        # Milliseconds since the tracked request started; refreshed on mutation
        # and right before serialization.
        self.elapsed_ms = 0
        # Output tokens reported by the backend so far.
        self.tokens = 0
        # tokens / elapsed seconds, rounded to one decimal; 0 before any token.
        self.tok_per_s = 0.0
        # The most recent user or tool message, trimmed when long.
        latest, full = prompt_parts(prompt_text)
        self.prompt_preview = preview_trim(latest)
        # The full labeled transcript, bounded (tail kept).
        self.prompt_full = truncate_bounded(full, HARD_MAX_BYTES, "tail")
        self.output = ""
        # False once the request finished; the slot is removed when it goes idle.
        self.active = True
        # True once a non-streamed request finished and its final output was recorded.
        self.done = False
        self.finished = None

    def refresh(self):
        """Refresh elapsed time and token rate. Called on every mutation and
        by snapshot() so the numbers stay current without a background task.
        Done entries stay frozen so their final values do not churn the UI."""
        if not self.active:
            return
        self.elapsed_ms = int((time.monotonic() - self.started) * 1000)
        if self.elapsed_ms > 0:
            secs = self.elapsed_ms / 1000.0
            self.tok_per_s = _round_half_up((self.tokens / secs) * 10.0) / 10.0
        else:
            self.tok_per_s = 0.0

    def snapshot_json(self):
        """The JSON shape served by GET /admin/live and the dashboard stream.
        Refreshes elapsed/rate before serializing."""
        self.refresh()
        return {
            "slot": self.slot,
            "model": self.model,
            "task": self.task,
            "step": self.step,
            "steps_declared": self.steps_declared,
            "round": self.round,
            "node": self.node,
            "started_at": self.started_at,
            "elapsed_ms": self.elapsed_ms,
            "tokens": self.tokens,
            "tok_per_s": self.tok_per_s,
            "prompt_preview": self.prompt_preview,
            "prompt": self.prompt_full,
            "output": self.output,
            "active": self.active,
            "done": self.done,
            "phase": ("done" if not self.active else
                      ("processing" if not self.output and self.tokens == 0 else "generating")),
        }


class LiveTracker:
    """Tracks the live view of every slot, in memory only. Thread-safe: a
    lock guards the slot map, a version counter lets subscribers skip states
    they already saw, and callbacks wake WebSocket streams on updates. A
    callback that lags simply misses intermediate states; the dashboard
    re-snapshots on every notification."""

    def __init__(self):
        self._lock = threading.Lock()
        self._slots = {}
        # Bumped on every mutation; subscribers compare it to skip stale work.
        self._version = 0
        self._subscribers = []
        self._max_lines = DEFAULT_MAX_LINES
        self._next_id = 0

    def set_max_lines(self, n):
        try:
            n = int(n)
        except (TypeError, ValueError):
            n = DEFAULT_MAX_LINES
        self._max_lines = max(20, min(20_000, n))

    @property
    def max_lines(self):
        return self._max_lines

    def subscribe(self, callback):
        """Register a change callback (called with no arguments after each
        mutation). Returns the callback for use with unsubscribe()."""
        with self._lock:
            self._subscribers.append(callback)
        return callback

    def unsubscribe(self, callback):
        """Remove a previously registered callback."""
        with self._lock:
            try:
                self._subscribers.remove(callback)
            except ValueError:
                pass

    @property
    def version(self):
        """Current mutation counter, read under the lock."""
        with self._lock:
            return self._version

    def _bump_version(self):
        self._version += 1

    def _notify(self, callbacks):
        # Callbacks run outside the lock so they may call back into the
        # tracker; an error in one subscriber must not break the others.
        for callback in callbacks:
            try:
                callback()
            except Exception:
                pass

    def start_request(self, slot, model, task=None, step=None,
                      steps_declared=None, round_num=0, node="local",
                      prompt_text=""):
        """Begin tracking a request on `slot`. Any previous view of the slot
        is replaced: a new request means a new prompt and a fresh output
        buffer. `node` is the node that owns the slot (issue #50); an empty
        value falls back to "local". Returns the request id used to guard
        finish/remove calls."""
        with self._lock:
            self._next_id += 1
            req_id = self._next_id
            entry = LiveSlot(
                slot, model, task=task, step=step,
                steps_declared=steps_declared, round_num=round_num,
                node=node, prompt_text=prompt_text, request_id=req_id,
            )
            entry.prompt_full = trim_lines_tail(entry.prompt_full, self._max_lines)
            self._slots[slot] = entry
            self._bump_version()
            callbacks = list(self._subscribers)
        self._notify(callbacks)
        return req_id

    def append_output(self, slot, delta_text, token_delta=0):
        """Append a streamed (or partial) output delta and its token count."""
        with self._lock:
            entry = self._slots.get(slot)
            if entry is None:
                return
            entry.output += delta_text
            entry.output = trim_lines_tail(entry.output, self._max_lines)
            if len(entry.output.encode("utf-8")) > HARD_MAX_BYTES:
                entry.output = truncate_bounded(entry.output, HARD_MAX_BYTES, "tail")
            entry.tokens = min(entry.tokens + token_delta, _U64_MAX)
            entry.refresh()
            self._bump_version()
            callbacks = list(self._subscribers)
        self._notify(callbacks)

    def fold_chunk(self, slot, chunk, completion_tokens=None, tokens_folded=None):
        """Fold one consumed backend chunk (an SSE line or JSONL payload) into
        the live view: appends the delta text and any completion-token total
        that arrived with it. `completion_tokens` is the running total the
        usage scanner has seen so far; `tokens_folded` is the running total
        already added to this slot, so repeated chunks with the same total add
        nothing. Returns the updated tokens_folded total. Nothing is written
        when the chunk carries neither text nor new tokens."""
        delta = extract_delta_text(chunk)
        token_delta = 0
        reported = None
        if completion_tokens is not None and completion_tokens > 0:
            reported = int(completion_tokens)
            # The reported total replaces the estimate; do not add it on top.
            token_delta = 0
            tokens_folded = reported
        else:
            # No usage total yet (most backends only report it at the end):
            # count streamed pieces so tok/s moves while tokens arrive.
            token_delta = count_delta_pieces(chunk)
        if delta or token_delta > 0:
            self.append_output(slot, delta, token_delta)
        if reported is not None:
            with self._lock:
                entry = self._slots.get(slot)
                if entry is not None and reported != entry.tokens:
                    entry.tokens = reported
                    entry.refresh()
        return tokens_folded

    def finish_request(self, slot, final_output=None, request_id=None):
        """Mark a request finished. `final_output` carries the assistant text
        of a non-streamed reply (None for streamed requests, whose output is
        already accumulated). Both streamed and non-streamed entries remain
        visible (marked done, with frozen elapsed/rate) for DONE_KEEP_S so
        back-to-back turns update the column in place instead of flashing.
        When `request_id` is given, stale calls for a superseded request are ignored."""
        with self._lock:
            entry = self._slots.get(slot)
            if entry is None:
                return
            if request_id is not None and entry.request_id != request_id:
                return
            if final_output:
                entry.output = trim_lines_tail(
                    truncate_bounded(final_output, HARD_MAX_BYTES, "tail"), self._max_lines)
            entry.refresh()
            entry.active = False
            entry.done = True
            entry.finished = time.monotonic()
            self._bump_version()
            callbacks = list(self._subscribers)
        self._notify(callbacks)

    def remove_slot(self, slot, request_id=None):
        """Drop a slot if `request_id` is None or matches the current entry."""
        with self._lock:
            entry = self._slots.get(slot)
            if entry is None:
                return
            if request_id is not None and entry.request_id != request_id:
                return
            del self._slots[slot]
            self._bump_version()
            callbacks = list(self._subscribers)
        self._notify(callbacks)

    def clear_done(self):
        """Drop all inactive (done) entries while leaving active requests intact."""
        with self._lock:
            stale = [key for key, entry in self._slots.items() if not entry.active]
            if not stale:
                return
            for key in stale:
                del self._slots[key]
            self._bump_version()
            callbacks = list(self._subscribers)
        self._notify(callbacks)

    def snapshot(self):
        """Snapshot of the slots that are still serving a request, in slot-name
        order for a stable grid layout."""
        with self._lock:
            now = time.monotonic()
            for key in [k for k, e in self._slots.items()
                        if not e.active and e.finished is not None and now - e.finished > DONE_KEEP_S]:
                del self._slots[key]
            entries = [entry for entry in self._slots.values() if entry.active or entry.done]
            entries.sort(key=lambda entry: entry.slot)
            return [entry.snapshot_json() for entry in entries]


def is_live_allowed(enabled, peer_is_loopback, admin_token_required,
                    has_valid_admin_token):
    """Whether live content may be served to a client (issue #53): the
    dashboard.live_content setting must be on, and when an admin token is
    configured the caller must present it even from loopback; otherwise only
    loopback peers get content."""
    if not enabled:
        return False
    if admin_token_required:
        return has_valid_admin_token
    return peer_is_loopback


def is_loopback_host(host):
    """True when a host string is a loopback address: "localhost" (any case) or
    any IP literal in the loopback range (127.0.0.0/8, ::1)."""
    host = str(host).strip()
    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def dashboard_live_content_enabled(cfg):
    """Effective value of dashboard.live_content (issue #17): the explicit
    setting when present, otherwise true only when the gateway binds to a
    loopback host. Live prompt/output content is opt-out for loopback-only
    setups and opt-in once the gateway is reachable from the network. `cfg` is
    the parsed config dict; a missing host falls back to the Rust default of
    127.0.0.1."""
    dashboard = cfg.get("dashboard")
    if not isinstance(dashboard, dict):
        dashboard = {}
    live_content = dashboard.get("live_content")
    if live_content is not None:
        return bool(live_content)
    gateway = cfg.get("gateway")
    if not isinstance(gateway, dict):
        gateway = {}
    return is_loopback_host(gateway.get("host", "127.0.0.1"))