"""Protocol adapters for Anthropic /v1/messages and OpenAI /v1/responses (Python gateway parity)."""
import json
import time
import uuid


def chunk_has_content(obj):
    """True when an OpenAI SSE chunk object carries real content: any choice
    with a non-empty `delta.content` or `delta.text` string (chat completions),
    or a non-empty `text` string (completions). Role-only and empty deltas are
    not content, so they never start the TTFT clock. Mirrors the Rust
    chunk_has_content in gateway/src/proxy.rs."""

    def nonempty(value):
        return isinstance(value, str) and value != ""

    if not isinstance(obj, dict):
        return False
    choices = obj.get("choices")
    if not isinstance(choices, list):
        return nonempty(obj.get("text"))
    for choice in choices:
        if not isinstance(choice, dict):
            continue
        if nonempty(choice.get("text")):
            return True
        delta = choice.get("delta")
        if isinstance(delta, dict) and (
            nonempty(delta.get("content"))
            or nonempty(delta.get("text"))
            or nonempty(delta.get("reasoning_content"))
            or bool(delta.get("tool_calls"))
        ):
            return True
    return False


def _flatten_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts = []
        for block in content:
            if isinstance(block, str):
                parts.append(block)
            elif isinstance(block, dict):
                # Thinking and redacted_thinking blocks carry reasoning
                # material the backend cannot serve; skip them instead of
                # forwarding their text (issue #40, parity with the Rust
                # protocol adapters).
                if block.get("type") in ("thinking", "redacted_thinking"):
                    continue
                if isinstance(block.get("text"), str):
                    parts.append(block["text"])
                elif isinstance(block.get("content"), str):
                    parts.append(block["content"])
        return "".join(parts)
    return ""


def anthropic_to_openai(body):
    """Translate an Anthropic /v1/messages request into OpenAI /v1/chat/completions."""
    messages = []
    system = body.get("system")
    if system:
        txt = _flatten_text(system)
        if txt:
            messages.append({"role": "system", "content": txt})
    for msg in body.get("messages") or []:
        role = msg.get("role") or "user"
        messages.append({"role": role, "content": _flatten_text(msg.get("content"))})
    out = {
        "model": body.get("model"),
        "messages": messages,
        "stream": bool(body.get("stream")),
    }
    if body.get("max_tokens") is not None:
        out["max_tokens"] = body["max_tokens"]
    for k in ("temperature", "top_p"):
        if body.get(k) is not None:
            out[k] = body[k]
    if body.get("stop_sequences"):
        out["stop"] = body["stop_sequences"]
    return out


def openai_to_anthropic(resp_json, model):
    """Translate a buffered OpenAI chat completion into an Anthropic Message."""
    choices = resp_json.get("choices") or []
    text = ""
    finish = "stop"
    if choices:
        msg = choices[0].get("message") or {}
        text = msg.get("content") or ""
        finish = choices[0].get("finish_reason") or "stop"
    stop_reason = "max_tokens" if finish == "length" else "end_turn"
    usage = resp_json.get("usage") or {}
    in_tok = int(usage.get("prompt_tokens") or 0)
    out_tok = int(usage.get("completion_tokens") or 0)
    return {
        "id": resp_json.get("id") or ("msg_" + uuid.uuid4().hex[:16]),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [{"type": "text", "text": text}],
        "stop_reason": stop_reason,
        "stop_sequence": None,
        "usage": {"input_tokens": in_tok, "output_tokens": out_tok},
    }


def iter_anthropic_sse(openai_lines, model, record, started=None):
    """Yield Anthropic SSE byte frames from an iterable of OpenAI SSE lines.
    When STARTED (a time.monotonic value) is given, the first content chunk
    sets record["ttft_ms"]."""
    msg_id = "msg_" + uuid.uuid4().hex[:16]
    yield _sse("message_start", {
        "type": "message_start",
        "message": {
            "id": msg_id,
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": [],
            "stop_reason": None,
            "stop_sequence": None,
            "usage": {"input_tokens": 0, "output_tokens": 0},
        },
    })
    yield _sse("content_block_start", {
        "type": "content_block_start",
        "index": 0,
        "content_block": {"type": "text", "text": ""},
    })
    stop_reason = "end_turn"
    for raw_line in openai_lines:
        line = raw_line.strip()
        if not line.startswith(b"data:"):
            continue
        data = line[5:].strip()
        if not data or data == b"[DONE]":
            continue
        try:
            obj = json.loads(data)
        except ValueError:
            continue
        if started is not None and record.get("ttft_ms") is None and chunk_has_content(obj):
            record["ttft_ms"] = int((time.monotonic() - started) * 1000)
        usage = obj.get("usage")
        if isinstance(usage, dict):
            if "prompt_tokens" in usage:
                record["prompt_tokens"] = usage["prompt_tokens"]
            if "completion_tokens" in usage:
                record["completion_tokens"] = usage["completion_tokens"]
        choices = obj.get("choices") or []
        if choices:
            delta = choices[0].get("delta") or {}
            txt = delta.get("content")
            if txt:
                yield _sse("content_block_delta", {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "text_delta", "text": txt},
                })
            if choices[0].get("finish_reason") == "length":
                stop_reason = "max_tokens"
    yield _sse("content_block_stop", {"type": "content_block_stop", "index": 0})
    yield _sse("message_delta", {
        "type": "message_delta",
        "delta": {"stop_reason": stop_reason, "stop_sequence": None},
        "usage": {"output_tokens": int(record.get("completion_tokens") or 0)},
    })
    yield _sse("message_stop", {"type": "message_stop"})


def responses_to_openai(body):
    """Translate an OpenAI /v1/responses request into /v1/chat/completions."""
    messages = []
    if body.get("instructions"):
        messages.append({"role": "system", "content": str(body["instructions"])})
    inp = body.get("input")
    if isinstance(inp, str):
        messages.append({"role": "user", "content": inp})
    elif isinstance(inp, list):
        for item in inp:
            if isinstance(item, str):
                messages.append({"role": "user", "content": item})
            elif isinstance(item, dict):
                # Reasoning items carry encrypted content the backend cannot
                # verify; skip them rather than failing (issue #40, parity
                # with the Rust protocol adapters).
                if item.get("type") == "reasoning":
                    continue
                role = item.get("role") or "user"
                messages.append({"role": role, "content": _flatten_text(item.get("content"))})
    out = {
        "model": body.get("model"),
        "messages": messages,
        "stream": bool(body.get("stream")),
    }
    if body.get("max_output_tokens") is not None:
        out["max_tokens"] = body["max_output_tokens"]
    for k in ("temperature", "top_p"):
        if body.get(k) is not None:
            out[k] = body[k]
    return out


def openai_to_responses(resp_json, model):
    """Translate a buffered OpenAI chat completion into an OpenAI Responses object."""
    choices = resp_json.get("choices") or []
    text = ""
    if choices:
        msg = choices[0].get("message") or {}
        text = msg.get("content") or ""
    usage = resp_json.get("usage") or {}
    in_tok = int(usage.get("prompt_tokens") or 0)
    out_tok = int(usage.get("completion_tokens") or 0)
    total_tok = int(usage.get("total_tokens") or (in_tok + out_tok))
    resp_id = resp_json.get("id") or ("resp_" + uuid.uuid4().hex[:16])
    return {
        "id": resp_id,
        "object": "response",
        "status": "completed",
        "model": model,
        "output_text": text,
        "output": [
            {
                "id": "msg_" + uuid.uuid4().hex[:16],
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": [{"type": "output_text", "text": text, "annotations": []}],
            }
        ],
        "usage": {
            "input_tokens": in_tok,
            "output_tokens": out_tok,
            "total_tokens": total_tok,
        },
    }


def iter_responses_sse(openai_lines, model, record, started=None):
    """Yield OpenAI Responses SSE byte frames from an iterable of OpenAI SSE
    lines. When STARTED (a time.monotonic value) is given, the first content
    chunk sets record["ttft_ms"]."""
    resp_id = "resp_" + uuid.uuid4().hex[:16]
    yield _sse("response.created", {
        "type": "response.created",
        "response": {"id": resp_id, "object": "response", "status": "in_progress", "model": model, "output": []},
    })
    chunks = []
    for raw_line in openai_lines:
        line = raw_line.strip()
        if not line.startswith(b"data:"):
            continue
        data = line[5:].strip()
        if not data or data == b"[DONE]":
            continue
        try:
            obj = json.loads(data)
        except ValueError:
            continue
        if started is not None and record.get("ttft_ms") is None and chunk_has_content(obj):
            record["ttft_ms"] = int((time.monotonic() - started) * 1000)
        usage = obj.get("usage")
        if isinstance(usage, dict):
            if "prompt_tokens" in usage:
                record["prompt_tokens"] = usage["prompt_tokens"]
            if "completion_tokens" in usage:
                record["completion_tokens"] = usage["completion_tokens"]
        choices = obj.get("choices") or []
        if choices:
            delta = choices[0].get("delta") or {}
            txt = delta.get("content")
            if txt:
                chunks.append(txt)
                yield _sse("response.output_text.delta", {
                    "type": "response.output_text.delta",
                    "delta": txt,
                })
    full_text = "".join(chunks)
    in_tok = int(record.get("prompt_tokens") or 0)
    out_tok = int(record.get("completion_tokens") or 0)
    yield _sse("response.completed", {
        "type": "response.completed",
        "response": {
            "id": resp_id,
            "object": "response",
            "status": "completed",
            "model": model,
            "output_text": full_text,
            "usage": {"input_tokens": in_tok, "output_tokens": out_tok, "total_tokens": in_tok + out_tok},
        },
    })


def _sse(event, obj):
    return ("event: %s\ndata: %s\n\n" % (event, json.dumps(obj))).encode("utf-8")
