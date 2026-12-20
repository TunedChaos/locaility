# tests/test_release_notes.py
import importlib.util
import os
import subprocess
import tempfile
import unittest

TESTS_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(TESTS_DIR)
SCRIPT_PATH = os.path.join(REPO_ROOT, "scripts", "release-notes.py")

EM_DASH = "\u2014"
EN_DASH = "\u2013"


def load_release_notes():
    spec = importlib.util.spec_from_file_location("release_notes", SCRIPT_PATH)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load " + SCRIPT_PATH)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


mod = load_release_notes()


def make_commit(sha, subject, body="", repo="o/r"):
    return {"sha": sha, "subject": subject, "body": body, "repo": repo}


class ReleaseNotesTests(unittest.TestCase):
    def test_extract_issues_from_subject(self):
        self.assertEqual(mod.extract_issues("feat: x (#25)", ""), [25])

    def test_extract_issues_from_body_sorted(self):
        body = "Closes #5\nFixes #2\nPart of #1"
        self.assertEqual(mod.extract_issues("chore: nothing here", body), [1, 2, 5])

    def test_extract_issues_collapses_duplicates(self):
        self.assertEqual(mod.extract_issues("feat: x (#5)", "Closes #5\nFixes #5"), [5])
        self.assertEqual(mod.extract_issues("#1 #1 #1", ""), [1])

    def test_extract_issues_ignores_lookalikes(self):
        self.assertEqual(mod.extract_issues("C#5 and &#39; markup", ""), [])

    def test_extract_issues_empty_text(self):
        self.assertEqual(mod.extract_issues("", ""), [])

    def test_commit_type_maps_known_prefixes(self):
        self.assertEqual(mod.commit_type("feat(node): a"), "### Features")
        self.assertEqual(mod.commit_type("fix: b"), "### Fixes")
        self.assertEqual(mod.commit_type("docs(readme): c"), "### Other Changes")
        self.assertEqual(mod.commit_type("feat!: breaking"), "### Features")

    def test_commit_type_without_prefix(self):
        result = mod.commit_type("Add thing")
        self.assertNotIn(result, ("feat", "fix"))
        self.assertNotIn(result, ("### Features", "### Fixes"))

    def test_format_line_links(self):
        sha = "e" * 40
        line = mod.format_line(make_commit(sha, "feat: thing", "Closes #3"), "o/r")
        self.assertTrue(line.startswith("- feat: thing (["))
        self.assertIn("https://github.com/o/r/commit/" + sha, line)
        self.assertIn("[#3](https://github.com/o/r/issues/3)", line)

    def test_render_section_order_and_links(self):
        commits = [
            make_commit("a" * 40, "feat(core): add widget", "Closes #5"),
            make_commit("b" * 40, "fix: repair crash", ""),
            make_commit("c" * 40, "chore: bump deps", ""),
        ]
        text = mod.render(commits, "o/r", "v1.1.0", "v1.0.0")
        self.assertIn("## What's Changed", text)
        self.assertIn("### Features", text)
        self.assertIn("### Fixes", text)
        self.assertIn("### Other Changes", text)
        i_head = text.index("## What's Changed")
        i_feat = text.index("### Features")
        i_fix = text.index("### Fixes")
        i_other = text.index("### Other Changes")
        self.assertLess(i_head, i_feat)
        self.assertLess(i_feat, i_fix)
        self.assertLess(i_fix, i_other)
        self.assertIn("https://github.com/o/r/commit/" + "a" * 40, text)
        self.assertIn("[#5](https://github.com/o/r/issues/5)", text)
        self.assertIn("https://github.com/o/r/compare/v1.0.0...v1.1.0", text)
        self.assertNotIn(EM_DASH, text)
        self.assertNotIn(EN_DASH, text)

    def test_render_without_previous_tag(self):
        commits = [make_commit("d" * 40, "fix: a", "")]
        text = mod.render(commits, "o/r", "v1.1.0", None)
        self.assertIn("https://github.com/o/r/commits/v1.1.0", text)
        self.assertNotIn("compare/", text)
        self.assertNotIn("### Features", text)
        self.assertNotIn("### Other Changes", text)

    def test_render_omits_empty_sections(self):
        commits = [make_commit("f" * 40, "feat: only feature", "")]
        text = mod.render(commits, "o/r", "v1.1.0", "v1.0.0")
        self.assertIn("### Features", text)
        self.assertNotIn("### Fixes", text)
        self.assertNotIn("### Other Changes", text)

    def test_render_with_no_commits(self):
        text = mod.render([], "o/r", "v1.1.0", "v1.0.0")
        self.assertIn("- No user-facing changes.", text)
        self.assertIn("https://github.com/o/r/compare/v1.0.0...v1.1.0", text)
        self.assertNotIn("### Features", text)


class ReleaseNotesGitTests(unittest.TestCase):
    def git(self, cwd, *args):
        subprocess.run(
            ["git"] + list(args),
            cwd=cwd,
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

    def test_main_writes_release_notes_file(self):
        with tempfile.TemporaryDirectory() as root:
            self.git(root, "init")
            self.git(root, "config", "user.name", "Test")
            self.git(root, "config", "user.email", "test@example.invalid")
            self.git(root, "config", "commit.gpgsign", "false")
            self.git(root, "commit", "--allow-empty", "-m", "chore: init")
            self.git(root, "tag", "v1.0.0")
            self.git(root, "commit", "--allow-empty", "-m", "feat(x): add y", "-m", "Closes #7")
            self.git(root, "commit", "--allow-empty", "-m", "fix: repair z")
            self.git(root, "commit", "--allow-empty", "-m", "chore(git): sync dev with main (0.0.1)")
            self.git(root, "tag", "v1.1.0")
            self.assertEqual(mod.detect_prev_tag(root, "v1.1.0"), "v1.0.0")
            out_path = os.path.join(root, "RELEASE_NOTES.md")
            rc = mod.main(["--repo", "o/r", "--tag", "v1.1.0", "--root", root, "--out", out_path])
            self.assertEqual(rc, 0)
            with open(out_path, "r", encoding="utf-8") as handle:
                text = handle.read()
            self.assertIn("## What's Changed", text)
            self.assertIn("feat(x): add y", text)
            self.assertIn("[#7](https://github.com/o/r/issues/7)", text)
            self.assertIn("fix: repair z", text)
            self.assertIn("compare/v1.0.0...v1.1.0", text)
            self.assertNotIn("sync dev with main", text)
            self.assertNotIn("chore: init", text)
            self.assertNotIn(EM_DASH, text)
            self.assertNotIn(EN_DASH, text)

    def test_main_rejects_empty_repo(self):
        rc = mod.main(["--repo", " ", "--tag", "v1.1.0"])
        self.assertEqual(rc, 1)


if __name__ == "__main__":
    unittest.main()
