# tests/test_http_security.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Black-box tests for the issue #53 localhost hardening: the strict Host
allowlist (DNS-rebinding defense), the CSRF and JSON Content-Type gauntlet on
mutations and WebSocket upgrades, admin-token enforcement on /admin/live,
runtime webhook SSRF lockdown, webhook env-var/ca_cert rules, callback-URL
validation, and the node agent guard. Non-loopback targets use TEST-NET
addresses that are never routable.

Two shared loopback gateways back these tests, started the same way as
test_events_http (LOCAILITY_GATEWAY_CMD selects the gateway under test, so CI
exercises the Rust implementation too): gateway A carries no admin token and
holds the Host and webhook allowlists; gateway B carries a configured admin
token for the live-view tests. A Python node agent subprocess covers the
node-agent guard."""

import json
import os
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any, Dict, List, Optional

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

REPO_ROOT = Path(__file__).resolve().parents[1]

from tests.fake_backend import FakeBackend  # noqa: E402
from tests.test_gateway_http import free_port, http_request  # noqa: E402

# TEST-NET-2 addresses: never routable, safe as webhook/callback targets.
NON_LOOPBACK_HOOK = "http://198.51.100.10/hook"
CALLBACK_URL_REJECT = "http://198.51.100.30/notify"

ADMIN_TOKEN_ENV = "LOCAILITY_HTTPSEC_ADMIN"
ADMIN_TOKEN = "httpsec-blackbox-token-0123456789"

TRUSTED_HOST = "trusted.example"  # gateway A allowed_hosts entry
HOOK_EXACT_HOST = "hooks.example.com"  # webhook_allowed_hosts entry
HOOK_WILDCARD_ENTRY = "*.sub.example.com"  # webhook_allowed_hosts wildcard

# Shared gateway state, filled by setUpModule.
_GW: Dict[str, Any] = {}


def raw_request(port: int, lines: List[str], body: bytes = b""):
    """Send a hand-built HTTP/1.1 request (full control over Host and other
    headers) and return (status, lowercased-headers dict, body bytes)."""
    sock = socket.create_connection(("127.0.0.1", port), timeout=5)
    sock.settimeout(5)
    try:
        request = ("\r\n".join(lines) + "\r\n\r\n").encode("ascii")
        sock.sendall(request + body)
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
        head, _, rest = buf.partition(b"\r\n\r\n")
        status = int(head.split(b"\r\n", 1)[0].split(b" ", 2)[1])
        headers = {}
        for line in head.split(b"\r\n")[1:]:
            name, _, value = line.partition(b":")
            headers[name.decode("latin1").strip().lower()] = \
                value.decode("latin1").strip()
        need = int(headers.get("content-length", "0"))
        while len(rest) < need:
            chunk = sock.recv(4096)
            if not chunk:
                break
            rest += chunk
        return status, headers, rest[:need]
    finally:
        sock.close()


def _wait_healthy(base_url: str, proc: subprocess.Popen) -> None:
    deadline = time.monotonic() + 15
    last = None
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            out = proc.stdout.read() if proc.stdout else ""
            raise RuntimeError("process exited early:\n%s" % out)
        try:
            if http_request(base_url + "/health", timeout=2)[0] == 200:
                return
            last = "not healthy yet"
        except OSError as exc:
            last = str(exc)
        time.sleep(0.1)
    raise RuntimeError("service not healthy within 15s (last: %s)" % last)


def _cleanup_service(svc: Dict[str, Any]) -> None:
    """Stop one spawned service and remove its temp dir (the same cleanup
    tearDownModule does per key), so a service that never becomes healthy
    does not leak its subprocess or its pipe."""
    proc = svc.get("proc")
    if proc is not None and proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
    if proc is not None and proc.stdout is not None:
        proc.stdout.close()
    shutil.rmtree(svc.get("tmp", ""), ignore_errors=True)


def _spawn(cmd: List[str], env: Dict[str, str]) -> subprocess.Popen:
    return subprocess.Popen(cmd, cwd=str(REPO_ROOT), env=env,
                            stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True)


def _start_gateway(cfg: Dict[str, Any],
                   env_extra: Optional[Dict[str, str]] = None) -> Dict[str, Any]:
    port = free_port()
    tmp = tempfile.mkdtemp(prefix="locaility-httpsec-")
    config_path = os.path.join(tmp, "config.json")
    state_dir = os.path.join(tmp, "state")
    cfg = dict(cfg)
    gateway = dict(cfg.get("gateway") or {})
    gateway.setdefault("port", port)
    cfg["gateway"] = gateway
    cfg.setdefault("runtime", "static")
    with open(config_path, "w", encoding="utf-8") as fh:
        json.dump(cfg, fh)

    env = dict(os.environ)
    env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
    env["LOCAILITY_STATE"] = state_dir
    env.pop("LOCAILITY_ADMIN_TOKEN", None)  # gateway A admin stays open
    env.update(env_extra or {})
    cmd_env = os.environ.get("LOCAILITY_GATEWAY_CMD")
    if cmd_env:
        cmd = shlex.split(cmd_env.format(config=config_path, state=state_dir),
                          posix=sys.platform != "win32")
    else:
        cmd = [sys.executable, "-m", "locaility.gateway",
               "--config", config_path, "--state-dir", state_dir]
    proc = _spawn(cmd, env)
    gw = {"port": port, "tmp": tmp, "proc": proc,
          "base_url": "http://127.0.0.1:%d" % port}
    try:
        _wait_healthy(gw["base_url"], proc)
    except Exception:
        # Never become healthy: clean up so the subprocess does not leak.
        _cleanup_service(gw)
        raise
    return gw


def _start_node_agent() -> Dict[str, Any]:
    port = free_port()
    tmp = tempfile.mkdtemp(prefix="locaility-httpsec-node-")
    config_path = os.path.join(tmp, "config.json")
    with open(config_path, "w", encoding="utf-8") as fh:
        json.dump({
            "runtime": "llamacpp",
            "slots": [{"name": "slot1", "role": "general", "memory_gib": 10}],
            "models": {},
        }, fh)
    env = dict(os.environ)
    env["PYTHONPATH"] = SRC_DIR + os.pathsep + env.get("PYTHONPATH", "")
    env["LOCAILITY_STATE"] = os.path.join(tmp, "state")
    env.pop("LOCAILITY_ADMIN_TOKEN", None)
    proc = _spawn([sys.executable, "-m", "locaility.node_agent",
                   "--host", "127.0.0.1", "--port", str(port),
                   "--config", config_path], env)
    node = {"port": port, "tmp": tmp, "proc": proc,
            "base_url": "http://127.0.0.1:%d" % port}
    try:
        _wait_healthy(node["base_url"], proc)
    except Exception:
        # Never become healthy: clean up so the subprocess does not leak.
        _cleanup_service(node)
        raise
    return node


def _base_cfg(fake_url: str) -> Dict[str, Any]:
    return {
        "gateway": {"queue_timeout_s": 2, "max_queue": 3},
        "slots": [{
            "name": "slot1", "role": "general", "memory_gib": 10,
            "max_concurrency": 1, "tensor_parallel_size": 1,
        }],
        "models": {
            "alpha": {"memory_gib": 8, "url": fake_url, "load_delay_ms": 100},
        },
    }


def setUpModule():
    fake = FakeBackend().start()
    _GW["fake"] = fake
    try:
        cfg_a = _base_cfg(fake.url)
        cfg_a["gateway"]["allowed_hosts"] = [TRUSTED_HOST]
        cfg_a["gateway"]["webhook_allowed_hosts"] = [HOOK_EXACT_HOST,
                                                     HOOK_WILDCARD_ENTRY]
        cfg_b = _base_cfg(fake.url)
        cfg_b["gateway"]["admin_token_env"] = ADMIN_TOKEN_ENV
        _GW["a"] = _start_gateway(cfg_a)
        _GW["b"] = _start_gateway(cfg_b, {ADMIN_TOKEN_ENV: ADMIN_TOKEN})
        _GW["node"] = _start_node_agent()
    except Exception:
        tearDownModule()
        raise


def tearDownModule():
    for key in ("a", "b", "node"):
        svc = _GW.get(key)
        if svc is not None:
            _cleanup_service(svc)
    fake = _GW.get("fake")
    if fake is not None:
        fake.stop()


class HostAllowlistTests(unittest.TestCase):
    """The strict Host allowlist: loopback and allowlisted hosts pass,
    everything else (including rebinding hostnames and subdomains of an
    allowlisted name) is rejected with 403 host_forbidden."""

    def get(self, host_header: Optional[str], extra: Optional[List[str]] = None):
        port = _GW["a"]["port"]
        lines = ["GET /health HTTP/1.1", "Connection: close"]
        if host_header is not None:
            lines.append("Host: %s" % host_header)
        lines.extend(extra or [])
        return raw_request(port, lines)

    def test_loopback_and_allowlisted_hosts_pass(self):
        port = _GW["a"]["port"]
        for host in ("127.0.0.1:%d" % port, "localhost", "[::1]:%d" % port,
                     TRUSTED_HOST, TRUSTED_HOST.upper()):
            status, _, _ = self.get(host)
            self.assertEqual(status, 200, "Host %r rejected" % host)

    def test_unlisted_host_rejected(self):
        status, _, body = self.get("evil.example")
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "host_forbidden")

    def test_allowlist_is_exact_not_wildcard(self):
        # A subdomain of an allowlisted name must not pass: wildcards would
        # reintroduce DNS rebinding through attacker-controlled subdomains.
        status, _, body = self.get("sub." + TRUSTED_HOST)
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "host_forbidden")

    def test_missing_host_rejected(self):
        status, _, body = self.get(None)
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "host_forbidden")

    def test_duplicate_host_rejected(self):
        port = _GW["a"]["port"]
        status, _, body = self.get(
            "127.0.0.1:%d" % port, extra=["Host: 127.0.0.1:%d" % port])
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "host_forbidden")

    def test_malformed_host_rejected(self):
        port = _GW["a"]["port"]
        for bad in ("host:port:x", "bad host", "user@evil.example",
                    "user@127.0.0.1:%d" % port):
            status, _, body = self.get(bad)
            self.assertEqual(status, 403, "Host %r accepted" % bad)
            self.assertEqual(json.loads(body)["error"]["code"], "host_forbidden")


class CsrfContentTypeTests(unittest.TestCase):
    """Mutations and WebSocket upgrades face the CSRF gauntlet (Sec-Fetch-Site,
    Origin) and the JSON-only Content-Type rule."""

    def post_reload(self, **headers):
        return http_request(_GW["a"]["base_url"] + "/admin/reload",
                            method="POST", headers=headers)

    def test_cross_site_fetch_metadata_rejected(self):
        status, _, body = self.post_reload(**{"Sec-Fetch-Site": "cross-site"})
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "csrf_forbidden")

    def test_cross_site_origin_rejected(self):
        port = _GW["a"]["port"]
        for origin in ("http://evil.example", "https://evil.example/path",
                       "http://127.0.0.1:%d/path" % port,
                       "http://127.0.0.1:",
                       "null", "file:///etc/passwd"):
            status, _, body = self.post_reload(**{"Origin": origin})
            self.assertEqual(status, 403, "Origin %r accepted" % origin)
            self.assertEqual(json.loads(body)["error"]["code"], "csrf_forbidden")

    def test_duplicate_csrf_headers_rejected(self):
        port = _GW["a"]["port"]
        status, _, body = raw_request(port, [
            "POST /admin/reload HTTP/1.1",
            "Host: 127.0.0.1:%d" % port,
            "Origin: http://127.0.0.1:%d" % port,
            "Origin: http://evil.example:%d" % port,
            "Content-Length: 0",
        ])
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "csrf_forbidden")

        status, _, body = raw_request(port, [
            "POST /admin/reload HTTP/1.1",
            "Host: 127.0.0.1:%d" % port,
            "Sec-Fetch-Site: same-origin",
            "Sec-Fetch-Site: cross-site",
            "Content-Length: 0",
        ])
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "csrf_forbidden")

    def test_ipv6_same_origin_passes(self):
        port = _GW["a"]["port"]
        status, _, _ = raw_request(port, [
            "POST /admin/reload HTTP/1.1",
            "Host: [::1]:%d" % port,
            "Origin: http://[::1]:%d" % port,
            "Sec-Fetch-Site: same-origin",
            "Content-Length: 0",
        ])
        self.assertEqual(status, 200)

    def test_foreign_but_allowlisted_origin_rejected(self):
        # The Origin host passes the allowlist but does not match the request
        # Host, so it is still cross-site from the gateway's point of view.
        status, _, body = self.post_reload(
            **{"Origin": "http://" + TRUSTED_HOST})
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "csrf_forbidden")

    def test_origin_port_must_match(self):
        port = _GW["a"]["port"]
        status, _, body = self.post_reload(
            **{"Origin": "http://127.0.0.1:%d" % (port + 1)})
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "csrf_forbidden")

    def test_same_origin_and_originless_requests_pass(self):
        port = _GW["a"]["port"]
        status, _, _ = self.post_reload(
            **{"Origin": "http://127.0.0.1:%d" % port,
               "Sec-Fetch-Site": "same-origin"})
        self.assertEqual(status, 200)
        # Non-browser clients send no Origin at all and still pass.
        status, _, _ = self.post_reload()
        self.assertEqual(status, 200)

    def test_ws_upgrade_cross_site_rejected(self):
        port = _GW["a"]["port"]
        lines = ["GET /dashboard/ws HTTP/1.1",
                 "Host: 127.0.0.1:%d" % port,
                 "Upgrade: websocket", "Connection: Upgrade",
                 "Sec-Fetch-Site: cross-site"]
        status, _, body = raw_request(port, lines)
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "csrf_forbidden")

    def test_ws_upgrade_same_origin_reaches_handshake(self):
        # Same-origin upgrade passes the gauntlet and is rejected by the WS
        # handshake itself (no Sec-WebSocket-Key), not by the security layer.
        port = _GW["a"]["port"]
        lines = ["GET /dashboard/ws HTTP/1.1",
                 "Host: 127.0.0.1:%d" % port,
                 "Upgrade: websocket", "Connection: Upgrade",
                 "Origin: http://127.0.0.1:%d" % port]
        status, _, _ = raw_request(port, lines)
        self.assertEqual(status, 400)

    def test_non_json_content_type_rejected(self):
        status, _, body = self.post_reload(**{"Content-Type": "text/plain"})
        self.assertEqual(status, 415)
        self.assertEqual(json.loads(body)["error"]["code"],
                         "unsupported_media_type")

    def test_json_and_vendor_json_content_types_pass(self):
        status, _, _ = self.post_reload(**{"Content-Type": "application/json"})
        self.assertEqual(status, 200)
        status, _, _ = self.post_reload(
            **{"Content-Type": "application/vnd.api+json"})
        self.assertEqual(status, 200)

    def test_missing_content_type_with_body_rejected(self):
        port = _GW["a"]["port"]
        lines = ["POST /admin/reload HTTP/1.1",
                 "Host: 127.0.0.1:%d" % port,
                 "Content-Length: 2", "Connection: close"]
        status, _, body = raw_request(port, lines, body=b"{}")
        self.assertEqual(status, 415)
        self.assertEqual(json.loads(body)["error"]["code"],
                         "unsupported_media_type")

    def test_missing_content_type_empty_body_passes(self):
        port = _GW["a"]["port"]
        lines = ["POST /admin/reload HTTP/1.1",
                 "Host: 127.0.0.1:%d" % port, "Connection: close"]
        status, _, _ = raw_request(port, lines)
        self.assertEqual(status, 200)


class LiveTokenTests(unittest.TestCase):
    """/admin/live enforces admin auth first: with a configured token, even
    loopback clients must present it (no live-view token bypass)."""

    def get_live(self, gw: Dict[str, Any], token: Optional[str] = None):
        headers = {"Authorization": "Bearer %s" % token} if token else {}
        return http_request(gw["base_url"] + "/admin/live", headers=headers)

    def test_open_gateway_serves_live_without_token(self):
        status, _, body = self.get_live(_GW["a"])
        self.assertEqual(status, 200)
        json.loads(body)  # valid JSON payload

    def test_token_required_even_from_loopback(self):
        gw = _GW["b"]
        status, _, _ = self.get_live(gw)
        self.assertEqual(status, 401)
        status, _, _ = self.get_live(gw, token="wrong-token")
        self.assertEqual(status, 401)

    def test_valid_token_gets_live(self):
        status, _, body = self.get_live(_GW["b"], token=ADMIN_TOKEN)
        self.assertEqual(status, 200)
        json.loads(body)  # valid JSON payload
        # Non-admin endpoints stay open with or without the token.
        status, _, _ = http_request(_GW["b"]["base_url"] + "/health")
        self.assertEqual(status, 200)


class WebhookLockdownTests(unittest.TestCase):
    """Runtime webhook registration lockdown (issue #53): target hosts must be
    loopback or allowlisted, secret env vars must be namespaced under
    LOCAILITY_WEBHOOK_, and ca_cert cannot be set. Static config webhooks are
    unaffected by these rules (they never reach this handler)."""

    def add_hook(self, hook_id: str, **fields):
        body = {"id": hook_id, "events": ["slot.open"]}
        body.update(fields)
        return http_request(_GW["a"]["base_url"] + "/admin/webhooks",
                            method="POST", body=body)

    def delete_hook(self, hook_id: str):
        return http_request(
            _GW["a"]["base_url"] + "/admin/webhooks/" + hook_id,
            method="DELETE")

    def assert_rejected(self, status, body, needle: str):
        self.assertEqual(status, 400)
        self.assertIn(needle, json.loads(body)["error"]["message"])

    def test_loopback_hook_registers(self):
        hook_url = "http://127.0.0.1:9/hook"  # discard port, never dispatched
        status, _, body = self.add_hook("sec-hook-ok", url=hook_url)
        self.assertEqual(status, 201)
        self.assertEqual(json.loads(body)["webhook"]["id"], "sec-hook-ok")
        status, _, _ = self.delete_hook("sec-hook-ok")
        self.assertEqual(status, 200)

    def test_namespaced_env_vars_pass(self):
        status, _, body = self.add_hook(
            "sec-hook-env", url="http://127.0.0.1:9/hook",
            token_env="LOCAILITY_WEBHOOK_TOKEN",
            signing_key_env="LOCAILITY_WEBHOOK_SIG")
        self.assertEqual(status, 201)
        self.delete_hook("sec-hook-env")

    def test_unnamespaced_env_vars_rejected(self):
        for fields in ({"token_env": "MY_TOKEN"},
                       {"token_env": "LOCAILITY_ADMIN_TOKEN"},
                       {"signing_key_env": "hook-sig"}):
            status, _, body = self.add_hook("sec-hook-bad-env",
                                            url="http://127.0.0.1:9/hook",
                                            **fields)
            self.assert_rejected(status, body, "LOCAILITY_WEBHOOK_")

    def test_ca_cert_rejected(self):
        status, _, body = self.add_hook(
            "sec-hook-ca", url="http://127.0.0.1:9/hook",
            ca_cert="/tmp/attacker-ca.pem")
        self.assert_rejected(status, body, "ca_cert")

    def test_plaintext_non_loopback_message_preserved(self):
        # The node transport rule runs first, so the existing plaintext error
        # message is unchanged.
        status, _, body = self.add_hook("sec-hook-plain",
                                        url=NON_LOOPBACK_HOOK)
        self.assert_rejected(status, body, "plaintext")

    def test_non_allowlisted_hosts_rejected(self):
        for hook_id, url in (
                ("sec-hook-ssrf", NON_LOOPBACK_HOOK),  # allowlisted? no
                ("sec-hook-apex", "http://example.com/hook"),  # wildcard apex
                ("sec-hook-other", "http://other.example.com/hook")):
            status, _, body = self.add_hook(
                hook_id, url=url, allow_plaintext=True)
            self.assert_rejected(status, body, "webhook_allowed_hosts")

    def test_allowlisted_hosts_pass(self):
        for hook_id, url in (
                ("sec-hook-exact", "http://" + HOOK_EXACT_HOST + "/hook"),
                ("sec-hook-sub", "http://deep.sub.example.com/hook")):
            status, _, body = self.add_hook(
                hook_id, url=url, allow_plaintext=True)
            self.assertEqual(status, 201, "%s: %s" % (hook_id, body))
            self.delete_hook(hook_id)

    def test_rejected_hooks_never_registered(self):
        status, _, body = self.add_hook("sec-hook-ssrf", url=NON_LOOPBACK_HOOK)
        self.assertEqual(status, 400)
        status, _, body = http_request(
            _GW["a"]["base_url"] + "/admin/webhooks")
        self.assertEqual(status, 200)
        ids = [hook["id"] for hook in json.loads(body)["webhooks"]]
        for hook_id in ("sec-hook-ssrf", "sec-hook-bad-env", "sec-hook-ca",
                        "sec-hook-plain", "sec-hook-apex", "sec-hook-other"):
            self.assertNotIn(hook_id, ids)


class CallbackUrlTests(unittest.TestCase):
    """One-shot X-LOCAILITY-Callback-Url targets face the same host
    allowlist; a rejected callback is skipped without breaking the request."""

    def chat(self, callback_url: Optional[str]):
        headers = {}
        if callback_url:
            headers["X-LOCAILITY-Callback-Url"] = callback_url
        status, _, body = http_request(
            _GW["a"]["base_url"] + "/v1/chat/completions", method="POST",
            body={"model": "alpha",
                  "messages": [{"role": "user", "content": "hi"}]},
            headers=headers)
        return status, json.loads(body) if body else {}

    def test_rejected_callback_does_not_break_request(self):
        status, payload = self.chat(CALLBACK_URL_REJECT)
        self.assertEqual(status, 200)
        self.assertIn("choices", payload)
        status, _, _ = http_request(_GW["a"]["base_url"] + "/health")
        self.assertEqual(status, 200)  # gateway still healthy

    def test_loopback_callback_does_not_break_request(self):
        status, payload = self.chat("http://127.0.0.1:1/notify")
        self.assertEqual(status, 200)
        self.assertIn("choices", payload)

    def test_no_callback_header_still_works(self):
        status, payload = self.chat(None)
        self.assertEqual(status, 200)
        self.assertIn("choices", payload)


class NodeAgentGuardTests(unittest.TestCase):
    """The node agent runs the same Host allowlist and CSRF gauntlet."""

    def test_health_loopback_passes(self):
        status, _, _ = http_request(_GW["node"]["base_url"] + "/health")
        self.assertEqual(status, 200)

    def test_health_foreign_host_rejected(self):
        status, _, body = raw_request(
            _GW["node"]["port"],
            ["GET /health HTTP/1.1", "Host: evil.example",
             "Connection: close"])
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "host_forbidden")

    def test_cross_site_mutation_rejected(self):
        status, _, body = http_request(
            _GW["node"]["base_url"] + "/v1/chat/completions", method="POST",
            body={"model": "alpha", "messages": []},
            headers={"Sec-Fetch-Site": "cross-site"})
        self.assertEqual(status, 403)
        self.assertEqual(json.loads(body)["error"]["code"], "csrf_forbidden")


if __name__ == "__main__":
    unittest.main()
