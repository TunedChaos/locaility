# tests/distributed_support.py
"""Shared fixtures for the distributed routing tests (issue #1, Python parity
of Pass A). Not a test module: the name does not match unittest's "test*.py"
discovery pattern, so it is imported by test_distributed_routing.py and
test_distributed_routing_live.py instead of being collected on its own.

Remote-node fixtures use RFC 5737 documentation addresses (never routable) or
stopped fake backends (instant connection refusal); live test backends use
127.0.0.1. Tokens, signing keys, and signatures are never logged or echoed.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
SRC_DIR = str(REPO_ROOT / "src")
for _p in (str(REPO_ROOT), SRC_DIR, str(REPO_ROOT / "tests")):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tests.fake_backend import FakeBackend  # noqa: E402
from tests.test_gateway_http import free_port, http_request  # noqa: E402

# RFC 5737 documentation addresses: never routable, so a node url pointing
# here always fails its health probes (a dead node fixture).
DEAD_NODE_URL = "http://192.0.2.1:9"


def _node(name, url, **extra):
    entry = {"name": name, "url": url}
    entry.update(extra)
    return entry


class _MockController:
    """Mirrors tests/test_node_failover.py's _MockController: every model
    loads into every slot and the backend url is per-slot (unreachable on
    purpose; placement tests never send traffic)."""

    def __init__(self):
        self.loads = []

    def load(self, model_name, slot):
        self.loads.append((model_name, slot))
        return "http://mock-%s:18766" % slot

    def unload(self, model_name, slot):
        pass

    def api_model(self, model_name):
        return model_name


class _RecordingScheduler:
    """Records the failover transitions probe_seeds drives."""

    def __init__(self):
        self.up = []
        self.down = []

    def mark_node_up(self, node):
        self.up.append(node)

    def mark_node_down(self, node):
        self.down.append(node)


class _FakeServer:
    """Minimal server stand-in for discover_into and the refresh loop."""

    def __init__(self, cfg):
        self.cfg = cfg
        self.discovered_nodes = set()
        self.scheduler = None
        self.node_health = None


class _LiveGateway:
    """The Python backup gateway on a free port, driven by a config file on
    disk (mirrors tests/test_node_failover_live.py's helper, trimmed to the
    read-only admin endpoints this suite needs)."""

    def __init__(self, cfg):
        self.tmp = tempfile.mkdtemp(prefix="locaility-live-dist-")
        self.port = free_port()
        self.config_path = os.path.join(self.tmp, "config.json")
        self.state_dir = os.path.join(self.tmp, "state")
        cfg = dict(cfg)
        gateway_cfg = dict(cfg.get("gateway") or {})
        gateway_cfg.setdefault("port", self.port)
        cfg["gateway"] = gateway_cfg
        cfg.setdefault("runtime", "static")
        with open(self.config_path, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)
        env = dict(os.environ)
        env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
        env["LOCAILITY_STATE"] = self.state_dir
        env.pop("LOCAILITY_ADMIN_TOKEN", None)  # admin stays open on loopback
        self.proc = subprocess.Popen(
            [sys.executable, "-m", "locaility.gateway",
             "--config", self.config_path, "--state-dir", self.state_dir],
            cwd=str(REPO_ROOT), env=env,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.base_url = "http://127.0.0.1:%d" % self.port
        self._wait_healthy()

    def _wait_healthy(self):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("gateway exited early")
            try:
                if http_request(self.base_url + "/health", timeout=1)[0] == 200:
                    return
            except OSError:
                pass
            time.sleep(0.1)
        raise RuntimeError("gateway not healthy within 10s")

    def nodes(self):
        status, _, body = http_request(self.base_url + "/admin/nodes")
        if status != 200:
            raise AssertionError("/admin/nodes returned %d" % status)
        return {entry["name"]: entry for entry in json.loads(body)["nodes"]}

    def discover(self):
        status, _, body = http_request(
            self.base_url + "/admin/nodes/discover", method="POST", body={})
        if status != 200:
            raise AssertionError("/admin/nodes/discover returned %d" % status)
        return json.loads(body)

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        shutil.rmtree(self.tmp, ignore_errors=True)