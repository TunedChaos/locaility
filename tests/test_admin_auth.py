# SPDX-License-Identifier: AGPL-3.0-or-later
"""Admin token handling and networked bind defaults (issue #6)."""
from __future__ import annotations

import os
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "src"))

from locaility import gateway as pygw  # noqa: E402


class AdminAuthTests(unittest.TestCase):
    def test_loopback_allowed_without_token(self):
        for host in ("127.0.0.1", "::1", "localhost"):
            ok, msg = pygw.validate_gateway_auth(host, "LOCAILITY_ADMIN_TOKEN", None, False)
            self.assertTrue(ok, host)
            self.assertIsNone(msg)

    def test_non_loopback_refused_without_token(self):
        ok, msg = pygw.validate_gateway_auth("0.0.0.0", "LOCAILITY_ADMIN_TOKEN", None, False)
        self.assertFalse(ok)
        self.assertIn("refusing to bind", msg)
        self.assertIn("LOCAILITY_ADMIN_TOKEN", msg)
        ok_ws, _ = pygw.validate_gateway_auth("0.0.0.0", "LOCAILITY_ADMIN_TOKEN", "   ", False)
        self.assertFalse(ok_ws)

    def test_non_loopback_allowed_with_strong_token(self):
        ok, msg = pygw.validate_gateway_auth(
            "0.0.0.0", "LOCAILITY_ADMIN_TOKEN", "0123456789abcdef0123456789abcdef", False
        )
        self.assertTrue(ok)
        self.assertIsNone(msg)

    def test_short_token_warns_without_leaking_value(self):
        ok, msg = pygw.validate_gateway_auth("0.0.0.0", "LOCAILITY_ADMIN_TOKEN", "shorttok", False)
        self.assertTrue(ok)
        self.assertIn("shorter than", msg)
        self.assertNotIn("shorttok", msg)

    def test_allow_insecure_lan_opt_in_warns(self):
        ok, msg = pygw.validate_gateway_auth("0.0.0.0", "LOCAILITY_ADMIN_TOKEN", None, True)
        self.assertTrue(ok)
        self.assertIn("allow_insecure_lan", msg)

    def test_check_bearer_constant_time_and_case_insensitive(self):
        self.assertTrue(pygw._check_bearer("Bearer secret-token", "secret-token"))
        self.assertTrue(pygw._check_bearer("bearer   secret-token  ", "secret-token"))
        self.assertFalse(pygw._check_bearer("Bearer wrong", "secret-token"))
        self.assertFalse(pygw._check_bearer("Basic secret-token", "secret-token"))
        self.assertFalse(pygw._check_bearer(None, "secret-token"))


if __name__ == "__main__":
    unittest.main()
