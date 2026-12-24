"""The oldest Rust that is supported is the same everywhere.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import re
import tomllib
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
WORKFLOWS = sorted((REPO / ".github/workflows").glob("*.yml"))
OLDEST = tomllib.loads((REPO / "Cargo.toml").read_text())["workspace"]["package"]["rust-version"]
PAGES = ("README.md", "CONTRIBUTING.md", "docs/quickstart.md", "docs/local-llm/README.md")


class RustVersion(unittest.TestCase):
    def test_the_jobs_that_name_a_version_have_that_one(self):
        checked = 0
        for path in WORKFLOWS:
            for value in re.findall(r"^\s*toolchain: (.+)$", path.read_text(), re.M):
                for version in re.findall(r"\d+\.\d+(?:\.\d+)?", value):
                    self.assertEqual(version, OLDEST, path.name)
                    checked += 1
        self.assertGreater(checked, 0)

    def test_the_whole_workspace_is_checked_with_it(self):
        self.assertIn(f'toolchain: ["{OLDEST}", "stable"]', (REPO / ".github/workflows/ci.yml").read_text())

    def test_the_pages_say_it(self):
        for page in PAGES:
            text = (REPO / page).read_text()
            # `Rust 1.95+`, `Rust **1.95+**`, `toolchain install 1.95`
            named = re.findall(r"(?:Rust[-: *]+|toolchain install |rustup default |need )(1\.\d+)", text)
            self.assertTrue(named, page)
            self.assertEqual(set(named), {OLDEST}, page)

    def test_no_crate_has_another_one(self):
        for path in REPO.glob("crates/*/*/Cargo.toml"):
            version = tomllib.loads(path.read_text())["package"].get("rust-version", {"workspace": True})
            self.assertEqual(version, {"workspace": True}, path)

    def test_a_toolchain_file_that_is_named_is_there(self):
        named = "rust-toolchain.toml" in (REPO / "CONTRIBUTING.md").read_text()
        self.assertEqual(named, (REPO / "rust-toolchain.toml").exists())


if __name__ == "__main__":
    unittest.main()
