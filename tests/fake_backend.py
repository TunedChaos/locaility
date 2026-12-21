# tests/fake_backend.py
"""A fake OpenAI-compatible backend for the gateway black-box tests.

Runs a small ThreadingHTTPServer on 127.0.0.1 that answers the three
proxied endpoints with deterministic replies. Every chat-completions
call is recorded in `.calls` as (time.time(), model, last-message
content) so tests can assert ordering and timing, and the full
request body is recorded in `.bodies` (index-aligned with `.calls`)
so tests can assert on what the gateway actually forwarded (issue #40
sanitization checks).

Transport-failure injection (issue #2 failover tests): `fail_first_post(n)`
drops the next n chat POST connections without answering (pre-header
transport failure), and `fail_next_stream(n)` sends the headers plus first
SSE chunk of the next n streamed replies and then resets the connection
mid-stream. Counters are set on the backend object by in-process tests.

Runnable standalone:  python3 tests/fake_backend.py --port 8123
"""

import argparse
import json
import re
import socket
import struct
import threading
import time
import socketserver
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class _QuietServer(ThreadingHTTPServer):
    def server_bind(self):
        # Avoid the slow getfqdn() lookup in HTTPServer.server_bind (macOS CI).
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


_SLEEP_RE = re.compile(r"sleep:(\d+)")
# Opt-in stagger for streamed chunks ("chunkgap:<ms>" in the prompt): each
# SSE piece is flushed with a pause after it, so tests can observe partial
# output while the stream is still open (live view, issue #17).
_CHUNKGAP_RE = re.compile(r"chunkgap:(\d+)")
# Opt-in delay for non-streamed replies ("bodygap:<ms>" in the prompt): the
# response headers go out immediately, then the body waits, so tests can
# observe the gateway's live slot while the reply is still in flight.
_BODYGAP_RE = re.compile(r"bodygap:(\d+)")

_CHUNK_FIELDS = ("id", "object", "model", "choices")

# Pause between the headers and the mid-stream reset (issue #2 injection):
# long enough for the gateway to hold the 200 headers and start reading the
# body, so the failure lands mid-stream rather than before the headers.
_STREAM_DROP_PAUSE_S = 0.3


def _usage(prompt_tokens, completion_tokens):
    return {
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "total_tokens": prompt_tokens + completion_tokens,
    }


def _chunk(model, piece, prompt_tokens=None):
    """One SSE chat-completion chunk; the last piece carries the stop
    finish_reason and the usage block."""
    chunk = {
        "id": "fake",
        "object": "chat.completion.chunk",
        "model": model,
        "choices": [
            {
                "index": 0,
                "delta": {"role": "assistant", "content": piece},
                "finish_reason": None,
            }
        ],
    }
    if prompt_tokens is not None:
        chunk["choices"][0]["finish_reason"] = "stop"
        chunk["usage"] = _usage(prompt_tokens, 3)
    return chunk


class FakeBackend:
    """Test double for an OpenAI-compatible model server."""

    def __init__(self):
        self.calls = []
        self.bodies = []
        self._lock = threading.Lock()
        self._server = None
        self._thread = None
        self.port = None
        self.url = None
        # Transport-failure injection budgets (issue #2 failover tests),
        # consumed by take_fail_first/take_fail_stream from the request
        # handlers under the same lock.
        self.fail_first_n = 0
        self.fail_stream_n = 0

    def fail_first_post(self, n=1):
        """Drop the next n chat POST connections without answering, so the
        gateway sees a pre-header transport failure and fails over."""
        with self._lock:
            self.fail_first_n = n

    def fail_next_stream(self, n=1):
        """Make the next n streamed chat replies send their headers and
        first SSE chunk and then reset the connection mid-stream."""
        with self._lock:
            self.fail_stream_n = n

    def take_fail_first(self):
        with self._lock:
            if self.fail_first_n > 0:
                self.fail_first_n -= 1
                return True
            return False

    def take_fail_stream(self):
        with self._lock:
            if self.fail_stream_n > 0:
                self.fail_stream_n -= 1
                return True
            return False

    def record(self, ts, model, content, body=None):
        with self._lock:
            self.calls.append((ts, model, content))
            self.bodies.append(body)

    def snapshot_calls(self):
        with self._lock:
            return list(self.calls)

    def snapshot_bodies(self):
        with self._lock:
            return list(self.bodies)

    def clear_calls(self):
        with self._lock:
            self.calls.clear()
            self.bodies.clear()

    def start(self, port=0):
        server = _QuietServer(("127.0.0.1", port), _Handler)
        server.daemon_threads = True
        server.backend = self
        self._server = server
        self.port = server.server_address[1]
        self.url = "http://127.0.0.1:%d" % self.port
        self._thread = threading.Thread(
            target=server.serve_forever, name="fake-backend", daemon=True
        )
        self._thread.start()
        return self

    def stop(self):
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
            self._server = None
        if self._thread is not None:
            self._thread.join(timeout=5)
            self._thread = None


class _Handler(BaseHTTPRequestHandler):
    # HTTP/1.0: the connection closes after every response, which keeps
    # the fake simple and matches "close connection after response".
    protocol_version = "HTTP/1.0"

    def log_message(self, fmt, *args):
        pass  # keep test output clean

    def do_GET(self):
        if self.path == "/health":
            # Health probe endpoint (issue #2): the coordinator's node health
            # loop probes GET <node url>/health, so a fake node must answer it.
            self._send_json(200, {"status": "ok"})
        else:
            self._send_json(
                404,
                {
                    "error": {
                        "message": "unknown path %s" % self.path,
                        "type": "invalid_request_error",
                        "code": "not_found",
                    }
                },
            )

    def do_POST(self):
        backend = self.server.backend
        length = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(length) if length else b""
        try:
            body = json.loads(raw.decode("utf-8")) if raw else {}
        except (ValueError, UnicodeDecodeError):
            body = {}
        model = body.get("model") or "fake"

        if self.path == "/v1/chat/completions":
            if backend.take_fail_first():
                # Issue #2 failover tests: drop the connection without
                # answering, so the gateway's send fails before any header
                # and it fails over to a healthy sibling.
                self._reset_connection()
                return
            self._chat(backend, body, model)
        elif self.path == "/v1/completions":
            self._completions(backend, body, model)
        elif self.path == "/v1/embeddings":
            self._embeddings(body, model)
        else:
            self._send_json(
                404,
                {
                    "error": {
                        "message": "unknown path %s" % self.path,
                        "type": "invalid_request_error",
                        "code": "not_found",
                    }
                },
            )

    def _last_content(self, body):
        messages = body.get("messages") or []
        if messages and isinstance(messages[-1], dict):
            content = messages[-1].get("content")
            if isinstance(content, str):
                return content
        return ""

    def _maybe_sleep(self, content):
        match = _SLEEP_RE.search(content or "")
        if match:
            time.sleep(int(match.group(1)) / 1000.0)

    def _chat(self, backend, body, model):
        content = self._last_content(body)
        self._maybe_sleep(content)
        backend.record(time.time(), model, content, body)
        if body.get("stream"):
            self._chat_stream(backend, model, content)
        else:
            self._chat_plain(model, content)

    def _chat_plain(self, model, content):
        prompt_tokens = len(content.split())
        payload_obj = {
            "id": "fake",
            "object": "chat.completion",
            "model": model,
            "choices": [
                {
                    "index": 0,
                    "message": {"role": "assistant", "content": "echo: " + content},
                    "finish_reason": "stop",
                }
            ],
            "usage": _usage(prompt_tokens, 3),
        }
        gap_match = _BODYGAP_RE.search(content or "")
        if not gap_match:
            self._send_json(200, payload_obj)
            return
        # Headers first, then a pause, then the body: the gateway starts live
        # tracking when the backend accepts the request (response headers),
        # so tests can watch the slot while the reply is still in flight.
        payload = json.dumps(payload_obj).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        time.sleep(int(gap_match.group(1)) / 1000.0)
        self.wfile.write(payload)

    def _chat_stream(self, backend, model, content):
        prompt_tokens = len(content.split())
        pieces = ["echo: ", content[:3], content[3:6], content[6:]]
        gap_match = _CHUNKGAP_RE.search(content or "")
        gap_s = int(gap_match.group(1)) / 1000.0 if gap_match else 0.0
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()
        if backend.take_fail_stream():
            # Issue #2 failover tests: the headers are out and the gateway is
            # reading the body; after a pause the connection resets, so the
            # failure lands mid-stream (after the 200 header) instead of a
            # clean EOF.
            time.sleep(_STREAM_DROP_PAUSE_S)
            self._sse_event(_chunk(model, pieces[0]))
            self._reset_connection()
            return
        try:
            for i, piece in enumerate(pieces):
                if gap_s and i > 0:
                    time.sleep(gap_s)
                chunk = _chunk(model, piece, prompt_tokens if i == len(pieces) - 1 else None)
                self._sse_event(chunk)
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def _reset_connection(self):
        """Close the connection with a TCP reset (SO_LINGER timeout 0)
        instead of a clean FIN, so the peer sees a transport error rather
        than EOF (issue #2 dropout injection)."""
        try:
            self.connection.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER,
                                       struct.pack("ii", 1, 0))
        except OSError:
            pass
        self.close_connection = True
        # Close the connection so the linger-0 timeout emits a TCP RST.
        # shutdown() is deliberately not used: it sends a clean FIN, which
        # the peer reads as EOF instead of a dropout. The handler teardown
        # flushes wfile before closing it, so wfile/rfile are left open here.
        try:
            self.connection.close()
        except OSError:
            pass

    def _sse_event(self, obj):
        self.wfile.write(b"data: " + json.dumps(obj).encode("utf-8") + b"\n\n")
        self.wfile.flush()

    def _completions(self, backend, body, model):
        prompt = body.get("prompt")
        if isinstance(prompt, list):
            prompt = " ".join(str(p) for p in prompt)
        prompt = prompt or ""
        backend.record(time.time(), model, prompt, body)
        prompt_tokens = len(prompt.split())
        self._send_json(
            200,
            {
                "id": "fake",
                "object": "text_completion",
                "model": model,
                "choices": [
                    {"index": 0, "text": "echo: " + prompt, "finish_reason": "stop"}
                ],
                "usage": _usage(prompt_tokens, 3),
            },
        )

    def _embeddings(self, body, model):
        inp = body.get("input")
        if isinstance(inp, str):
            texts = [inp]
        elif isinstance(inp, list):
            texts = [str(t) for t in inp]
        else:
            texts = []
        prompt_tokens = sum(len(t.split()) for t in texts) or 1
        self._send_json(
            200,
            {
                "object": "list",
                "model": model,
                "data": [
                    {"object": "embedding", "index": i, "embedding": [0.0, 0.1, 0.2]}
                    for i in range(len(texts))
                ],
                "usage": _usage(prompt_tokens, 0),
            },
        )

    def _send_json(self, status, obj):
        payload = json.dumps(obj).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def main(argv=None):
    parser = argparse.ArgumentParser(description="fake OpenAI-compatible backend")
    parser.add_argument("--port", type=int, default=0)
    args = parser.parse_args(argv)
    backend = FakeBackend().start(args.port)
    print("fake backend listening on %s" % backend.url, flush=True)
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        pass
    finally:
        backend.stop()


if __name__ == "__main__":
    main()