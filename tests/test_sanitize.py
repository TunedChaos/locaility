# tests/test_sanitize.py
"""Unit tests for the Python request sanitizer (issue #40).

Mirrors the Rust unit tests in gateway/src/sanitize.rs one for one so both
implementations are held to the same behavior.
"""

import os
import sys
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
SRC_DIR = os.path.join(ROOT, "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import sanitize


class SanitizeRequestTests(unittest.TestCase):
    def test_strips_gemini_bridge_signatures_from_chat_completions(self):
        body = {
            "model": "qwen4",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "calling",
                 "thought_signature": "msg-sig",
                 "tool_calls": [{"id": "c1", "type": "function",
                                 "function": {"name": "f", "arguments": "{}"}}],
                 "extra_content": {"google": {"thought_signature": "sig"}}},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"},
            ],
        }
        body, stripped = sanitize.sanitize_request(body)
        self.assertGreater(stripped, 0)
        # Text and tool call structure are preserved.
        self.assertEqual(body["messages"][1]["content"], "calling")
        self.assertEqual(body["messages"][1]["tool_calls"][0]["function"]["name"], "f")
        # Opaque keys and the emptied wrapper are gone.
        self.assertNotIn("thought_signature", body["messages"][1])
        self.assertNotIn("extra_content", body["messages"][1])

    def test_strips_gemini_contents_parts_keeps_thought_text_and_function_call(self):
        body = {
            "model": "gemini-2.5-pro",
            "contents": [
                {"role": "model", "parts": [
                    {"text": "visible reasoning", "thought": True},
                    {"functionCall": {"name": "f", "args": {"x": 1}},
                     "thoughtSignature": "sig1"},
                    {"thoughtSignature": "sig2"},
                ]},
            ],
        }
        body, stripped = sanitize.sanitize_request(body)
        self.assertGreater(stripped, 0)
        parts = body["contents"][0]["parts"]
        self.assertEqual(len(parts), 2)
        self.assertEqual(parts[0]["text"], "visible reasoning")
        self.assertEqual(parts[0]["thought"], True)
        self.assertEqual(parts[1]["functionCall"]["name"], "f")
        self.assertNotIn("thoughtSignature", parts[1])

    def test_strips_anthropic_thinking_and_redacted_blocks(self):
        body = {
            "model": "claude",
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "inner", "signature": "s"},
                    {"type": "redacted_thinking", "data": "opaque"},
                    {"type": "text", "text": "answer"},
                    {"type": "tool_use", "id": "t1", "name": "f", "input": {}},
                ]},
            ],
        }
        body, stripped = sanitize.sanitize_request(body)
        self.assertGreater(stripped, 0)
        blocks = body["messages"][0]["content"]
        self.assertEqual(len(blocks), 3)
        self.assertEqual(blocks[0], {"type": "thinking", "thinking": "inner"})
        self.assertEqual(blocks[1]["type"], "text")
        self.assertEqual(blocks[2]["type"], "tool_use")
        self.assertEqual(blocks[2]["name"], "f")

    def test_drops_redacted_thinking_data_only_outside_arrays(self):
        body = {"x": {"type": "redacted_thinking", "data": "blob"}}
        sanitize.sanitize_request(body)
        self.assertEqual(body["x"], {"type": "redacted_thinking"})

    def test_strips_responses_reasoning_items(self):
        body = {
            "model": "gpt-5",
            "input": [
                {"type": "reasoning", "id": "r1", "encrypted_content": "blob"},
                {"type": "reasoning", "id": "r2",
                 "summary": [{"type": "summary_text", "text": "plan"}],
                 "encrypted_content": "blob2"},
                {"type": "message", "role": "user", "content": "hi"},
                {"type": "function_call", "call_id": "c1", "name": "f",
                 "arguments": "{}"},
            ],
        }
        body, stripped = sanitize.sanitize_request(body)
        self.assertGreater(stripped, 0)
        inp = body["input"]
        # r1 lost its only payload and has no readable text: dropped.
        # r2 kept its summary minus the encrypted content.
        self.assertEqual(len(inp), 3)
        self.assertEqual(inp[0]["type"], "reasoning")
        self.assertEqual(inp[0]["summary"][0]["text"], "plan")
        self.assertNotIn("encrypted_content", inp[0])
        self.assertEqual(inp[1]["role"], "user")
        self.assertEqual(inp[2]["type"], "function_call")

    def test_leaves_tool_schemas_untouched(self):
        body = {
            "model": "qwen4",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {
                "name": "f",
                "parameters": {"type": "object",
                               "properties": {"thought_signature": {"type": "string"}}},
            }}],
            "tool_choice": "auto",
            "response_format": {"type": "json_object"},
        }
        body, stripped = sanitize.sanitize_request(body)
        self.assertEqual(stripped, 0)
        self.assertEqual(
            body["tools"][0]["function"]["parameters"]["properties"]["thought_signature"],
            {"type": "string"},
        )
        self.assertEqual(body["tool_choice"], "auto")
        self.assertEqual(body["response_format"], {"type": "json_object"})

    def test_preserves_pre_existing_empty_metadata(self):
        body = {
            "model": "qwen4",
            "messages": [{"role": "assistant", "content": "ok",
                          "provider_metadata": {}, "extra_content": {}}],
        }
        body, stripped = sanitize.sanitize_request(body)
        self.assertEqual(stripped, 0)
        self.assertIsInstance(body["messages"][0]["provider_metadata"], dict)
        self.assertIsInstance(body["messages"][0]["extra_content"], dict)

    def test_preserves_reasoning_content_and_summary_text(self):
        body = {
            "model": "qwen4",
            "messages": [{"role": "assistant", "reasoning_content": "deliberating",
                          "content": "done"}],
        }
        body, stripped = sanitize.sanitize_request(body)
        self.assertEqual(stripped, 0)
        self.assertEqual(body["messages"][0]["reasoning_content"], "deliberating")
        self.assertEqual(body["messages"][0]["content"], "done")

    def test_preserves_non_wrapper_array_key_when_emptied(self):
        body = {
            "model": "claude",
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "redacted_thinking", "data": "opaque"},
                ]},
            ],
        }
        body, stripped = sanitize.sanitize_request(body)
        self.assertGreater(stripped, 0)
        self.assertEqual(body["messages"][0]["content"], [])


if __name__ == "__main__":
    unittest.main()