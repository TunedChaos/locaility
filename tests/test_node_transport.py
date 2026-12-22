# tests/test_node_transport.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Transport security tests (issue #5): HMAC-SHA256 signing, replay
protection, node URL validation, and a live signed worker round-trip.
Mirrors gateway/src/node_transport.rs expectations for parity."""

import json
import os
import sys
import threading
import unittest
import urllib.error
import urllib.request
from contextlib import redirect_stderr
from email.message import Message
from http.server import ThreadingHTTPServer
from io import StringIO
from pathlib import Path
from typing import Optional

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import node_agent, node_transport as nt, nodes  # noqa: E402

TEST_TOKEN_ENV = "LOCAILITY_TEST_TRANSPORT_TOKEN"
TEST_KEY = "transport-test-key"


def _signed_headers(
    method: str,
    url: str,
    body: bytes,
    key: str = TEST_KEY,
    ts: Optional[str] = None,
    nonce: Optional[str] = None,
) -> dict:
    """Build a full signed header dict (bearer + the three signature headers)."""
    ts = ts if ts is not None else str(nt.now_unix_s())
    nonce = nonce if nonce is not None else nt.generate_nonce()
    canonical = nt.canonical_request(
        method, nt.url_path_and_query(url), ts, nonce, body
    )
    sig = nt.hmac_sha256(key.encode("utf-8"), canonical.encode("utf-8")).hex()
    return {
        "Content-Type": "application/json",
        "Authorization": "Bearer " + TEST_KEY,
        nt.HEADER_TIMESTAMP: ts,
        nt.HEADER_NONCE: nonce,
        nt.HEADER_SIGNATURE: nt.SIGNATURE_PREFIX + sig,
    }


class Sha256AndHmacTests(unittest.TestCase):
    def test_sha256_nist_vectors(self):
        self.assertEqual(
            nt.sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        )
        self.assertEqual(
            nt.sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
        self.assertEqual(
            nt.sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        )

    def test_hmac_rfc4231_vectors(self):
        self.assertEqual(
            nt.hmac_sha256(bytes([0x0B] * 20), b"Hi There").hex(),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
        )
        self.assertEqual(
            nt.hmac_sha256(b"Jefe", b"what do ya want for nothing?").hex(),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        )
        self.assertEqual(
            nt.hmac_sha256(bytes([0xAA] * 20), bytes([0xDD] * 50)).hex(),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
        )

    def test_canonical_request_format_matches_rust(self):
        # Exact parity string asserted by the Rust test suite.
        body = b'{"model":"m"}'
        canonical = nt.canonical_request("post", "/load?x=1", "1700000000", "abc123", body)
        self.assertEqual(
            canonical,
            "POST\n/load?x=1\n1700000000\nabc123\n" + nt.sha256_hex(body),
        )

    def test_url_path_and_query_extraction(self):
        self.assertEqual(nt.url_path_and_query("https://gpu-a:18770/load"), "/load")
        self.assertEqual(
            nt.url_path_and_query("http://127.0.0.1:1/slots?model=x"), "/slots?model=x"
        )
        self.assertEqual(nt.url_path_and_query("https://host"), "/")
        self.assertEqual(nt.url_path_and_query("https://host/#frag"), "/")

    def test_nonce_is_32_hex_chars_and_unique(self):
        seen = set()
        for _ in range(100):
            nonce = nt.generate_nonce()
            self.assertEqual(len(nonce), 32)
            int(nonce, 16)  # must be valid lowercase hex
            self.assertNotIn(nonce, seen)
            seen.add(nonce)


class SignedRequestHeadersTests(unittest.TestCase):
    def test_headers_verifiable_round_trip(self):
        url = "http://192.0.2.10:18770/load"
        body = b'{"model":"m","slot":"slot1"}'
        hdrs = _signed_headers("POST", url, body)
        msg = Message()
        for k, v in hdrs.items():
            msg[k] = v
        reason = nt.verify_request_signature(
            "POST",
            "/load",
            body,
            msg,
            [TEST_KEY],
            nt.DEFAULT_MAX_SKEW_S,
            nt.now_unix_s(),
            nt.ReplayCache(),
        )
        self.assertIsNone(reason)
        self.assertTrue(hdrs[nt.HEADER_SIGNATURE].startswith("v1="))
        self.assertEqual(len(hdrs[nt.HEADER_SIGNATURE]), 3 + 64)


class VerifyFailureTests(unittest.TestCase):
    def setUp(self):
        self.url = "http://192.0.2.10:18770/load"
        self.body = b'{"model":"m"}'
        self.now = nt.now_unix_s()
        self.cache = nt.ReplayCache()

    def _verify(self, hdrs, body=None, keys=None, now=None):
        return nt.verify_request_signature(
            "POST",
            "/load",
            self.body if body is None else body,
            hdrs,
            keys if keys is not None else [TEST_KEY],
            nt.DEFAULT_MAX_SKEW_S,
            self.now if now is None else now,
            self.cache,
        )

    def test_tampered_body_rejected(self):
        hdrs = _signed_headers("POST", self.url, self.body)
        self.assertIsNotNone(self._verify(hdrs, body=b'{"model":"x"}'))

    def test_wrong_key_rejected(self):
        hdrs = _signed_headers("POST", self.url, self.body, key="other-key")
        self.assertIsNotNone(self._verify(hdrs))

    def test_rotation_accepts_second_key(self):
        hdrs = _signed_headers("POST", self.url, self.body, key="new-key")
        self.assertIsNone(self._verify(hdrs, keys=["old-key", "new-key"]))

    def test_stale_and_future_timestamps_rejected(self):
        stale = _signed_headers("POST", self.url, self.body, ts=str(self.now - 3600))
        self.assertEqual(self._verify(stale), "stale or future timestamp")
        future = _signed_headers("POST", self.url, self.body, ts=str(self.now + 3600))
        self.assertEqual(self._verify(future), "stale or future timestamp")

    def test_missing_and_partial_headers_rejected(self):
        self.assertEqual(self._verify({}), "missing signature headers")
        partial = _signed_headers("POST", self.url, self.body)
        del partial[nt.HEADER_NONCE]
        self.assertEqual(self._verify(partial), "missing signature headers")

    def test_bad_nonce_rejected(self):
        empty = _signed_headers("POST", self.url, self.body, nonce="")
        self.assertEqual(self._verify(empty), "invalid nonce")
        long = _signed_headers("POST", self.url, self.body, nonce="x" * 129)
        self.assertEqual(self._verify(long), "invalid nonce")

    def test_bad_signature_prefix_rejected(self):
        hdrs = _signed_headers("POST", self.url, self.body)
        hdrs[nt.HEADER_SIGNATURE] = "v2=" + hdrs[nt.HEADER_SIGNATURE][3:]
        self.assertEqual(self._verify(hdrs), "invalid signature")

    def test_replayed_nonce_rejected(self):
        hdrs = _signed_headers("POST", self.url, self.body)
        self.assertIsNone(self._verify(hdrs))
        self.assertEqual(self._verify(hdrs), "replayed nonce")

    def test_error_strings_never_leak_secrets(self):
        hdrs = _signed_headers("POST", self.url, self.body, key="secret-key-material")
        reason = self._verify(hdrs, keys=["public-key"])
        self.assertIsNotNone(reason)
        self.assertNotIn("secret-key-material", reason)
        self.assertNotIn(hdrs[nt.HEADER_SIGNATURE], reason)


class ReplayCacheTests(unittest.TestCase):
    def test_prunes_out_of_window_entries(self):
        cache = nt.ReplayCache()
        now = 1_000_000
        # Record an entry with an old timestamp, then check with a far-future
        # now: the old entry is pruned, so the nonce is fresh again.
        self.assertIsNone(cache.check_and_record("n1", now - 100, now, 300))
        self.assertIsNone(cache.check_and_record("n1", now + 10_000, now + 10_000, 300))

    def test_bounds_evict_oldest(self):
        cache = nt.ReplayCache()
        now = nt.now_unix_s()
        for i in range(nt.MAX_REPLAY_ENTRIES):
            self.assertIsNone(cache.check_and_record("n%d" % i, now, now, 300))
        self.assertEqual(len(cache), nt.MAX_REPLAY_ENTRIES)
        # One more entry evicts the oldest; len stays at the bound.
        self.assertIsNone(cache.check_and_record("overflow", now, now, 300))
        self.assertEqual(len(cache), nt.MAX_REPLAY_ENTRIES)
        # The evicted oldest nonce is accepted again.
        self.assertIsNone(cache.check_and_record("n0", now, now, 300))


class HeaderLookupTests(unittest.TestCase):
    def test_case_insensitive_dict_and_message(self):
        hdrs = {"X-Locaility-Nonce": "abc"}
        self.assertEqual(nt.header_get(hdrs, "x-locaility-nonce"), "abc")
        self.assertIsNone(nt.header_get(hdrs, "x-locaility-signature"))
        msg = Message()
        msg["X-Locaility-Timestamp"] = "1700000000"
        self.assertEqual(nt.header_get(msg, "x-locaility-timestamp"), "1700000000")
        self.assertTrue(nt.has_any_signature_header(msg))
        self.assertFalse(nt.has_any_signature_header({}))


class UrlValidationTests(unittest.TestCase):
    def test_https_always_allowed(self):
        self.assertIsNone(nt.validate_node_transport_url("https://gpu-a:18770/load", False))

    def test_loopback_http_allowed(self):
        for url in (
            "http://127.0.0.1:18770/slots",
            "http://localhost:18770/slots",
            "http://[::1]:18770/slots",
            "http://127.5.5.5:18770/slots",
        ):
            self.assertIsNone(nt.validate_node_transport_url(url, False), url)

    def test_non_loopback_http_refused_without_opt_in(self):
        for url in (
            "http://192.0.2.10:18770/load",
            "http://198.51.100.10:18770/load",
            "http://gpu-a.example.com:18770/load",
        ):
            reason = nt.validate_node_transport_url(url, False)
            self.assertIsNotNone(reason, url)
            self.assertIn("plaintext http", reason)

    def test_non_loopback_http_allowed_with_opt_in(self):
        self.assertIsNone(
            nt.validate_node_transport_url("http://192.0.2.10:18770/load", True)
        )

    def test_bad_scheme_and_missing_scheme_refused(self):
        self.assertIsNotNone(nt.validate_node_transport_url("ftp://host/load", False))
        self.assertIsNotNone(nt.validate_node_transport_url("gpu-a:18770/load", False))


class NodeAgentCoordinatorUrlTests(unittest.TestCase):
    """The worker's --coordinator-event-url transport check: plaintext http on
    a non-loopback coordinator needs --allow-plaintext (or --allow-insecure-
    lan), mirroring the Rust node agent's wiring. TEST-NET addresses only."""

    URL = "http://192.0.2.60:18770/events/intake"  # TEST-NET-2, never routable

    def test_plaintext_coordinator_refused_without_opt_in(self):
        reason = nt.validate_node_transport_url(self.URL, False)
        self.assertIsNotNone(reason)
        self.assertIn("plaintext http", reason)

    def test_opt_in_wiring_accepts_with_allow_plaintext(self):
        args = node_agent.build_parser().parse_args(
            ["--coordinator-event-url", self.URL, "--allow-plaintext"])
        self.assertTrue(args.allow_plaintext)
        self.assertIsNone(nt.validate_node_transport_url(
            args.coordinator_event_url,
            allow_plaintext=args.allow_plaintext or args.allow_insecure_lan,
        ))

    def test_opt_in_wiring_refuses_without_either_flag(self):
        args = node_agent.build_parser().parse_args(
            ["--coordinator-event-url", self.URL])
        self.assertIsNotNone(nt.validate_node_transport_url(
            args.coordinator_event_url,
            allow_plaintext=args.allow_plaintext or args.allow_insecure_lan,
        ))

    def test_main_exits_2_with_stderr_message(self):
        # Loopback host so auth passes; the coordinator URL is the refusal.
        # main() must fail before binding anything.
        err = StringIO()
        with redirect_stderr(err):
            code = node_agent.main(["--coordinator-event-url", self.URL])
        self.assertEqual(code, 2)
        self.assertIn("plaintext http", err.getvalue())


class RequireSignedDefaultsTests(unittest.TestCase):
    def test_matrix(self):
        # Non-loopback, no insecure-LAN, no unsigned, keys present: on.
        self.assertTrue(nt.default_require_signed("192.0.2.10", False, False, True))
        # Loopback: off (open loopback setups keep working).
        self.assertFalse(nt.default_require_signed("127.0.0.1", False, False, True))
        self.assertFalse(nt.default_require_signed("localhost", False, False, True))
        # Opt-outs and missing keys: off.
        self.assertFalse(nt.default_require_signed("192.0.2.10", True, False, True))
        self.assertFalse(nt.default_require_signed("192.0.2.10", False, True, True))
        self.assertFalse(nt.default_require_signed("192.0.2.10", False, False, False))


class NormalizeNodesTransportTests(unittest.TestCase):
    def test_carries_transport_fields(self):
        cfg = {
            "nodes": {
                "gpu1": {
                    "url": "https://gpu-a:18770",
                    "allow_plaintext": True,
                    "ca_cert": "/etc/locaility/ca.pem",
                    "signing_key_env": "SIGN_KEYS",
                }
            }
        }
        entry = nodes.normalize_nodes(cfg)["gpu1"]
        self.assertTrue(entry["allow_plaintext"])
        self.assertEqual(entry["ca_cert"], "/etc/locaility/ca.pem")
        self.assertEqual(entry["signing_key_env"], "SIGN_KEYS")

    def test_defaults(self):
        entry = nodes.normalize_nodes({"nodes": {"gpu1": {"url": "http://x:1"}}})["gpu1"]
        self.assertFalse(entry["allow_plaintext"])
        self.assertIsNone(entry["ca_cert"])
        self.assertIsNone(entry["signing_key_env"])


class NodeClientValidationTests(unittest.TestCase):
    def test_refuses_plaintext_non_loopback_before_connecting(self):
        client = nodes.NodeClient(
            {"name": "gpu1", "url": "http://192.0.2.10:18770"}
        )
        with self.assertRaises(RuntimeError) as ctx:
            client.slots()
        self.assertIn("plaintext http", str(ctx.exception))

    def test_signing_keys_fall_back_to_token_env(self):
        client = nodes.NodeClient(
            {"name": "gpu1", "url": "http://127.0.0.1:1", "token_env": TEST_TOKEN_ENV}
        )
        os.environ[TEST_TOKEN_ENV] = "tok-a,tok-b"
        self.addCleanup(os.environ.pop, TEST_TOKEN_ENV, None)
        self.assertEqual(client._signing_keys(), ["tok-a", "tok-b"])
        # A dedicated signing_key_env that is unset yields no keys, even when
        # the bearer token env is populated (no silent fallback to tokens).
        client2 = nodes.NodeClient(
            {
                "name": "gpu1",
                "url": "http://127.0.0.1:1",
                "token_env": TEST_TOKEN_ENV,
                "signing_key_env": "LOCAILITY_TEST_ABSENT_KEY_ENV",
            }
        )
        self.assertEqual(client2._signing_keys(), [])


class StubService:
    """Minimal node service for live handler tests (no runtime needed)."""

    def handle_health(self):
        return {"status": "ok"}

    def handle_hardware(self):
        return {"gpus": []}

    def handle_slots(self):
        return {"slots": [], "assignments": {}}

    def handle_load(self, payload):
        return {"url": "http://127.0.0.1:9", "model": payload.get("model")}

    def handle_unload(self, payload):
        return {"ok": True}

    def handle_down(self):
        return {"ok": True}


class LiveSignedWorkerTests(unittest.TestCase):
    """Real local worker: signed coordinator requests accepted, bad ones 401."""

    def setUp(self):
        os.environ[TEST_TOKEN_ENV] = TEST_KEY
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), node_agent.NodeHTTPHandler)
        self.server.service = StubService()
        self.server.expected_token = TEST_KEY
        self.server.node_id = None
        self.server.require_signed = True
        self.server.signing_keys = [TEST_KEY]
        self.server.max_skew_s = nt.DEFAULT_MAX_SKEW_S
        self.server.replay_cache = nt.ReplayCache()
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)
        os.environ.pop(TEST_TOKEN_ENV, None)

    def _url(self, path):
        return "http://127.0.0.1:%d%s" % (self.port, path)

    def _send(self, method, path, headers, body=None):
        req = urllib.request.Request(
            self._url(path), data=body, method=method, headers=headers
        )
        try:
            with urllib.request.urlopen(req, timeout=5) as resp:
                return resp.status, json.loads(resp.read().decode() or "{}")
        except urllib.error.HTTPError as exc:
            try:
                return exc.code, json.loads(exc.read().decode() or "{}")
            finally:
                exc.close()

    def test_signed_client_request_accepted(self):
        client = nodes.NodeClient(
            {"name": "gpu1", "url": self._url(""), "token_env": TEST_TOKEN_ENV}
        )
        status, body = self._send(
            "GET",
            "/slots",
            _signed_headers("GET", self._url("/slots"), b""),
        )
        self.assertEqual(status, 200)
        self.assertEqual(body.get("slots"), [])
        # The real client round-trips too (signs every request).
        self.assertEqual(client.slots()["slots"], [])

    def test_unsigned_request_rejected_when_required(self):
        status, body = self._send(
            "GET", "/slots", {"Authorization": "Bearer " + TEST_KEY}
        )
        self.assertEqual(status, 401)
        self.assertEqual(body["error"]["message"], "signed request required")

    def test_tampered_body_rejected(self):
        body = b'{"model":"m","slot":"slot1"}'
        status, resp = self._send(
            "POST",
            "/load",
            _signed_headers("POST", self._url("/load"), body),
            body=b'{"model":"m","slot":"slot2"}',
        )
        self.assertEqual(status, 401)
        self.assertEqual(resp["error"]["message"], "invalid signature")

    def test_replayed_request_rejected(self):
        body = b'{"model":"m","slot":"slot1"}'
        hdrs = _signed_headers("POST", self._url("/load"), body)
        self.assertEqual(self._send("POST", "/load", hdrs, body=body)[0], 200)
        status, resp = self._send("POST", "/load", hdrs, body=body)
        self.assertEqual(status, 401)
        self.assertEqual(resp["error"]["message"], "replayed nonce")

    def test_health_stays_unauthenticated(self):
        status, body = self._send("GET", "/health", {})
        self.assertEqual(status, 200)
        self.assertEqual(body["status"], "ok")


if __name__ == "__main__":
    unittest.main()