"""What is released can be built: the packing, the image and their workflows.

Run from the root of the repository; it needs cargo, git, tar and a shell:

    python3 -m unittest discover -s scripts/tests
"""
import hashlib
import json
import re
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPTS = REPO / "scripts"
WORKFLOWS = REPO / ".github" / "workflows"
RELEASE = WORKFLOWS / "release.yml"
SMOKE = WORKFLOWS / "smoke.yml"
IMAGE = WORKFLOWS / "image.yml"
PROGRAMS = ["cave-runtime", "cavectl"]
BUILT = PROGRAMS + [f"{name}.cdx.json" for name in PROGRAMS]


def run(*command, cwd=REPO):
    return subprocess.run(list(map(str, command)), cwd=cwd, capture_output=True, text=True)


def version(text):
    return tuple(int(part) for part in text.split("."))


def rust_that_the_page_asks_for():
    page = (REPO / "docs" / "quickstart.md").read_text()
    return version(re.search(r"Rust \*\*([\d.]+)\+\*\*", page).group(1))


class Packing(unittest.TestCase):
    """scripts/package_release.sh <tag> <target> <folder of the build> <output folder>"""

    TARGET = "x86_64-unknown-linux-gnu"

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.built = Path(folder.name) / "built"
        self.out = Path(folder.name) / "out"
        self.built.mkdir()
        for name in BUILT:
            (self.built / name).write_text(f"this is {name}\n")
        for name in PROGRAMS:
            (self.built / name).chmod(0o755)

    def pack(self, tag="v1.2.3"):
        return run(SCRIPTS / "package_release.sh", tag, self.TARGET, self.built, self.out)

    def test_an_archive_has_the_programs_their_parts_and_the_licence(self):
        result = self.pack()
        self.assertEqual(result.returncode, 0, result.stderr)
        name = f"cave-runtime-v1.2.3-{self.TARGET}"
        with tarfile.open(self.out / f"{name}.tar.gz") as archive:
            files = {m.name: m for m in archive.getmembers() if m.isfile()}
        expected = BUILT + ["README.md", "LICENSE", "NOTICE"]
        self.assertEqual(sorted(files), sorted(f"{name}/{file}" for file in expected))
        for program in PROGRAMS:
            self.assertTrue(files[f"{name}/{program}"].mode & 0o111, program)

    def test_the_sum_is_of_the_archive_beside_it(self):
        result = self.pack()
        self.assertEqual(result.returncode, 0, result.stderr)
        archive = self.out / f"cave-runtime-v1.2.3-{self.TARGET}.tar.gz"
        written = (self.out / f"{archive.name}.sha256").read_text().split()
        self.assertEqual(written, [hashlib.sha256(archive.read_bytes()).hexdigest(), archive.name])

    def test_a_missing_or_empty_file_ends_it(self):
        for name in BUILT:
            text = (self.built / name).read_text()
            for spoil in (Path.unlink, lambda path: path.write_text("")):
                with self.subTest(name=name):
                    spoil(self.built / name)
                    result = self.pack()
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(name, result.stderr)
                    self.assertFalse(list(self.out.glob("*")) if self.out.exists() else [])
                (self.built / name).write_text(text)
                (self.built / name).chmod(0o755)

    def test_a_tag_is_part_of_a_file_name(self):
        for tag in ("", "a/b", "..", "v1 2", "-v1"):
            with self.subTest(tag=tag):
                self.assertEqual(self.pack(tag).returncode, 2)


class Skeleton(unittest.TestCase):
    """scripts/image_skeleton.sh <sources> <output folder>"""

    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        cls.folder = Path(folder.name) / "skeleton"
        cls.result = run("sh", SCRIPTS / "image_skeleton.sh", REPO, cls.folder)

    def test_cargo_finds_the_same_packages_and_programs(self):
        self.assertEqual(self.result.returncode, 0, self.result.stderr)

        def programs(root):
            result = run("cargo", "metadata", "--no-deps", "--offline", "--format-version", "1", cwd=root)
            self.assertEqual(result.returncode, 0, result.stderr)
            return sorted(
                (package["name"], target["name"], target["kind"])
                for package in json.loads(result.stdout)["packages"]
                for target in package["targets"]
                if set(target["kind"]) & {"bin", "lib", "proc-macro", "custom-build"}
            )

        self.assertEqual(programs(self.folder), programs(REPO))
        self.assertEqual((self.folder / "Cargo.lock").read_bytes(), (REPO / "Cargo.lock").read_bytes())

    def test_a_change_in_the_sources_does_not_change_it(self):
        self.assertEqual(self.result.returncode, 0, self.result.stderr)
        for path in self.folder.rglob("*.rs"):
            self.assertEqual(path.read_text(), "fn main() {}\n", path)


class Workflows(unittest.TestCase):
    def test_every_package_that_is_named_exists(self):
        metadata = run("cargo", "metadata", "--no-deps", "--offline", "--format-version", "1")
        self.assertEqual(metadata.returncode, 0, metadata.stderr)
        names = {package["name"] for package in json.loads(metadata.stdout)["packages"]}
        for path in [*WORKFLOWS.glob("*.yml"), REPO / "Dockerfile"]:
            for name in re.findall(r"(?:^|\s)(?:-p|--package)[ =]([\w-]+)", path.read_text()):
                with self.subTest(file=path.name, package=name):
                    self.assertIn(name, names)

    def test_a_release_has_the_server_and_cavectl_for_every_platform(self):
        text = RELEASE.read_text()
        for name in PROGRAMS:
            self.assertRegex(text, rf"-p {name}\b")
        for target in ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "aarch64-apple-darwin"):
            self.assertIn(f"target: {target}", text)

    def test_no_failure_is_hidden(self):
        for path in (RELEASE, SMOKE, IMAGE):
            with self.subTest(file=path.name):
                text = path.read_text()
                self.assertNotIn("|| true", text)
                self.assertNotIn("continue-on-error", text)

    def test_every_job_has_a_time_limit(self):
        for path in (RELEASE, SMOKE, IMAGE):
            with self.subTest(file=path.name):
                text = path.read_text()
                self.assertEqual(text.count("runs-on:"), text.count("timeout-minutes:"))

    def test_the_jobs_run_the_scripts(self):
        for path, scripts in (
            (SMOKE, ["quickstart_smoke.sh", "raft_3node_smoke.sh"]),
            (IMAGE, ["image_smoke.sh"]),
            (RELEASE, ["quickstart_smoke.sh", "package_release.sh"]),
        ):
            for script in scripts:
                with self.subTest(file=path.name, script=script):
                    self.assertIn(f"scripts/{script}", path.read_text())
                    self.assertTrue((SCRIPTS / script).stat().st_mode & 0o111)

    def test_the_toolchain_can_build_the_lock_file(self):
        needed = rust_that_the_page_asks_for()
        image = re.search(r"^FROM (?:--platform=\S+ )?rust:([\d.]+)", (REPO / "Dockerfile").read_text(), re.M)
        self.assertGreaterEqual(version(image.group(1)), needed)
        for path in (RELEASE, SMOKE):
            with self.subTest(file=path.name):
                text = path.read_text()
                self.assertIn("dtolnay/rust-toolchain@stable", text)
                self.assertNotRegex(text, r"toolchain: ")


if __name__ == "__main__":
    unittest.main()
