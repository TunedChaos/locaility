# tests/test_rules_render.py
"""Unit tests for locaility.rules_render.

All file operations run inside temporary directories; nothing outside
them is touched. Standard unittest only.
"""

import datetime
import os
import sys
import tempfile
import unittest
from pathlib import Path

SRC_DIR = str(Path(__file__).resolve().parents[1] / "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from locaility import rules_render  # noqa: E402

RULES = "# Project rules\n\nUse local-first tooling.\n"
STAMP = datetime.datetime(2026, 12, 14, 10, 30, 45)
STAMP_TEXT = "20261214-103045"


class RulesRenderTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = os.path.realpath(self._tmp.name)  # resolve /private/var (macOS) and 8.3 names (Windows)
        self.addCleanup(self._tmp.cleanup)

    def write(self, name, content):
        path = os.path.join(self.tmp, name)
        parent = os.path.dirname(path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(content)
        return path

    def read(self, name):
        with open(os.path.join(self.tmp, name), "r", encoding="utf-8") as handle:
            return handle.read()

    # -- render_block ----------------------------------------------------

    def test_render_block_shape(self):
        block = rules_render.render_block("  rules body  \n")
        self.assertEqual(
            block,
            rules_render.BEGIN + "\n" + "rules body" + "\n"
            + rules_render.END + "\n",
        )

    # -- write_target: create, update, idempotence -----------------------

    def test_create_new_file(self):
        path = os.path.join(self.tmp, "nested", "AGENTS.md")
        result = rules_render.write_target(path, RULES, now=STAMP)
        self.assertEqual(result["action"], "create")
        self.assertIsNone(result["backup"])
        self.assertEqual(result["path"], path)
        self.assertTrue(result["diff"])
        self.assertIn("+" + rules_render.BEGIN, result["diff"])
        content = self.read(os.path.join("nested", "AGENTS.md"))
        self.assertEqual(content, rules_render.render_block(RULES))

    def test_insert_preserves_personal_content(self):
        path = self.write("AGENTS.md", "# Personal notes\n\nMy own rules.\n")
        result = rules_render.write_target(path, RULES, now=STAMP)
        self.assertEqual(result["action"], "update")
        content = self.read("AGENTS.md")
        self.assertTrue(content.startswith("# Personal notes\n\nMy own rules.\n"))
        self.assertIn("# Personal notes\n\nMy own rules.\n\n"
                      + rules_render.BEGIN, content)
        self.assertTrue(content.endswith(rules_render.END + "\n"))
        self.assertIn("Use local-first tooling.", content)

    def test_replace_changes_only_the_block(self):
        path = self.write("AGENTS.md", "# Personal\n\nKeep this.\n")
        rules_render.write_target(path, RULES, now=STAMP)
        second = "# Second rules\n\nSecond body.\n"
        result = rules_render.write_target(path, second, now=STAMP)
        self.assertEqual(result["action"], "update")
        content = self.read("AGENTS.md")
        self.assertIn("# Personal\n\nKeep this.\n", content)
        self.assertEqual(content.count(rules_render.BEGIN), 1)
        self.assertEqual(content.count(rules_render.END), 1)
        self.assertIn("Second body.", content)
        self.assertNotIn("Use local-first tooling.", content)

    def test_idempotent_second_write_is_unchanged_without_backup(self):
        path = self.write("AGENTS.md", "# Personal\n")
        rules_render.write_target(path, RULES, now=STAMP)
        backups_after_first = [n for n in os.listdir(self.tmp) if "locaility-bak" in n]
        self.assertEqual(len(backups_after_first), 1)

        result = rules_render.write_target(path, RULES, now=STAMP)
        self.assertEqual(result["action"], "unchanged")
        self.assertIsNone(result["backup"])
        self.assertEqual(result["diff"], "")
        backups = [n for n in os.listdir(self.tmp) if "locaility-bak" in n]
        self.assertEqual(backups, backups_after_first)

    # -- backups ----------------------------------------------------------

    def test_update_creates_exactly_one_backup_with_old_content(self):
        old_content = "# Personal\n"
        path = self.write("AGENTS.md", old_content)
        result = rules_render.write_target(path, RULES, now=STAMP)
        self.assertEqual(result["action"], "update")
        backups = [n for n in os.listdir(self.tmp) if n.endswith(".locaility-bak-" + STAMP_TEXT)]
        self.assertEqual(len(backups), 1)
        with open(os.path.join(self.tmp, backups[0]), "r", encoding="utf-8") as handle:
            self.assertEqual(handle.read(), old_content)
        self.assertEqual(result["backup"], os.path.join(self.tmp, backups[0]))

    def test_backup_dir_naming(self):
        backup_dir = os.path.join(self.tmp, "backups")
        path = self.write("AGENTS.md", "# Personal\n")
        result = rules_render.write_target(
            path, RULES, now=STAMP, backup_dir=backup_dir,
        )
        sanitized = os.path.abspath(path).replace(os.sep, "_").replace(":", "").lstrip("_")
        expected_name = sanitized + "." + STAMP_TEXT
        self.assertEqual(os.path.basename(result["backup"]), expected_name)
        self.assertEqual(os.path.dirname(result["backup"]), backup_dir)
        with open(result["backup"], "r", encoding="utf-8") as handle:
            self.assertEqual(handle.read(), "# Personal\n")

    @unittest.skipIf(sys.platform == "win32", "POSIX file modes are not enforced on Windows")
    def test_file_mode_is_kept_on_update(self):
        path = self.write("AGENTS.md", "# Personal\n")
        os.chmod(path, 0o640)
        rules_render.write_target(path, RULES, now=STAMP)
        mode = os.stat(path).st_mode & 0o777
        self.assertEqual(mode, 0o640)

    # -- dry run ----------------------------------------------------------

    def test_dry_run_creates_no_file_dir_or_backup(self):
        missing_dir = os.path.join(self.tmp, "missing-dir")
        path = os.path.join(missing_dir, "AGENTS.md")
        result = rules_render.write_target(path, RULES, dry_run=True, now=STAMP)
        self.assertEqual(result["action"], "create")
        self.assertIsNone(result["backup"])
        self.assertTrue(result["diff"])
        self.assertFalse(os.path.exists(path))
        self.assertFalse(os.path.exists(missing_dir))
        self.assertEqual(os.listdir(self.tmp), [])

    def test_dry_run_update_returns_diff_without_writing(self):
        old_content = "# Personal\n"
        path = self.write("AGENTS.md", old_content)
        result = rules_render.write_target(path, RULES, dry_run=True, now=STAMP)
        self.assertEqual(result["action"], "update")
        self.assertIsNone(result["backup"])
        # The personal content stays as context; the block shows as added.
        self.assertIn(" # Personal", result["diff"])
        self.assertIn("+<!-- BEGIN locaility rules", result["diff"])
        self.assertEqual(self.read("AGENTS.md"), old_content)
        self.assertEqual(os.listdir(self.tmp), ["AGENTS.md"])

    # -- malformed markers -------------------------------------------------

    def test_malformed_markers_raise_block_error(self):
        cases = [
            "text\n" + rules_render.BEGIN + "\nno end\n",
            "text\n" + rules_render.END + "\nno begin\n",
            rules_render.END + "\nbefore\n" + rules_render.BEGIN + "\n",
            rules_render.BEGIN + "\none\n" + rules_render.BEGIN + "\n"
            + rules_render.END + "\n",
            rules_render.BEGIN + "\none\n" + rules_render.END + "\n"
            + rules_render.END + "\n",
        ]
        for content in cases:
            with self.subTest(content=content[:40]):
                with self.assertRaises(rules_render.BlockError):
                    rules_render.apply_block(content, RULES)
                with self.assertRaises(rules_render.BlockError):
                    rules_render.remove_block(content)

    # -- mdc front matter ---------------------------------------------------

    def test_mdc_front_matter_on_new_file(self):
        path = os.path.join(self.tmp, "nested", "cursor.mdc")
        result = rules_render.write_target(path, RULES, fmt="mdc", now=STAMP)
        self.assertEqual(result["action"], "create")
        self.assertIsNone(result["backup"])
        content = self.read(os.path.join("nested", "cursor.mdc"))
        self.assertEqual(
            content, rules_render.MDC_FRONT_MATTER + rules_render.render_block(RULES),
        )

    def test_mdc_existing_empty_file_gets_front_matter(self):
        path = self.write("cursor.mdc", "")
        result = rules_render.write_target(path, RULES, fmt="mdc", now=STAMP)
        self.assertEqual(result["action"], "update")
        content = self.read("cursor.mdc")
        self.assertTrue(content.startswith(rules_render.MDC_FRONT_MATTER))

    def test_mdc_existing_front_matter_is_preserved(self):
        front = "---\ndescription: Mine\nalwaysApply: true\n---\n\n"
        path = self.write("cursor.mdc", front + "# Personal\n")
        rules_render.write_target(path, RULES, fmt="mdc", now=STAMP)
        content = self.read("cursor.mdc")
        self.assertTrue(content.startswith(front))
        self.assertIn(front + "# Personal\n", content)
        self.assertEqual(content.count("---"), 2)  # only the original pair

    # -- remove_block --------------------------------------------------------

    def test_remove_block_only_block_returns_empty(self):
        existing = rules_render.render_block(RULES)
        self.assertEqual(rules_render.remove_block(existing), "")

    def test_remove_block_keeps_personal_content(self):
        existing = "# Personal\n\nMy own rules.\n\n" + rules_render.render_block(RULES)
        self.assertEqual(
            rules_render.remove_block(existing),
            "# Personal\n\nMy own rules.\n",
        )

    def test_remove_block_front_matter_only_returns_empty(self):
        existing = rules_render.MDC_FRONT_MATTER + rules_render.render_block(RULES)
        self.assertEqual(rules_render.remove_block(existing), "")

    def test_remove_block_without_markers_is_unchanged(self):
        self.assertEqual(rules_render.remove_block("# Personal\n"), "# Personal\n")

    # -- remove_target --------------------------------------------------------

    def test_remove_target_deletes_file_with_only_block(self):
        path = self.write("AGENTS.md", rules_render.render_block(RULES))
        result = rules_render.remove_target(path, now=STAMP)
        self.assertEqual(result["action"], "remove")
        self.assertIsNotNone(result["backup"])
        self.assertTrue(result["diff"])
        self.assertFalse(os.path.exists(path))
        with open(result["backup"], "r", encoding="utf-8") as handle:
            self.assertEqual(handle.read(), rules_render.render_block(RULES))

    def test_remove_target_keeps_personal_content(self):
        old = "# Personal\n\nMy own rules.\n\n" + rules_render.render_block(RULES)
        path = self.write("AGENTS.md", old)
        result = rules_render.remove_target(path, now=STAMP)
        self.assertEqual(result["action"], "remove")
        self.assertEqual(self.read("AGENTS.md"), "# Personal\n\nMy own rules.\n")

    def test_remove_target_without_block_or_file_is_unchanged(self):
        path = self.write("AGENTS.md", "# Personal\n")
        result = rules_render.remove_target(path, now=STAMP)
        self.assertEqual(result["action"], "unchanged")
        self.assertIsNone(result["backup"])
        self.assertEqual(self.read("AGENTS.md"), "# Personal\n")

        missing = os.path.join(self.tmp, "nope.md")
        result = rules_render.remove_target(missing, now=STAMP)
        self.assertEqual(result["action"], "unchanged")
        self.assertFalse(os.path.exists(missing))

    def test_remove_target_dry_run_writes_nothing(self):
        old = "# Personal\n\n" + rules_render.render_block(RULES)
        path = self.write("AGENTS.md", old)
        result = rules_render.remove_target(path, dry_run=True, now=STAMP)
        self.assertEqual(result["action"], "remove")
        self.assertIsNone(result["backup"])
        self.assertTrue(result["diff"])
        self.assertEqual(self.read("AGENTS.md"), old)

    # -- symlinks ---------------------------------------------------------------

    @unittest.skipIf(sys.platform == "win32", "os.symlink needs privileges or Developer Mode on Windows")
    def test_symlink_target_is_updated_and_link_kept(self):
        real = self.write("real-target.md", "# Personal\n")
        link = os.path.join(self.tmp, "link.md")
        os.symlink(real, link)

        result = rules_render.write_target(link, RULES, now=STAMP)
        self.assertEqual(result["action"], "update")
        self.assertEqual(result["path"], real)
        self.assertTrue(os.path.islink(link))
        content = self.read("real-target.md")
        self.assertIn("# Personal\n", content)
        self.assertIn(rules_render.BEGIN, content)

        remove_result = rules_render.remove_target(link, now=STAMP)
        self.assertEqual(remove_result["action"], "remove")
        self.assertTrue(os.path.islink(link))
        self.assertEqual(self.read("real-target.md"), "# Personal\n")


if __name__ == "__main__":
    unittest.main()