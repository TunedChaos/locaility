# tests/ws_support.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Shared WebSocket test helpers for dashboard WebSocket tests."""

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
NODE = shutil.which("node")


def ws_collect(port, token=None, wait_ms=2500, ready_file=None):
    """Connect to /dashboard/ws with the Node test client and collect the
    messages it receives."""
    if not NODE:
        return []
    args = [
        NODE,
        str(REPO_ROOT / "tests" / "ws_client.mjs"),
        "ws://127.0.0.1:%d/dashboard/ws" % port,
        token or "",
        str(wait_ms),
    ]
    env = dict(os.environ)
    if ready_file:
        env["WS_READY_FILE"] = str(ready_file)
    out = subprocess.run(
        args,
        capture_output=True,
        text=True,
        timeout=wait_ms / 1000 + 15,
        env=env,
    )
    return json.loads(out.stdout or "[]")


class WsSession:
    """An active WebSocket connection to /dashboard/ws.

    Synchronizes startup using WS_READY_FILE so the caller can be certain
    the initial frame has been received and the socket is actively listening
    before triggering events.
    """

    def __init__(self, port, token=None, wait_ms=10000):
        self.port = port
        self.token = token
        self.wait_ms = wait_ms
        self.proc = None
        self.ready_file = None
        self.frames = []

    def __enter__(self):
        fd, self.ready_file = tempfile.mkstemp(prefix="locaility-ws-ready-")
        os.close(fd)
        if os.path.exists(self.ready_file):
            os.unlink(self.ready_file)

        env = dict(os.environ, WS_READY_FILE=self.ready_file)
        args = [
            NODE,
            str(REPO_ROOT / "tests" / "ws_client.mjs"),
            "ws://127.0.0.1:%d/dashboard/ws" % self.port,
            self.token or "",
            str(self.wait_ms),
        ]
        self.proc = subprocess.Popen(
            args,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=env,
        )

        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline and not os.path.exists(self.ready_file):
            if self.proc.poll() is not None:
                out, err = self.proc.communicate()
                raise RuntimeError(
                    "ws_client exited unexpectedly: stdout=%s stderr=%s"
                    % (out, err)
                )
            time.sleep(0.02)

        if not os.path.exists(self.ready_file):
            self.proc.terminate()
            raise TimeoutError("ws_client did not receive initial frame within 10s")

        return self

    def close(self, drain_s=0.2):
        if not self.proc:
            return
        if self.proc.poll() is None:
            if drain_s > 0:
                time.sleep(drain_s)
            if self.proc.stdin:
                try:
                    self.proc.stdin.write("exit\n")
                    self.proc.stdin.flush()
                    self.proc.stdin.close()
                except (BrokenPipeError, OSError):
                    pass
            try:
                stdout, _ = self.proc.communicate(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.terminate()
                try:
                    stdout, _ = self.proc.communicate(timeout=2)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    stdout, _ = self.proc.communicate()
        else:
            stdout, _ = self.proc.communicate()

        try:
            self.frames = json.loads(stdout or "[]")
        except Exception:
            self.frames = []
        self.proc = None

    def __exit__(self, exc_type, exc_val, exc_tb):
        try:
            self.close()
        finally:
            if self.ready_file and os.path.exists(self.ready_file):
                try:
                    os.unlink(self.ready_file)
                except OSError:
                    pass
