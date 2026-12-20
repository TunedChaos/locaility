# tests/test_live_ws.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Live view WebSocket tests (issue #17): streaming prompt/output and live push throttling.

Run with:  PYTHONPATH=src:. python3 -m pytest tests/test_live_ws.py -q
"""

import unittest

from tests.test_live import _LiveGatewayTestBase
from tests.ws_support import NODE, WsSession


@unittest.skipUnless(NODE, "node not installed")
class LiveWebSocketTests(_LiveGatewayTestBase):
    def test_ws_live_stream_shows_prompt_and_output(self):
        marker = "WSTREAMMARK-27182"
        content = "sleep:400 chunkgap:300 " + marker
        final = "echo: " + content

        with WsSession(self.port) as ws:
            status, _, _ = self.chat("alpha", content, extra={"stream": True})
            self.assertEqual(status, 200)

        msgs = ws.frames
        snapshots = [m for m in msgs if m.get("type") == "snapshot"]
        self.assertTrue(snapshots, msgs)
        live_in_snap = snapshots[0].get("live")
        self.assertIsInstance(live_in_snap, dict)
        self.assertTrue(live_in_snap["enabled"])
        self.assertIsInstance(live_in_snap["slots"], list)

        live_msgs = [m for m in msgs if m.get("type") == "live"]
        self.assertTrue(live_msgs, "no live pushes were sent: %s" % msgs)
        saw_content = False
        for msg in live_msgs:
            self.assertTrue(msg["enabled"])
            for entry in msg["slots"]:
                self.assertIn(marker, entry["prompt"])
                output = entry["output"]
                if output:
                    saw_content = True
                    self.assertTrue(final.startswith(output), output)
        self.assertTrue(saw_content,
                        "no live push ever carried output: %s" % live_msgs)

    def test_ws_live_pushes_are_throttled(self):
        # The fake backend streams 4 pieces with a 200 ms gap; live pushes
        # are coalesced to at most one per 100 ms window, so a handful of
        # pushes is the upper bound a 10 Hz throttle allows.
        marker = "WSTHROTTLE-83417"
        with WsSession(self.port) as ws:
            status, _, _ = self.chat("alpha", "sleep:300 chunkgap:200 " + marker,
                                     extra={"stream": True})
            self.assertEqual(status, 200)

        msgs = ws.frames
        live_msgs = [m for m in msgs if m.get("type") == "live"]
        self.assertTrue(live_msgs, msgs)
        self.assertLessEqual(len(live_msgs), 8)


if __name__ == "__main__":
    unittest.main()
