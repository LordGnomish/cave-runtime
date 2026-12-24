"""`scripts/build-parity-index.py --check` compares the index with the manifests.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import json
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
INDEX = "docs/parity/parity-index.json"


class Check(unittest.TestCase):
    """In a folder with the manifests and without the history of git."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        listed = subprocess.check_output(
            ["git", "ls-files", "*Cargo.toml", "*parity.manifest.toml", "docs/parity", "scripts/*.py"], cwd=REPO, text=True
        )
        for name in listed.splitlines():
            if (REPO / name).is_file():
                (self.root / name).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(REPO / name, self.root / name)
        self.index = self.root / INDEX

    def check(self):
        command = [sys.executable, "scripts/build-parity-index.py", "--check"]
        return subprocess.run(command, cwd=self.root, capture_output=True, text=True)

    def test_the_index_of_the_repository_has_the_numbers_of_the_manifests(self):
        before = self.index.read_bytes()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.index.read_bytes(), before)

    def test_the_last_commit_of_a_crate_does_not_count(self):
        data = json.loads(self.index.read_text())
        data["crates"]["cave-etcd"]["last_commit"] = "0" * 40
        data["crates"]["cave-etcd"]["last_commit_at"] = "2000-01-01T00:00:00Z"
        self.index.write_text(json.dumps(data))
        self.assertEqual(self.check().returncode, 0)

    def test_another_number_or_a_crate_too_few_does(self):
        good = self.index.read_text()
        for change in (
            lambda crates: crates["cave-etcd"].update(fill_ratio=0.123),
            lambda crates: crates.pop("cave-etcd"),
        ):
            data = json.loads(good)
            change(data["crates"])
            self.index.write_text(json.dumps(data))
            result = self.check()
            self.assertEqual(result.returncode, 1)
            self.assertIn("cave-etcd", result.stderr)


class Counts(unittest.TestCase):
    # These two were like that before this test, and wait for a recount.
    KNOWN = {"cave-cache", "cave-container-scan"}

    def test_what_a_manifest_lists_as_unmapped_is_counted_as_unmapped(self):
        wrong = set()
        for path in REPO.glob("crates/*/*/parity.manifest.toml"):
            manifest = tomllib.loads(path.read_text())
            counted = manifest.get("parity", {}).get("unmapped_count") or 0
            if len(manifest.get("unmapped", [])) > counted:
                wrong.add(path.parent.name)
        self.assertEqual(wrong, self.KNOWN)


if __name__ == "__main__":
    unittest.main()
