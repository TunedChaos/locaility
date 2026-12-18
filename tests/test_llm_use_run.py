# tests/test_llm_use_run.py
"""Tests for the Python backup `llm-use run` build/log wrapper."""

import contextlib
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src"))

from locaility import llm_use  # noqa: E402


class LlmUseRunTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="locaility-run-test-")
        self.env = mock.patch.dict(os.environ, {"LOCAILITY_STATE": self.tmp})
        self.env.start()

    def tearDown(self):
        self.env.stop()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_parse_run_args_preserves_child_flags(self):
        opts = llm_use.parse_run_args(
            ["--keep-loaded", "--nice", "0", "--tail", "15", "--log", "~/b.log",
             "--", "tool", "--slot", "slot1", "--allow-download"],
            state_dir=self.tmp,
        )
        self.assertTrue(opts["keep_loaded"])
        self.assertEqual(opts["nice"], 0)
        self.assertEqual(opts["tail"], 15)
        self.assertTrue(opts["log_path"].endswith("b.log"))
        self.assertEqual(opts["cmd"], ["tool", "--slot", "slot1", "--allow-download"])

    def test_main_run_captures_stdout_stderr_and_returns_exit_code(self):
        log_path = os.path.join(self.tmp, "logs", "build.log")
        script = "import sys; print('out_line'); print('err_line', file=sys.stderr)"
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code = llm_use.main(
                ["run", "--keep-loaded", "--nice", "0", "--log", log_path,
                 "--", sys.executable, "-c", script]
            )
        self.assertEqual(code, 0)
        with open(log_path, encoding="utf-8") as f:
            txt = f.read()
        self.assertIn("out_line", txt)
        self.assertIn("err_line", txt)

        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            code = llm_use.main(
                ["run", "--keep-loaded", "--nice", "0", "--tail", "5", "--log", log_path,
                 "--", sys.executable, "-c",
                 "import sys; print('boom_line', file=sys.stderr); sys.exit(9)"]
            )
        self.assertEqual(code, 9)
        self.assertIn("last 1 lines", err.getvalue())
        self.assertIn("boom_line", err.getvalue())

    def test_main_run_unloads_when_config_exists_and_keep_loaded_false(self):
        log_path = os.path.join(self.tmp, "out.log")
        with mock.patch.object(llm_use, "_unload_for_build") as unload, \
                contextlib.redirect_stderr(io.StringIO()):
            code = llm_use.main(
                ["run", "--nice", "0", "--log", log_path,
                 "--", sys.executable, "-c", "print('ok')"]
            )
        self.assertEqual(code, 0)
        unload.assert_called_once()

    def test_main_run_json_notify_url_and_on_done(self):
        import urllib.request

        log_path = os.path.join(self.tmp, "logs", "json.log")
        marker = os.path.join(self.tmp, "done.json")
        on_done_cmd = '%s -c "import sys,os; open(sys.argv[1],\'w\').write(os.environ[\'LOCAILITY_STATUS\']+\'|\'+sys.stdin.read())" %s' % (
            sys.executable, marker
        )
        fake_resp = mock.MagicMock()
        fake_resp.status = 200
        fake_resp.__enter__.return_value = fake_resp
        fake_resp.__exit__.return_value = False
        captured = {}

        def fake_urlopen(req, timeout=15):
            captured["url"] = req.full_url
            captured["auth"] = req.headers.get("Authorization")
            captured["body"] = json.loads(req.data.decode("utf-8"))
            return fake_resp

        out = io.StringIO()
        with mock.patch.dict(os.environ, {"LOCAILITY_NOTIFY_TOKEN": "tok99"}), \
                mock.patch.object(urllib.request, "urlopen", side_effect=fake_urlopen), \
                contextlib.redirect_stdout(out), \
                contextlib.redirect_stderr(io.StringIO()):
            code = llm_use.main(
                ["run", "--keep-loaded", "--nice", "0", "--json",
                 "--notify-url", "http://example.invalid/done",
                 "--on-done", on_done_cmd,
                 "--log", log_path,
                 "--", sys.executable, "-c", "print('json_run_ok')"]
            )
        self.assertEqual(code, 0)
        summary = json.loads(out.getvalue().strip())
        self.assertEqual(summary["status"], "ok")
        self.assertEqual(summary["exit_code"], 0)
        self.assertEqual(captured["url"], "http://example.invalid/done")
        self.assertEqual(captured["auth"], "Bearer tok99")
        self.assertEqual(captured["body"]["exit_code"], 0)
        with open(marker, encoding="utf-8") as f:
            txt = f.read()
        self.assertTrue(txt.startswith("ok|"))
        self.assertIn('"status": "ok"', txt)


if __name__ == "__main__":
    unittest.main()
