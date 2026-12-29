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
method = "ported"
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
LINE = "// Ported in part from {}\n"
ONE = LINE.format("one/first, AGPL-3.0-or-later: Copyright One")
TWO = LINE.format("two/second, MIT: Copyright the authors of two/second")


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
        write(self.root, "CREDITS.md",
              "<!-- written by scripts/attribution.py, from here -->\n<!-- to here -->\n")
        write(self.root, "docs/upstream-attribution.md")
        write(self.root, "crates/ops/cave-a/src/lib.rs", ONE + "//! Line-port of first.\n")
        write(self.root, "crates/ops/cave-a/tests/a.rs", TWO)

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
        self.assertIn("AGPL-3.0-or-later:\n  - one/first\n      Copyright One\n      v1: cave-a\n      files that say they are ported: 1\n", notice)
        self.assertIn("MIT:\n  - two/second\n      Copyright the authors of two/second\n      v2: cave-a\n", notice)
        self.assertTrue(notice.startswith("before\n") and notice.endswith("\nafter\n"))
        self.assertNotIn("old", notice)
        table = self.text("docs/upstream-attribution.md")
        self.assertIn("| `cave-a` | [two/second](https://github.com/two/second) | v2 | MIT |\n", table)
        credits = self.text("CREDITS.md")
        self.assertIn("| cave-a | one/first, two/second | ported in part | 1 | 1 |\n", credits)
        self.assertIn("Our own, after no other project: cave-own.", credits)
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
            ("packaging/upstreams.toml", "two/second", "two/other", "nothing names two/other"),
            ("packaging/upstreams.toml", "AGPL-3.0-or-later", "MIT", "is under AGPL-3.0 in the manifest"),
            ("crates/ops/cave-a/parity.manifest.toml", 'version = "v2"', "", "two/second has no version"),
            ("crates/ops/cave-a/src/lib.rs", ONE, "", "src/lib.rs: says that it is ported and has no line"),
            ("crates/ops/cave-a/src/lib.rs", ONE + "//! Line-port of first.", "//! We port\n//! the shape of it.",
             "src/lib.rs: says that it is ported and has no line"),
            ("crates/ops/cave-a/src/lib.rs", "//! Line-port of first.", "//! Source: two/second@v2 a.go",
             "src/lib.rs: names two/second as its source and has no line"),
            ("crates/ops/cave-a/src/lib.rs", "Copyright One", "Copyright 1", "has another licence or copyright"),
            ("crates/ops/cave-a/src/lib.rs", "one/first,", "one/none,", "one/none is not in"),
            ("crates/ops/cave-a/parity.manifest.toml", '"ported"', '"reimplemented"', "and 1 files below src/"),
            ("crates/ops/cave-a/parity.manifest.toml", '"ported"', '"clean-room"', "needs a method"),
            ("crates/ops/cave-a/parity.manifest.toml", 'method = "ported"', "", "needs a method"),
            ("crates/ops/cave-own/parity.manifest.toml", "[upstream]", '[upstream]\nmethod = "ported"', "and 0 files"),
            ("NOTICE", attribution.END, "", "has not the two lines"),
        ):
            with self.subTest(says=says):
                text = self.text(name)
                write(self.root, name, text.replace(old, new))
                code, said = self.run_it()
                self.assertEqual(code, 1)
                self.assertIn(says, said)
                write(self.root, name, text)

    def test_the_words_of_a_port_and_those_of_a_network(self):
        for text in (
            "//! Faithful line-port of", "// line-ported from pkg/a.go", "/// Port of `newHPA`",
            "//! Types — port of the backend", "//! Visual port of `a.tsx`", "//! Ports `core/diff/`",
            "//! VM reimplementation (deep port).", "// NOTICE: upstream is a/b",
        ):
            self.assertTrue(attribution.SAYS_PORTED.search(text), text)
        for text in (
            "/// The port of a probe", "/// One port of a service", "//! a mapped port from one port of",
            "//! the host and the port of `Host`", "/// every port of the server", 'let a = "Port of call";',
        ):
            self.assertFalse(attribution.SAYS_PORTED.search(text), text)

    def test_a_port_said_with_a_verb(self):
        for text in (
            "//! Bot.\n//! Ports OnCall's Slack bot: routing.", "//! Upstream walks a queue. We\n//! port the same state machine.",
            "/// Out of scope\n/// for this port: the lease.", "//! These assertions port upstream behaviors.",
            "//! KEDA CRD schema, ported field-by-field.", "//! the pure-function\n//! reducer port of the Argo core",
        ):
            self.assertTrue(attribution.PORTS.search(attribution.paragraphs(text)), text)
        for text in (
            "/// Ports of a service.", "/// Ports that were free a moment ago.", "//! What asks this port, and\n//! the port of the node.",
            'let a = "We port the shape"; // of it', "//! Free ports\n\nlet a = 1;\n// the next", "/// These ports are open.",
        ):
            self.assertFalse(attribution.PORTS.search(attribution.paragraphs(text)), text)

    def test_a_part_with_another_licence_is_no_project_more(self):
        write(self.root, "packaging/upstreams.toml",
              PROJECTS + '\n["one/first/old"]\nlicense = "BSD-2-Clause"\ncopyright = "Copyright Zero"\n')
        write(self.root, "crates/ops/cave-a/src/old.rs",
              LINE.format("one/first/old, BSD-2-Clause: Copyright Zero") + "//! Source: one/first@v1 old/a.c\n")
        self.assertEqual(self.run_it(), (0, "wrote NOTICE\nwrote CREDITS.md\nwrote docs/upstream-attribution.md\n"))
        self.assertIn("Projects: 2\n", self.text("NOTICE"))
        self.assertIn("BSD-2-Clause:\n  - one/first/old\n      Copyright Zero\n", self.text("NOTICE"))
        self.assertIn("| cave-a | one/first, two/second, one/first/old | ported in part | 2 | 1 |\n", self.text("CREDITS.md"))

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
        named = set(re.findall(r"github\.com/[\w./-]+, ([\w.-]+),", part))
        crates, projects = attribution.read(REPO)
        named |= {projects[p]["license"] for crate in crates.values() for _, of in crate.ported for p in of}
        # LICENSE is the text of the AGPL.
        for licence in {name for name in named if not name.startswith("AGPL-3.0")}:
            self.assertTrue((REPO / "LICENSES" / f"{licence}.txt").is_file(), licence)

    def test_the_copyrights_are_lines_of_the_projects(self):
        for name, project in tomllib.loads((REPO / "packaging/upstreams.toml").read_text()).items():
            self.assertRegex(project.get("copyright", "Copyright "), r"^Copyright ", name)


if __name__ == "__main__":
    unittest.main()
