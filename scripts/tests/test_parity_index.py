"""`scripts/build-parity-index.py --check` compares the index with the manifests.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import json
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
INDEX = "docs/parity/parity-index.json"
TABLE = "docs/PARITY_INDEX.md"


class Check(unittest.TestCase):
    """In a folder with the manifests and without the history of git."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        listed = subprocess.check_output(
            ["git", "ls-files", "*Cargo.toml", "*parity.manifest.toml", "docs/parity", TABLE, "scripts/*.py"], cwd=REPO, text=True
        )
        for name in listed.splitlines():
            if (REPO / name).is_file():
                (self.root / name).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(REPO / name, self.root / name)
        self.index = self.root / INDEX

    def run_script(self, *arguments):
        command = [sys.executable, "scripts/build-parity-index.py", *arguments]
        return subprocess.run(command, cwd=self.root, capture_output=True, text=True)

    def test_the_index_of_the_repository_has_the_numbers_of_the_manifests(self):
        before = self.index.read_bytes()
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.index.read_bytes(), before)

    def check(self):
        return self.run_script("--check")

    def write(self):
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(self.index.read_text())["crates"]

    def tests_of_etcd(self, *status):
        """The manifest of cave-etcd, with these entries and no others."""
        path = next(self.root.glob("crates/*/cave-etcd/parity.manifest.toml"))
        text = path.read_text().split("[[upstream_test]]")[0]
        path.write_text(text + "".join(f'\n[[upstream_test]]\nstatus = "{s}"\n' for s in status))

    def test_a_ratio_of_a_few_tests_is_no_figure(self):
        for count, figure in ((1, False), (4, False), (5, True)):
            with self.subTest(count=count):
                self.tests_of_etcd("missing", *["ported"] * (count - 1))
                entry = self.write()["cave-etcd"]
                self.assertEqual([k for k in entry if k.startswith("behavioral_")] != [], figure)
                if figure:
                    self.assertEqual(entry["behavioral_parity"], 0.8)

    def test_a_list_of_what_is_ported_alone_gives_no_ratio(self):
        """It would be 100 % of what somebody has chosen to name."""
        self.tests_of_etcd(*["ported"] * 14)
        self.assertNotIn("behavioral_parity", self.write()["cave-etcd"])
        self.tests_of_etcd("partial", *["ported"] * 14)
        self.assertIn("behavioral_parity", self.write()["cave-etcd"])

    def test_a_test_that_several_of_ours_follow_is_one_test(self):
        path = next(self.root.glob("crates/*/cave-etcd/parity.manifest.toml"))
        path.write_text(path.read_text().split("[[upstream_test]]")[0] + "".join(
            f'\n[[upstream_test]]\nupstream_name = "Test{name}"\nstatus = "{status}"\n'
            for name, status in (
                ("A", "ported"), ("A", "partial"), ("A", "partial"), ("B", "ported"), ("B", "ported"),
                ("C", "ported"), ("D", "partial"), ("D", "missing"), ("E", "missing"),
            )
        ))
        entry = self.write()["cave-etcd"]
        said = [entry[f"behavioral_{key}"] for key in ("total", "ported", "partial", "missing", "parity")]
        self.assertEqual(said, [5, 2, 2, 1, 0.4])

    def test_the_table_has_the_figures_of_the_index(self):
        table = self.root / TABLE
        crates = self.write()
        self.assertEqual(self.check().returncode, 0)
        rows = [line for line in table.read_text().splitlines() if line.startswith("| `cave")]
        self.assertEqual(len(rows), len(crates))
        etcd = next(row for row in rows if "`cave-etcd`" in row)
        for figure in (f"{crates['cave-etcd']['fill_ratio']:.4f}", crates["cave-etcd"]["source_sha"][:12]):
            self.assertIn(figure, etcd)
        table.write_text(table.read_text().replace(etcd, etcd.replace("etcd-io/etcd", "etcd-io/other")))
        result = self.check()
        self.assertEqual(result.returncode, 1)
        self.assertIn(TABLE, result.stderr)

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


class Named(unittest.TestCase):
    FUNCTION = re.compile(r"((?:^[ \t]*(?:#\[|//)[^\n]*\n)*)^[ \t]*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)", re.M)

    def test_a_test_of_ours_that_a_manifest_names_is_there_and_runs(self):
        for path in sorted(REPO.glob("crates/*/*/parity.manifest.toml")):
            manifest = tomllib.loads(path.read_text())
            entries = manifest.get("tests", []) + manifest.get("upstream_test", [])
            if not entries:
                continue
            runs = set()
            for file in path.parent.rglob("*.rs"):
                for before, name in self.FUNCTION.findall(file.read_text()):
                    if re.search(r"#\[[^\n]*\btest\b", before) and "#[ignore" not in before:
                        runs.add(name)
            ours = {str(e.get("cave_test_name") or e.get("local_test")) for e in entries if e.get("status") != "missing"}
            with self.subTest(crate=path.parent.name):
                self.assertEqual(sorted(name for name in ours if name.split("::")[-1] not in runs), [])


class Files(unittest.TestCase):
    """A file that is gone does nothing."""

    def test_a_file_that_a_manifest_maps_is_there(self):
        gone = []
        for path in sorted(REPO.glob("crates/*/*/parity.manifest.toml")):
            manifest = tomllib.loads(path.read_text("utf-8"))
            for kind in ("files", "functions", "mapped", "partial"):
                for entry in manifest.get(kind, []):
                    said = str([entry.get(key) for key in ("local", "file", "local_files", "src")])
                    for file in re.findall(r"(?:\.\./[\w./-]+/)?(?:src|tests)/[\w./-]+\.rs", said):
                        if not (path.parent / file).is_file():
                            gone.append(f"{path.parent.name}: {file}")
        self.assertEqual(gone, [])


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


def same_path(asked, listed):
    """An `{id}` of either side fits everything."""
    a, b = asked.split("/"), listed.split("/")
    return len(a) == len(b) and all(x == y or "{" in x + y for x, y in zip(a, b))


class Surfaces(unittest.TestCase):
    ROUTES = REPO / "crates/ops/cave-runtime/tests/fixtures/routes.txt"

    def test_a_path_that_carries_nothing_out_is_no_surface(self):
        served = [line.split()[:2] for line in self.ROUTES.read_text().splitlines() if line.strip()]
        wrong = []
        for test in REPO.glob("crates/*/*/tests/not_there.rs"):
            manifest = test.parents[1] / "parity.manifest.toml"
            if not manifest.exists():
                continue
            refused = re.findall(r"^ *([A-Z]+) (/\S+)$", test.read_text(), re.M)
            for surface in tomllib.loads(manifest.read_text()).get("surfaces", []):
                path = surface["local_path"]
                methods = {method for method, route in served if same_path(path, route)}
                left = methods - {method for method, asked in refused if same_path(asked, path)}
                if methods and not left:
                    wrong.append(f"{test.parents[1].name}: {path}")
        self.assertEqual(wrong, [])


if __name__ == "__main__":
    unittest.main()
