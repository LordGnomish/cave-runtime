"""scripts/attribution.py names every project that a crate follows."""
import contextlib
import io
import re
import tempfile
import tomllib
import unittest
from pathlib import Path

from test_crate_dirs import REPO, load, write

attribution = load("attribution")

MANIFEST = """
[upstream]
org = "one"
repo = "first"
version = "v1"
license = "AGPL-3.0"

[[upstreams]]
org = "one"
repo = "first"
version = "v1"

[[secondary_upstreams]]
org = "two"
repo = "second"
version = "v2"
"""
PROJECTS = """
["one/first"]
license = "AGPL-3.0-or-later"
copyright = "Copyright One"

["two/second"]
license = "MIT"
"""


class Lists(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        write(self.root, "crates/ops/cave-a/parity.manifest.toml", MANIFEST)
        write(self.root, "crates/ops/cave-own/parity.manifest.toml",
              '[upstream]\norg = "LordGnomish"\nrepo = "cave-runtime"\nversion = "v0"\n')
        write(self.root, "packaging/upstreams.toml", PROJECTS)
        write(self.root, "NOTICE", f"before\n{attribution.BEGIN}\nold\n{attribution.END}\nafter\n")
        write(self.root, "docs/upstream-attribution.md")

    def run_it(self, *arguments):
        said = io.StringIO()
        with contextlib.redirect_stderr(said), contextlib.redirect_stdout(said):
            code = attribution.main(self.root, arguments)
        return code, said.getvalue()

    def text(self, name):
        return (self.root / name).read_text()

    def test_each_project_once_with_licence_version_and_crate(self):
        self.assertEqual(self.run_it()[0], 0)
        notice = self.text("NOTICE")
        self.assertIn("Projects: 2\n", notice)
        self.assertIn("AGPL-3.0-or-later:\n  - one/first\n      Copyright One\n      v1: cave-a\n", notice)
        self.assertIn("MIT:\n  - two/second\n      v2: cave-a\n", notice)
        self.assertTrue(notice.startswith("before\n") and notice.endswith("\nafter\n"))
        self.assertNotIn("old", notice)
        table = self.text("docs/upstream-attribution.md")
        self.assertIn("| `cave-a` | [two/second](https://github.com/two/second) | v2 | MIT |\n", table)
        self.assertIn("These 1 crates name no other project:\n`cave-own`.", table)

    def test_check_changes_nothing_and_wants_the_lists_of_today(self):
        before = self.text("NOTICE")
        code, said = self.run_it("--check")
        self.assertEqual(code, 1)
        self.assertIn("NOTICE is not up to date", said)
        self.assertEqual(self.text("NOTICE"), before)
        self.run_it()
        self.assertEqual(self.run_it("--check"), (0, ""))
        write(self.root, "crates/ops/cave-a/parity.manifest.toml", MANIFEST.replace("v2", "v3"))
        self.assertEqual(self.run_it("--check")[0], 1)

    def test_what_does_not_go_together_ends_it(self):
        for name, old, new, says in (
            ("packaging/upstreams.toml", "two/second", "two/other", "two/second is not in"),
            ("packaging/upstreams.toml", "two/second", "two/other", "no manifest names two/other"),
            ("packaging/upstreams.toml", "AGPL-3.0-or-later", "MIT", "is under AGPL-3.0 in the manifest"),
            ("crates/ops/cave-a/parity.manifest.toml", 'version = "v2"', "", "two/second has no version"),
            ("NOTICE", attribution.END, "", "has not the two lines"),
        ):
            with self.subTest(says=says):
                text = self.text(name)
                write(self.root, name, text.replace(old, new))
                code, said = self.run_it()
                self.assertEqual(code, 1)
                self.assertIn(says, said)
                write(self.root, name, text)

    def test_a_project_that_went_before_is_named(self):
        found = attribution.upstreams({"upstream": {
            "org": "one", "repo": "first", "version": "v1",
            "legacy_upstream": "two/second", "legacy_source_sha": "7.2.0"}})
        self.assertIn(("two/second", "7.2.0", None), found)


class Repository(unittest.TestCase):
    def test_the_lists_are_those_of_the_manifests(self):
        for name, text in attribution.written(REPO).items():
            self.assertEqual((REPO / name).read_text(), text, f"run scripts/attribution.py: {name}")

    def test_notice_names_the_files_of_other_projects(self):
        """A file that says that somebody else has the copyright is in NOTICE."""
        notice = (REPO / "NOTICE").read_text()
        for path in REPO.glob("crates/*/*/proto/**/*.proto"):
            name = str(path.relative_to(REPO))
            with self.subTest(name=name):
                self.assertIn(name, notice)
                self.assertRegex(path.read_text(), r"^// SPDX-License-Identifier: Apache-2\.0\n")

    def test_the_text_of_each_licence_of_such_a_file_is_here(self):
        part = (REPO / "NOTICE").read_text().split("Files of other projects")[1].split("Projects that")[0]
        for licence in set(re.findall(r"github\.com/[\w./-]+, ([\w.-]+),", part)):
            self.assertTrue((REPO / "LICENSES" / f"{licence}.txt").is_file(), licence)

    def test_the_copyrights_are_lines_of_the_projects(self):
        for name, project in tomllib.loads((REPO / "packaging/upstreams.toml").read_text()).items():
            self.assertRegex(project.get("copyright", "Copyright "), r"^Copyright ", name)


if __name__ == "__main__":
    unittest.main()
