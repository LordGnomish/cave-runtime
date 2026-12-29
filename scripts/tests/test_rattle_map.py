# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""Tests of scripts/rattle-map.py, each with a small workspace of its own."""
import contextlib
import io
import tempfile
import unittest
from pathlib import Path

from test_crate_dirs import load, write

script = load("rattle-map")
MODELS = "use serde::Serialize;\n#[derive(Serialize)]\npub struct Pod;\n"
RULES = "pub fn fits(free: u64) -> bool {\n    free > 0\n}\n"


class RattleMap(unittest.TestCase):
    def map(self, files, shared="", lane="", tried=""):
        """The map of a workspace: `a/…` is in the crate cave-a, and `a` alone is what
        stands below [dependencies] there."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        for name, text in (("Cargo.toml", f"[workspace.dependencies]\n{shared}"), (script.LANE, lane), (script.TRIED, tried)):
            write(self.root, name, text)
        for path, text in files.items():
            crate, _, inner = path.partition("/")
            text = text if inner else f'[package]\nname = "cave-{crate}"\n[dependencies]\n{text}'
            write(self.root, f"crates/x/cave-{crate}/{inner or 'Cargo.toml'}", text)
        return script.Map(self.root)

    def lines(self, text, files={}):
        self.crate = self.map({"a": "", "a/src/lib.rs": text} | files).crates["cave-a"]
        return self.crate.lines

    def free(self, **files):
        """The files that need no library, of a crate with these: `b` is src/b.rs."""
        files = {f"a/src/{name}.rs": text for name, text in files.items()}
        return sorted(file.stem for file in self.map({"a": 'serde = "1"\nasync-trait = "1"'} | files).free)

    def test_a_line_has_code_or_text_in_it(self):
        self.assertEqual(self.lines('// a\n\n/* a\n  a */\nfn a() {} // b\nconst B: &str = r#"b\n\n// b"#;\n'), 3)

    def test_tests_in_the_middle_of_a_file(self):
        tests = '#[cfg(test)]\nmod tests {\n    const A: char = \'}\';\n    const B: &str = "}";\n}\n'
        self.assertEqual(self.lines(f"fn a() {{}}\n{tests}fn b() {{}}\n"), 2)
        self.assertEqual(self.lines("#[cfg(test)]\nuse std::{fmt, io};\n#[cfg(not(test))]\nfn b() {}\n"), 2)
        self.assertEqual(self.lines('#[test]\n#[ignore]\nfn a() {\n}\nfn b() {}\n#[tokio::test(flavor = "x")]\nfn c() {}\n'), 1)
        self.assertEqual(self.lines("struct A {\n    #[cfg(all(test, unix))]\n    b: Vec<u8>,\n    c: u8,\n}\n"), 3)

    def test_files_of_tests_and_a_file_that_nothing_names(self):
        files = {"named.rs": "fn a() {}\n", "says_so.rs": "#![cfg(test)]\nfn a() {}\n", "b/mod.rs": "fn b() {}\n",
                 "other.rs": "fn c() {}\n", "bin/d.rs": "fn main() {}\n", "lost.rs": "fn e() {}\n\nfn f() {}\n"}
        lib = '#[cfg(test)]\nmod named;\nmod says_so;\nmod b;\n#[path = "other.rs"]\nmod c;\n'
        found = self.lines(lib, {f"a/src/{name}": text for name, text in files.items()})
        self.assertEqual((found, self.crate.lost), (7, 2))

    def test_a_crate_that_is_empty(self):
        self.assertIn("**0.0 % of our lines are Rattle: 0 of 0.**", self.map({"a": ""}).page())

    def test_a_renamed_and_an_inherited_library(self):
        needs = 'serde_yaml.workspace = true\nserde = { workspace = true }\njson = { package = "serde_json", version = "1" }'
        files = {"a": needs, "a/src/lib.rs": "mod b;\nfn a() { json::json!(1); }", "a/src/b.rs": "fn b() { serde_yaml::to_string(); }"}
        found = self.map(files, 'serde_yaml = { package = "yaml_serde", version = "1" }\nserde = "1"\n')
        self.assertEqual(found.crates["cave-a"].own, {"serde", "serde_json", "yaml_serde"})
        self.assertEqual(found.waits, {"serde_json": 2, "yaml_serde": 1})

    def test_a_library_that_comes_through_another_crate_of_ours(self):
        crates = self.map({
            "a": 'cave-b = { path = "../cave-b", features = ["web"] }\nserde = "1"',
            "b": 'cave-c.path = "../cave-c"\nserde = "1"\naxum = { version = "1", optional = true }\n'
                 'tower = { version = "1", optional = true }\n[features]\nweb = ["dep:axum"]',
            "c": '[target."cfg(unix)".dependencies]\nnix = "1"',
        }).crates
        self.assertEqual(crates["cave-a"].through(), {"cave-b": {"axum", "nix"}})
        self.assertEqual(crates["cave-b"].through(), {"cave-c": {"nix"}})
        self.assertEqual((crates["cave-b"].own, crates["cave-b"].apart), ({"serde"}, {"axum", "tower"}))

    def test_a_library_that_only_tests_or_a_build_script_need(self):
        needs = 'serde = "1"\n[dev-dependencies]\nserde = "1"\ntokio = "1"\n[build-dependencies]\nprost = "1"'
        crate = self.map({"a": needs}).crates["cave-a"]
        self.assertEqual((crate.own, crate.apart), ({"serde"}, {"prost", "tokio"}))

    def test_a_free_file_and_one_tied_through_a_neighbour(self):
        words = '// use serde::Serialize;\nfn a() { let b = "serde::x"; crate::rules::fits(1); }\n'
        self.assertEqual(self.free(lib="mod models;\nmod pods;\nmod rules;\nmod words;\npub use models::Pod;\n",
                                   models=MODELS, pods="fn of(pod: &crate::Pod) {}\n", rules=RULES, words=words),
                         ["lib", "rules", "words"])

    def test_a_derive_and_an_attribute_of_a_procedural_macro(self):
        self.assertEqual(self.free(lib="mod b;\nmod c;\nmod d;\n", b="#[derive(Debug, serde::Serialize)]\nstruct B;\n",
                                   c="#[async_trait::async_trait]\ntrait C {}\n", d="#[derive(Debug)]\nstruct D;\n"), ["d", "lib"])

    def test_what_comes_with_a_star_and_a_name_that_a_macro_makes(self):
        self.assertEqual(self.free(lib="use serde::Serialize;\nmod b;\nmod c;\nmod rules;\nmake!(Made);\n",
                                   b="use super::*;\n#[derive(Serialize)]\nstruct B;\n", rules=RULES,
                                   c="use crate::rules::*;\nmod d;\nfn c() { fits(1); }\n", **{"c/d": "use crate::Made;\n"}), ["c", "rules"])

    def test_a_module_inside_a_file(self):
        self.assertEqual(self.free(lib="use serde::Serialize;\nmod b;\nmod c;\n", b="mod inner {\n    fn b() { super::Pod; }\n}\nstruct Pod;\n",
                                   c="mod serde {\n    pub fn own() {}\n}\nfn c() { serde::own(); }\n"), ["b", "c"])

    ORDER = {
        "a": 'cave-b.path = "../cave-b"\ncave-c.path = "../cave-c"\nserde = "1"',
        "a/src/lib.rs": "mod both;\nmod long;\nmod tied;\nfn x(_: serde::Error) {}",
        "a/src/both.rs": "use cave_b::fits;\nuse cave_c::own::c;\n" + "fn a() {}\n" * 9,
        "a/src/long.rs": "use cave_b::fits;\n" + "fn a() {}\n" * 9,
        "a/src/tied.rs": "use cave_b::models::Pod;\n",
        "b": 'serde = "1"',
        "b/src/lib.rs": "pub mod models;\npub mod rules;\npub use rules::fits;\nfn x(_: serde::Error) {}",
        "b/src/models.rs": MODELS,
        "b/src/rules.rs": RULES,
        "c": 'serde = "1"\ncave-d.path = "../cave-d"\ncave-e.path = "../cave-e"',
        "c/src/lib.rs": "mod own;\nfn x(_: serde::Error) {}",
        "c/src/own.rs": "use cave_d::d;\nuse cave_e::e;\n" + "fn c() {}\n" * 9,
        "d": "", "d/src/lib.rs": "pub fn d() {}\n",
        "e": "", "e/src/lib.rs": "pub fn e() {}\npub fn f() {}\n",
    }

    def test_a_cut_that_waits_for_one_or_two_others(self):
        self.assertEqual(self.map(self.ORDER).cuts, [("cave-b", 3, 10), ("cave-c", 11, 11), ("cave-a", 21, 0)])

    def test_the_lane_and_what_goes_over_whole(self):
        lane = "# the lane\ncave-d # first\nnot cave-c: too large\n"
        page = self.map(self.ORDER, lane=lane, tried='takes = ["cave-e"]').page()
        for part in ("**1.9 % of our lines are Rattle: 1 of 52.**", "| `cave-d` \\* | 1 | over |",
                     "| `cave-e` \\* | 2 | as it is |", "| `cave-c` \\* | 13 | 11 | 2, too large |"):
            self.assertIn(part, page)
        with self.assertRaisesRegex(SystemExit, "cave-z"):
            self.map(self.ORDER, lane="cave-z\n")

    def test_the_page_is_written_and_checked(self):
        self.map(self.ORDER)
        (self.root / "docs").mkdir()
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual([script.main([option], self.root) for option in ("--check", "--write", "--check")], [1, 0, 0])
            write(self.root, "crates/x/cave-d/src/lib.rs", "fn d() {}\nfn e() {}\n")
            self.assertEqual(script.main(["--check"], self.root), 1)


if __name__ == "__main__":
    unittest.main()
