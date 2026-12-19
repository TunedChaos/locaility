# tests/test_review_packet.py
"""Unit tests for locaility review_packet, mirroring gateway/src/cli_review.rs tests."""

import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
sys.path.insert(0, os.path.join(ROOT, "src"))

from locaility import review_packet as rp


def _git(repo, *args):
    proc = subprocess.run(["git", "-C", repo, *args], capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError("git %s failed: %s" % (" ".join(args), proc.stderr))
    return proc.stdout


def init_repo(name):
    """Create a temp git repo with one commit and return its path."""
    repo = tempfile.mkdtemp(prefix="locaility-rp-%s-" % name)
    _git(repo, "init", "--quiet")
    _git(repo, "config", "user.email", "test@locaility.invalid")
    _git(repo, "config", "user.name", "LocAIlity Test")
    _git(repo, "config", "commit.gpgsign", "false")
    with open(os.path.join(repo, "a.txt"), "w", encoding="utf-8") as f:
        f.write("one\n")
    _git(repo, "add", "a.txt")
    _git(repo, "commit", "--quiet", "-m", "init")
    return repo


class ReviewPacketTests(unittest.TestCase):
    def setUp(self):
        self.tmp = []

    def tearDown(self):
        for d in self.tmp:
            shutil.rmtree(d, ignore_errors=True)

    def _state(self):
        d = tempfile.mkdtemp(prefix="locaility-rp-state-")
        self.tmp.append(d)
        return d

    def _repo(self, name):
        d = init_repo(name)
        self.tmp.append(d)
        return d

    def test_packet_lists_changed_staged_and_untracked_files(self):
        repo = self._repo("files")
        state = self._state()
        # Staged modification of a tracked file, with a marker on the added line.
        with open(os.path.join(repo, "a.txt"), "w", encoding="utf-8") as f:
            f.write("one\n// TODO: staged marker\n")
        _git(repo, "add", "a.txt")
        # Untracked new file with a marker.
        with open(os.path.join(repo, "new.txt"), "w", encoding="utf-8") as f:
            f.write("hello\n// TODO: fix later\n")

        packet = rp.build_packet(repo, "HEAD", state)
        self.assertIn("# Review packet", packet)
        self.assertIn("- base: HEAD (", packet)
        self.assertIn("a.txt | 1 +", packet)
        self.assertIn("Untracked (added):", packet)
        self.assertIn("- new.txt (2 lines)", packet)
        self.assertIn("- a.txt:2: // TODO: staged marker", packet)
        self.assertIn("- new.txt:2: // TODO: fix later", packet)
        self.assertIn("no saved run log", packet)

    def test_unknown_base_ref_is_an_error(self):
        repo = self._repo("badbase")
        state = self._state()
        with self.assertRaises(rp.PacketError) as ctx:
            rp.build_packet(repo, "no-such-ref", state)
        self.assertIn("unknown base ref", str(ctx.exception))

    def test_run_log_section_parses_cargo_and_unittest_lines(self):
        state = self._state()
        logs = os.path.join(state, "logs")
        os.makedirs(logs)
        with open(os.path.join(logs, "last-run.log"), "w", encoding="utf-8") as f:
            f.write(
                "running\n"
                "test result: ok. 5 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
                "test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s\n"
                "\nRan 7 tests in 0.3s\nFAILED (failures=1)\nerror[E0308]: mismatched types\n"
            )
        section = rp.run_log_section(state)
        self.assertIn("cargo test: 6 passed, 2 failed", section)
        self.assertIn("python unittest: ran 7 tests, FAILED (failures=1)", section)
        self.assertIn("errors in log (sliced):", section)
        self.assertIn("error[E0308]", section)

    def test_risk_summary_degrades_gracefully_without_config(self):
        repo = self._repo("risk")
        state = self._state()
        with open(os.path.join(repo, "a.txt"), "w", encoding="utf-8") as f:
            f.write("one\ntwo\nunsafe_block();\n")
        diff = _git(repo, "diff", "HEAD")
        # Pin the state dir to the fresh (config-less) temp dir so the test is
        # hermetic even when a real install config exists on this machine.
        old = os.environ.get("LOCAILITY_STATE")
        os.environ["LOCAILITY_STATE"] = state
        try:
            note = rp.fetch_risk_summary(diff)
        finally:
            if old is None:
                os.environ.pop("LOCAILITY_STATE", None)
            else:
                os.environ["LOCAILITY_STATE"] = old
        self.assertTrue(note.startswith("risk summary unavailable:"))
        packet = rp.build_packet(repo, "HEAD", state, risk_text=note)
        self.assertIn("## Risk summary (local model)", packet)
        self.assertIn("risk summary unavailable:", packet)
        self.assertIn("- a.txt:3: unsafe_block();", packet)

    def test_marker_cap_and_text_truncation(self):
        long = "x" * (rp.MARKER_TEXT_CAP + 10)
        diff = "+++ b/x.txt\n@@ -0,0 +1,40 @@\n"
        for i in range(40):
            diff += "+TODO item %d %s tail past the cap\n" % (i, long)
        markers = rp.scan_diff_markers(diff)
        self.assertEqual(len(markers), rp.MARKER_CAP)
        self.assertTrue(markers[0][2].endswith("..."))
        self.assertEqual(markers[0][1], 1)
        self.assertEqual(markers[29][1], 30)

    def test_count_lines_matches_rust_rule(self):
        self.assertEqual(rp.count_lines(b"a\nb\n"), 2)
        self.assertEqual(rp.count_lines(b"a\nb"), 2)  # trailing partial line
        self.assertEqual(rp.count_lines(b""), 0)


if __name__ == "__main__":
    unittest.main()