# src/locaility/sanitize.py
"""Request sanitizer for the Python backup gateway (parity with gateway/src/sanitize.rs).

Issue #40: strips foreign provider reasoning and thought signature material
from proxied request bodies before they reach a backend. Providers such as
Gemini, Anthropic, and OpenAI Responses attach opaque signature blobs
("thought_signature", "encrypted_content") that local backends cannot verify
and often reject on replay. Plain text, thinking/summary text, and tool call
structures are preserved; only the opaque signature material is removed.
"""

# Opaque signature fields removed wherever they appear.
OPAQUE_KEYS = frozenset((
    "thought_signature",
    "thoughtSignature",
    "thought_signatures",
    "thoughtSignatures",
    "reasoning_signature",
    "reasoningSignature",
    "encrypted_reasoning",
    "encryptedReasoning",
))

# Fields stripped from reasoning/thinking objects.
REASONING_KEYS = frozenset(("signature", "encrypted_content", "encryptedContent"))

# Types that mark an object as reasoning/thinking material.
REASONING_TYPES = frozenset(("thinking", "thought", "reasoning", "redacted_thinking"))

# Top-level keys whose schemas must never be touched.
SKIPPED_TOP_KEYS = frozenset(("tools", "tool_choice", "response_format"))

# Provider wrapper object keys removed when signature stripping empties them.
WRAPPER_KEYS = frozenset((
    "extra_content",
    "provider_metadata",
    "providerMetadata",
    "provider_options",
    "providerOptions",
    "google",
    "vertex",
    "anthropic",
    "openai",
))

# Keys whose non-empty text makes a reasoning object readable.
TEXT_KEYS = ("text", "thinking", "content", "summary")


def sanitize_request(body):
    """Strip foreign reasoning/signature material from a request body.

    Mutates `body` in place (it is a freshly parsed request body, so no
    shared references are touched) and returns `(body, removed)`, where
    `removed` is the number of removals so callers can decide whether to
    re-serialize. Mirrors sanitize_request in gateway/src/sanitize.rs.
    """
    removed, _emptied = _clean_value(body, False, True)
    return body, removed


def _clean_value(value, in_array, top):
    """Clean one value; returns (removed, emptied).

    `in_array` marks array elements ("data" of a redacted_thinking element
    is left in place because the element itself is dropped whole). `top`
    marks the request root, where tool schema keys are skipped. `emptied`
    marks values that became empty containers strictly from signature
    stripping, which is what triggers wrapper cleanup.
    """
    if isinstance(value, dict):
        return _clean_object(value, in_array, top)
    if isinstance(value, list):
        return _clean_array(value)
    return 0, False


def _clean_object(obj, in_array, top):
    removed = 0
    was_nonempty = bool(obj)
    reasoning = _is_reasoning_object(obj)
    redacted = obj.get("type") == "redacted_thinking"
    drop_keys = []
    for key, val in list(obj.items()):
        if top and key in SKIPPED_TOP_KEYS:
            continue
        if (
            key in OPAQUE_KEYS
            or (reasoning and key in REASONING_KEYS)
            or (redacted and not in_array and key == "data")
        ):
            removed += 1
            drop_keys.append(key)
            continue
        child_removed, child_emptied = _clean_value(val, in_array, False)
        removed += child_removed
        # A provider wrapper object that became empty strictly because
        # stripping removed its signature fields is dropped with its key.
        # Non-wrapper keys (such as "content", "parts", or "messages") and
        # pre-existing empty containers are preserved.
        if child_emptied and key in WRAPPER_KEYS:
            drop_keys.append(key)
            removed += 1
    for key in drop_keys:
        obj.pop(key, None)
    return removed, (not obj) and was_nonempty and removed > 0


def _clean_array(items):
    removed = 0
    was_nonempty = bool(items)
    kept = []
    for item in items:
        # redacted_thinking elements are dropped whole, signature or not.
        if isinstance(item, dict) and item.get("type") == "redacted_thinking":
            removed += 1
            continue
        item_removed, item_emptied = _clean_value(item, True, False)
        removed += item_removed
        # Reasoning elements left without readable text are noise; so are
        # objects that became {} strictly from signature removal.
        unreadable = (
            isinstance(item, dict)
            and item.get("type") == "reasoning"
            and not _has_readable_text(item)
        )
        if item_emptied or unreadable:
            removed += 1
            continue
        kept.append(item)
    items[:] = kept
    return removed, (not items) and was_nonempty and removed > 0


def _is_reasoning_object(obj):
    """True when an object is reasoning material: its type says so or it
    carries a "thinking"/"thought" marker (Gemini parts use `thought: true`)."""
    obj_type = obj.get("type")
    return (
        (isinstance(obj_type, str) and obj_type in REASONING_TYPES)
        or "thinking" in obj
        or "thought" in obj
    )


def _has_readable_text(value):
    """True when the value still carries readable text under one of TEXT_KEYS."""
    if not isinstance(value, dict):
        return False
    for key in TEXT_KEYS:
        field = value.get(key)
        if isinstance(field, str):
            if field:
                return True
        elif isinstance(field, list):
            for item in field:
                if isinstance(item, str):
                    if item:
                        return True
                elif isinstance(item, dict):
                    text = item.get("text")
                    if isinstance(text, str) and text:
                        return True
    return False
