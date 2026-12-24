# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""Tests of scripts/find-orphan-sources.py."""
import importlib.util
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "find-orphan-sources.py"
spec = importlib.util.spec_from_file_location("find_orphan_sources", SCRIPT)
script = importlib.util.module_from_spec(spec)
spec.loader.exec_module(script)


class Compiled(unittest.TestCase):
    def reached(self, files):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            for name, text in files.items():
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(text, encoding="utf-8")
            found = script.compiled([root / "lib.rs"])
            return sorted(str(f.relative_to(root)) for f in found)

    def test_a_file_that_nothing_names_is_not_reached(self):
        self.assertEqual(self.reached({"lib.rs": "mod a;", "a.rs": "", "b.rs": ""}), ["a.rs", "lib.rs"])

    def test_modules_of_modules(self):
        files = {
            "lib.rs": "pub mod a;\npub(crate) mod b;",
            "a.rs": "mod c;",
            "a/c.rs": "",
            "b/mod.rs": "#[cfg(test)]\nmod tests;",
            "b/tests.rs": "",
            "c.rs": "",
        }
        self.assertEqual(self.reached(files), ["a.rs", "a/c.rs", "b/mod.rs", "b/tests.rs", "lib.rs"])

    def test_a_path_a_block_and_an_include(self):
        files = {
            "lib.rs": '#[path = "elsewhere/x.rs"]\nmod a;\nmod b {\n    mod c;\n}\ninclude!("d.rs");',
            "elsewhere/x.rs": "",
            "b/c.rs": "",
            "d.rs": "",
            "a.rs": "",
        }
        self.assertEqual(self.reached(files), ["b/c.rs", "d.rs", "elsewhere/x.rs", "lib.rs"])

    def test_a_comment_names_nothing(self):
        files = {"lib.rs": "// mod a;\n/* mod b; */\n", "a.rs": "", "b.rs": ""}
        self.assertEqual(self.reached(files), ["lib.rs"])


class Repository(unittest.TestCase):
    def test_every_source_belongs_to_a_target(self):
        """Give a file its `mod` line, or delete it. What waits goes from the
        list as soon as it is gone."""
        self.assertEqual(set(script.orphans(script.ROOT)), script.waiting())


if __name__ == "__main__":
    unittest.main()
