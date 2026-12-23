"""The scripts find the crates in area folders (`crates/<area>/<crate>`).

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1]
REPO = SCRIPTS.parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(SCRIPTS))


def load(name):
    """A script as a module; most of them have a name that `import` refuses."""
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def write(root, path, text=""):
    path = root / path
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


class CrateDirs(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        write(self.root, "crates/ops/cave-grouped/Cargo.toml")
        write(self.root, "crates/ops/cave-grouped/tests/parity.manifest.toml")
        write(self.root, "crates/cave-flat/Cargo.toml")
        write(self.root, "crates/cave-flat/tests/parity.manifest.toml")
        write(self.root, "crates/data/cave-manifest-only/parity.manifest.toml")
        write(self.root, "crates/ops/target/parity.manifest.toml")
        write(self.root, "crates/target/debug/parity.manifest.toml")
        write(self.root, "crates/ops/.hidden/parity.manifest.toml")
        (self.root / "crates/ops/cave-link").symlink_to("cave-grouped")
        (self.root / "crates/up").symlink_to("..")

    def load_here(self, name):
        """A script that writes, with the workspace of this test as its own."""
        script = load(name)
        script.REPO = self.root
        script.CRATES = self.root / "crates"
        return script

    def test_both_layouts_and_nothing_else(self):
        found = load("crate_dirs").crate_dirs(self.root)
        self.assertEqual(
            [str(d.relative_to(self.root)) for d in found],
            ["crates/cave-flat", "crates/data/cave-manifest-only", "crates/ops/cave-grouped"],
        )

    def test_a_crate_by_its_name(self):
        find = load("crate_dirs").find_crate_dir
        self.assertEqual(find(self.root, "cave-grouped"), self.root / "crates/ops/cave-grouped")
        self.assertEqual(find(self.root, "cave-flat"), self.root / "crates/cave-flat")
        for name in ("cave-none", "ops", "ops/cave-grouped", "../crates/cave-flat", ""):
            self.assertIsNone(find(self.root, name), name)

    def test_the_audit_is_written_into_the_manifest_of_the_crate(self):
        distribute = self.load_here("distribute-portal-ui-audit")
        write(self.root, "crates/ops/cave-grouped/parity.manifest.toml", "[module]\n")
        row = {
            "crate": "cave-grouped", "upstream_ui": "ui", "url": "https://example.com/",
            "status": "partial", "loc": 1, "priority": "P2", "notes": "",
        }
        self.assertEqual(distribute.process(row)["action"], "written")
        manifest = self.root / "crates/ops/cave-grouped/parity.manifest.toml"
        self.assertIn("[portal_ui]", manifest.read_text(encoding="utf-8"))
        self.assertEqual(distribute.process({**row, "crate": "cave-none"})["action"], "skip-no-manifest")

    def test_no_manifest_is_made_for_a_crate_that_is_not_there(self):
        augment = self.load_here("parity-augment-manifests")
        before = sorted(self.root.rglob("*"))
        for crate in sorted(augment.D2_TARGETS):
            self.assertNotEqual(augment.process(crate)["action"], "created-d2", crate)
        self.assertEqual(sorted(self.root.rglob("*")), before)


class ThisRepository(unittest.TestCase):
    """What each script looks for is where it looks."""

    def test_portal_ui_audit(self):
        self.assertTrue(load("build-portal-ui-audit").ADMIN_DIR.is_dir())

    def test_portal_ui_priority_audit(self):
        audit = load("build-portal-ui-priority-audit")
        self.assertTrue(audit.ADMIN.is_dir())
        self.assertIsNotNone(audit.admin_path("cave-vault"))
        self.assertGreater(len(audit.all_crates()), 50)

    def test_augment_manifests(self):
        path, text = load("parity-augment-manifests").read_manifest("cave-etcd")
        self.assertEqual(path, REPO / "crates/compute/cave-etcd/parity.manifest.toml")
        self.assertIn("[upstream]", text)

    def test_honest_re_audit(self):
        done = subprocess.run(
            [sys.executable, SCRIPTS / "honest-re-audit.py", "--dry-run"],
            capture_output=True, text=True, check=True,
        )
        self.assertNotIn("no manifest", done.stderr)
        self.assertIn("cave-etcd", done.stdout)


if __name__ == "__main__":
    unittest.main()
