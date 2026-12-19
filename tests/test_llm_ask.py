# tests/test_llm_ask.py
"""Unit tests for src/locaility/llm_ask.py, mirroring the #[cfg(test)] mod
tests in gateway/src/cli_ask.rs (issue #19: client agent tagging)."""

import os
import sys
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

from locaility import llm_ask  # noqa: E402


class ResolveAgentTests(unittest.TestCase):
    def test_flag_env_then_default(self):
        # One test owns LOCAILITY_AGENT so parallel tests never race on it,
        # mirroring resolve_agent_flag_env_then_default in cli_ask.rs.
        env = mock.patch.dict(os.environ)
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("LOCAILITY_AGENT", None)
        # Explicit value wins over everything.
        self.assertEqual(llm_ask.resolve_agent("flag-agent", "llm-ask"), "flag-agent")
        # Empty or whitespace-only explicit values fall through.
        self.assertEqual(llm_ask.resolve_agent("", "llm-ask"), "llm-ask")
        self.assertEqual(llm_ask.resolve_agent("   ", "llm-ask"), "llm-ask")
        # Env wins over the default when no explicit value.
        os.environ["LOCAILITY_AGENT"] = "env-agent"
        self.assertEqual(llm_ask.resolve_agent(None, "llm-ask"), "env-agent")
        # Explicit still beats env.
        self.assertEqual(llm_ask.resolve_agent("flag-agent", "llm-ask"), "flag-agent")
        # Empty explicit falls back to env.
        self.assertEqual(llm_ask.resolve_agent("", "llm-ask"), "env-agent")
        # An empty env value falls through to the default.
        os.environ["LOCAILITY_AGENT"] = ""
        self.assertEqual(llm_ask.resolve_agent(None, "llm-ask"), "llm-ask")
        # Values are stripped before use.
        os.environ["LOCAILITY_AGENT"] = " env-agent "
        self.assertEqual(llm_ask.resolve_agent(None, "llm-ask"), "env-agent")
        self.assertEqual(llm_ask.resolve_agent(" flag-agent ", "llm-ask"), "flag-agent")


class ParserAgentFlagTests(unittest.TestCase):
    def test_agent_flag_parsed(self):
        args = llm_ask.build_parser().parse_intermixed_args(["qwen4", "--agent", "my-agent", "hi"])
        self.assertEqual(args.agent, "my-agent")
        # Without the flag the agent stays unset for later resolution.
        args = llm_ask.build_parser().parse_intermixed_args(["qwen4", "hi"])
        self.assertIsNone(args.agent)


def _completion(answer="hello"):
    """A minimal OpenAI-compatible chat completion response."""
    return {"choices": [{"message": {"content": answer}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2}}


class SessionAgentRecordingTests(unittest.TestCase):
    """The resolved agent must reach the wire (X-LOCAILITY-Agent) and the
    direct-mode usage record (issue #19). The runtime is mocked because a
    static gateway config has no Python runtime; Session only holds it."""

    def _session(self, gateway_up):
        with mock.patch.object(llm_ask.paths, "load_config", return_value={}), \
                mock.patch.object(llm_ask, "get_runtime", return_value=mock.Mock()), \
                mock.patch.object(llm_ask.gwclient, "is_up", return_value=gateway_up), \
                mock.patch.object(llm_ask.gwclient, "url", return_value="http://gw.invalid"):
            return llm_ask.Session(agent="recorder")

    def test_direct_mode_sends_agent_header_and_records_it(self):
        session = self._session(gateway_up=False)
        with mock.patch.object(session, "load"), \
                mock.patch.object(session, "post", return_value=_completion()) as post, \
                mock.patch.object(llm_ask, "append_usage") as record:
            answer, _ = session.ask("mymodel", None, "hi", 100, None, False, None)
        self.assertEqual(answer, "hello")
        # The request carries the agent header.
        self.assertEqual(session.headers["X-LOCAILITY-Agent"], "recorder")
        # The direct usage record names the agent (gateway is down, so the
        # client writes the row itself).
        self.assertTrue(record.called)
        rec = record.call_args[0][0]
        self.assertEqual(rec["agent"], "recorder")
        self.assertEqual(rec["model"], "mymodel")
        self.assertEqual(rec["outcome"], "ok")

    def test_gateway_mode_sets_header_but_lets_gateway_record(self):
        session = self._session(gateway_up=True)
        with mock.patch.object(session, "post", return_value=_completion()), \
                mock.patch.object(llm_ask, "append_usage") as record:
            session.ask("mymodel", None, "hi", 100, None, False, None)
        # With the gateway up the client still tags the request, but the
        # gateway writes its own usage row from the header, so the client
        # must not double-record.
        self.assertEqual(session.headers["X-LOCAILITY-Agent"], "recorder")
        self.assertFalse(record.called)


if __name__ == "__main__":
    unittest.main()