"""What is released can be built: the packing, the image and their workflows.

Run from the root of the repository; it needs cargo, git, tar and a shell:

    python3 -m unittest discover -s scripts/tests
"""
import hashlib
import json
import os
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
BUILT = PROGRAMS + [f"{name}.{kind}" for name in PROGRAMS for kind in ("cdx.json", "licenses.html")]


def run(*command, cwd=REPO, **env):
    env = {**os.environ, **env}
    return subprocess.run(list(map(str, command)), cwd=cwd, env=env, capture_output=True, text=True)


def program(path, text):
    """A shell script in the place of a program."""
    path.parent.mkdir(exist_ok=True)
    path.write_text(f"#!/bin/sh\n{text}\n")
    path.chmod(0o755)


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

    def pack(self, tag="v1.2.3", **env):
        return run(SCRIPTS / "package_release.sh", tag, self.TARGET, self.built, self.out, **env)

    def test_the_files_belong_to_root(self):
        self.assertEqual(self.pack().returncode, 0)
        with tarfile.open(next(self.out.glob("*.tar.gz"))) as archive:
            for member in archive.getmembers():
                self.assertEqual((member.uid, member.gid), (0, 0), member.name)
                self.assertIn(member.uname, ("", "root"), member.name)

    def test_a_packing_that_stops_leaves_nothing(self):
        for name in ("sha256sum", "shasum"):
            program(self.built.parent / "bin" / name, "exit 1")
        path = f"{self.built.parent / 'bin'}:{os.environ['PATH']}"
        self.assertNotEqual(self.pack(PATH=path).returncode, 0)
        self.assertEqual(list(self.out.iterdir()) if self.out.exists() else [], [])

    def test_an_archive_has_the_programs_their_parts_and_the_licence(self):
        result = self.pack()
        self.assertEqual(result.returncode, 0, result.stderr)
        name = f"cave-runtime-v1.2.3-{self.TARGET}"
        with tarfile.open(self.out / f"{name}.tar.gz") as archive:
            files = {m.name: m for m in archive.getmembers() if m.isfile()}
        texts = [f"LICENSES/{path.name}" for path in (REPO / "LICENSES").iterdir()]
        self.assertIn("LICENSES/Apache-2.0.txt", texts)
        expected = BUILT + ["README.md", "LICENSE", "NOTICE"] + texts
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


class Version(unittest.TestCase):
    """scripts/check_release_version.sh <tag> <program>..."""

    def check(self, tag, *versions):
        with tempfile.TemporaryDirectory() as folder:
            programs = [Path(folder) / f"program{number}" for number in range(len(versions))]
            for path, text in zip(programs, versions):
                program(path, text)
            return run(SCRIPTS / "check_release_version.sh", tag, *programs).returncode

    def test_the_programs_say_the_version_of_the_tag(self):
        self.assertEqual(self.check("v0.2.0", "echo cave-runtime 0.2.0", "echo cavectl 0.2.0"), 0)
        self.assertEqual(self.check("v0.2.0-rc1", "echo cave-runtime 0.2.0-rc1"), 0)

    def test_another_version_ends_it(self):
        for tag, text in (
            ("v0.2.0", "echo cavectl 0.1.0"),
            ("v0.2.0", "echo cavectl 0.2.0-rc1"),
            ("v0.2.0", "exit 1"),
            ("0.2.0", "echo cavectl 0.2.0"),
        ):
            with self.subTest(tag=tag, text=text):
                self.assertEqual(self.check(tag, "echo cave-runtime 0.2.0", text), 1)


class Draft(unittest.TestCase):
    """scripts/draft_release.sh <tag> <folder of the archives>, with another gh"""

    TARGETS = ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "aarch64-apple-darwin")

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.dist = self.folder / "dist"
        self.dist.mkdir()
        self.files = []
        for target in self.TARGETS:
            archive = self.dist / f"cave-runtime-v1.2.3-{target}.tar.gz"
            archive.write_text(target)
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            (self.dist / f"{archive.name}.sha256").write_text(f"{digest}  {archive.name}\n")
            self.files += [archive.name, f"{archive.name}.sha256"]

    def draft(self, releases="true"):
        """`releases` is what gh does when it is asked for the releases."""
        log = self.folder / "log"
        program(self.folder / "bin" / "gh", f'case $1 in api) {releases} ;; *) echo "$@" >"{log}" ;; esac')
        path = f"{self.folder / 'bin'}:{os.environ['PATH']}"
        result = run(SCRIPTS / "draft_release.sh", "v1.2.3", self.dist, PATH=path, GH_REPO="example/example")
        return result, log.read_text().split() if log.exists() else None

    def test_every_archive_and_sum_is_on_a_draft(self):
        result, command = self.draft()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(command[:3], ["release", "create", "v1.2.3"])
        for word in ["--draft", "--verify-tag", *self.files]:
            self.assertIn(word, command)

    def test_a_release_that_is_there_or_an_answer_that_is_not_ends_it(self):
        for releases in ("echo https://example.com/releases/1", "exit 1"):
            with self.subTest(releases=releases):
                result, command = self.draft(releases)
                self.assertNotEqual(result.returncode, 0)
                self.assertIsNone(command)

    def test_an_upload_that_fails_says_what_to_do(self):
        program(self.folder / "bin" / "gh", "[ $1 = api ]")
        path = f"{self.folder / 'bin'}:{os.environ['PATH']}"
        result = run(SCRIPTS / "draft_release.sh", "v1.2.3", self.dist, PATH=path, GH_REPO="example/example")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("delete the draft", result.stderr)

    def test_a_missing_or_changed_file_ends_it(self):
        for name in self.files:
            path = self.dist / name
            before = path.read_text()
            for spoil in (Path.unlink, lambda path: path.write_text("another")):
                with self.subTest(name=name):
                    spoil(path)
                    result, command = self.draft()
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIsNone(command)
                path.write_text(before)


class ThreeNodes(unittest.TestCase):
    """scripts/raft_3node_smoke.sh with a program that starts and does not answer"""

    def test_a_failure_shows_what_the_nodes_wrote(self):
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            (folder / "target").mkdir()
            # `cluster init --data-dir <folder> ...` makes the authority, and the server ends.
            server = """[ "$1" = cluster ] || { echo the reason; exit 1; }
                mkdir -p "$4/pki" && touch "$4/pki/ca.crt" "$4/pki/ca.key\""""
            program(folder / "target" / "debug" / "cave-runtime", server)
            program(folder / "target" / "debug" / "cavectl", "exit 0")
            result = run(
                SCRIPTS / "raft_3node_smoke.sh",
                cwd=folder,
                SKIP_BUILD="1",
                WAIT_SECONDS="1",
                TMPROOT=str(folder / "nodes"),
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stderr.count("the reason"), 3, result.stderr + result.stdout)
            self.assertFalse((folder / "nodes").exists())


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
            (
                RELEASE,
                ["quickstart_smoke.sh", "check_release_version.sh", "package_release.sh", "draft_release.sh"],
            ),
        ):
            for script in scripts:
                with self.subTest(file=path.name, script=script):
                    self.assertIn(f"scripts/{script}", path.read_text())
                    self.assertTrue((SCRIPTS / script).stat().st_mode & 0o111)

    def test_a_change_in_what_a_build_takes_starts_it(self):
        """Every list of paths has what .dockerignore lets in, or what the job runs."""
        ignore = (REPO / ".dockerignore").read_text()
        lets_in = [line[1:] for line in ignore.splitlines() if line.startswith("!")]
        for event in ("push", "pull_request"):
            text = IMAGE.read_text().split(f"\n  {event}:\n")[1]
            paths = re.search(r"    paths:\n((?:      - .*\n)+)", text).group(1)
            for name in lets_in:
                with self.subTest(event=event, name=name):
                    if (event, name) == ("pull_request", "crates"):
                        name = "crates/**/Cargo.toml"  # the code alone is built on main
                    if name.startswith("scripts/image_"):
                        name = "scripts/image_*.sh"
                    self.assertRegex(paths, rf'"{re.escape(name)}(/\*\*)?"')
        paths = RELEASE.read_text().split("    paths:\n")[1].split("  workflow_dispatch:")[0]
        for script in re.findall(r"scripts/\w+\.sh", RELEASE.read_text().split("\njobs:\n")[1]):
            with self.subTest(script=script):
                self.assertIn(f'"{script}"', paths)

    def test_one_release_at_a_time_for_a_tag(self):
        # A pushed tag and a start by hand on that tag are the same tag.
        self.assertIn("group: release-${{ github.ref_name }}\n", RELEASE.read_text())

    def test_a_release_is_built_from_the_tag_that_it_runs_on(self):
        # The attestation names the commit of the run, not one that is checked out later.
        text = RELEASE.read_text()
        self.assertNotIn("inputs", text)
        self.assertNotRegex(text, r"\bref: ")
        self.assertIn('test "$GITHUB_REF_TYPE" = tag', text)

    def test_the_image_has_the_licences(self):
        text = (REPO / "Dockerfile").read_text()
        folder = "/usr/share/licenses/cave-runtime/"
        self.assertIn(f"\nCOPY LICENSE NOTICE {folder}\n", text)
        self.assertIn(f"\nCOPY LICENSES {folder}LICENSES/\n", text)
        self.assertIn(folder.rstrip("/"), " ".join((REPO / "NOTICE").read_text().split()))

    def test_the_image_names_the_port_that_the_server_has(self):
        self.assertEqual(re.findall(r"^EXPOSE (.*)", (REPO / "Dockerfile").read_text(), re.M), ["8080"])

    def test_the_health_check_asks_the_server_itself(self):
        # Docker gives every container the proxy that its client has.
        command = re.search(r"^ +CMD (\[.*wget.*\])", (REPO / "Dockerfile").read_text(), re.M)
        self.assertIn('"-Y", "off"', command.group(1))

    def test_the_addresses_of_the_project_lead_to_its_repository(self):
        other = "github.com/" + "cave-runtime"
        found = run("git", "grep", "-lF", other, "--", ".", ":!docs/adr")
        self.assertEqual(found.stdout.split(), [])
        # The watchers put the address together from two values, or take the pair.
        pair = r'org *= *"cave-runtime"|"cave-runtime/cave-[a-z-]*"'
        found = run("git", "grep", "-lE", pair, "--", "*.toml", "*.json", "*/src/projects.rs", "docs/*.md")
        self.assertEqual(found.stdout.split(), [])

    def test_the_two_pages_name_decisions_that_are_there(self):
        there = [path.name for path in (REPO / "docs" / "adr").iterdir()]
        for path in (REPO / "README.md", REPO / "docs" / "quickstart.md"):
            for name in set(re.findall(r"ADR-[A-Z]+(?:-[A-Z]+)*-\d+", path.read_text())):
                with self.subTest(page=path.name, name=name):
                    self.assertTrue(any(file.startswith(name) for file in there))

    def test_the_links_of_the_two_pages_lead_to_files(self):
        for path in (REPO / "README.md", REPO / "docs" / "quickstart.md"):
            for link in re.findall(r"\]\(([^)\s]+)\)", path.read_text()):
                if not re.match(r"[a-z]+:|#", link):
                    with self.subTest(page=path.name, link=link):
                        self.assertTrue((path.parent / link.split("#")[0]).exists())

    def test_every_program_with_tests_that_need_more_is_in_the_list(self):
        """Those for root, and those with the programs of Kubernetes. cave-cri is
        run whole; the others are a list in tests.yml, or in a trial it starts."""
        lists = [WORKFLOWS / "tests.yml", *(REPO / "scripts" / "trial").glob("*.sh")]
        listed = {name for path in lists for name in re.findall(r"--test (\w+)", path.read_text())}
        found = set()
        for path in REPO.glob("crates/*/*/tests/**/*.rs"):
            crate, program = path.relative_to(REPO).parts[2], path.relative_to(REPO).parts[4]
            text = path.read_text()
            if crate == "cave-cri" or "fn root(" in text or program == "common":
                continue  # or the helper that the programs ask
            if re.search(r"needs::root\(|it needs root|\"netns\"|in_new_namespaces\(|programs_for\(\"|programs_for\(test|RealApi::start|ApiServer::shared", text):
                found.add(program.removesuffix(".rs"))
        self.assertGreaterEqual(found, {"node_real", "pod_network", "service_rules", "secret_key", "first_start", "cluster_dns", "many_pods"})
        self.assertEqual(found - listed, set())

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
