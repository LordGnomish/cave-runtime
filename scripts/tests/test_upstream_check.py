"""`scripts/upstream_check.py` asks the upstreams for what the manifests say of them.

Nothing here leaves the computer: the repositories are folders, and the archives
and licences come from a small server on the loopback address.

    python3 -m unittest discover -s scripts/tests
"""
import base64
import http.server
import io
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))

import upstream_check as check  # noqa: E402

GO = """package mvcc

func TestPut(t *testing.T) {
	for _, tt := range []struct{ name string }{{name: "creates a key"}, {name: `second`}} {
		t.Run(tt.name, func(t *testing.T) {})
	}
}
func (s *Suite) TestOfASuite() {}
func testHelper(t *testing.T) {}
func TestCommented(t *testing.T) {}
// func TestGone(t *testing.T) {}
"""


class Names(unittest.TestCase):
    """The names of tests in a file, by the language it is written in."""

    def names(self, path, text):
        return {(found.group, found.name) for found in check.tests_in(path, text)}

    def test_go(self):
        found = self.names("server/mvcc/kvstore_test.go", GO)
        self.assertEqual(found, {("", "TestPut"), ("Suite", "TestOfASuite"), ("", "TestCommented")})

    def test_go_with_ginkgo(self):
        text = 'var _ = Describe("a", func() {\n\tIt("starts", func() {})\n\tPIt("waits", f)\n\tEntry("one", 1),\n\tExit("no")\n})\n'
        self.assertEqual(self.names("tests/vm_test.go", text), {("", "starts"), ("", "waits"), ("", "one")})

    def test_go_outside_of_a_test_file_has_none(self):
        self.assertEqual(self.names("server/mvcc/kvstore.go", GO), set())

    def test_rust(self):
        text = "#[test]\nfn one() {}\n#[tokio::test(flavor = \"x\")]\n#[ignore]\npub async fn two() {}\nfn three() {}\n"
        self.assertEqual(self.names("src/lib.rs", text), {("", "one"), ("", "two")})

    def test_python(self):
        text = "class TestA(TestCase):\n    def test_in(self): pass\n    def helper(self): pass\n\ndef test_out(): pass\n"
        self.assertEqual(self.names("tests/test_a.py", text), {("TestA", "test_in"), ("", "test_out")})

    def test_java_and_kotlin(self):
        text = "class ATest {\n  @Test\n  public void one() throws E {}\n  @Test(timeout = 3)\n  void two() {}\n  void three() {}\n}"
        self.assertEqual(self.names("src/test/java/ATest.java", text), {("ATest", "one"), ("ATest", "two")})
        text = "class BTest {\n @Test\n fun `with a space`() {}\n}"
        self.assertEqual(self.names("src/test/kotlin/BTest.kt", text), {("BTest", "with a space")})

    def test_annotations_of_a_project(self):
        text = "class ATest {\n @ClusterTest(x = 1)\n void one() {}\n @VisibleForTesting\n void two() {}\n}"
        self.assertEqual(self.names("src/test/java/ATest.java", text), {("ATest", "one")})

    def test_many_empty_lines_take_no_time(self):
        for path in ("test/ATest.java", "test/a.tcl", "test/a.cpp"):
            began = time.monotonic()
            self.assertEqual(self.names(path, "\n" * 40000), set())
            self.assertLess(time.monotonic() - began, 1)

    def test_junit_3_has_no_annotation(self):
        self.assertEqual(self.names("test/ATest.java", "public void testOld() {}"), {("ATest", "testOld")})

    def test_typescript_and_lua(self):
        text = "describe('x', () => { it('does it', f); test.each(a)(\"each\", f); test(`other`, f) })"
        self.assertEqual(self.names("src/a.test.ts", text), {("", "does it"), ("", "each"), ("", "other")})
        self.assertEqual(self.names("spec/a_spec.lua", 'it("goes", function() end)'), {("", "goes")})

    def test_tcl(self):
        text = 'test {SET and GET an item} {\n}\n    test "ZADD $type" {\n}\n'
        self.assertEqual(self.names("tests/unit/a.tcl", text), {("", "SET and GET an item"), ("", "ZADD $type")})

    def test_cpp(self):
        text = 'TEST(Eval, simple) {}\nTEST_F(Fix, two) {}\nTEST_CASE("a case") {}'
        self.assertEqual(self.names("test/eval_test.cpp", text), {("Eval", "simple"), ("Fix", "two"), ("", "a case")})


class Upstreams(unittest.TestCase):
    """What a manifest says about where it comes from."""

    def pins(self, text):
        return [(p.repo, p.version, p.sha) for p in check.pins_of(check.tomllib.loads(text))]

    def test_every_table_of_upstreams_is_read_and_our_own_project_is_none(self):
        text = """
            [upstream]
            org = "a"
            repo = "b"
            version = "v1"
            source_sha = "x"
            [[upstreams]]
            org = "c"
            repo = "d"
            version = "v2"
            [[secondary_upstreams]]
            org = "LordGnomish"
            repo = "cave-runtime"
            version = "v3"
            [upstream_trivy]
            org = "e"
            repo = "f"
            version = "v4"
            sha = "y"
        """
        self.assertEqual(self.pins(text), [("a/b", "v1", "x"), ("c/d", "v2", None), ("e/f", "v4", "y")])

    def test_an_upstream_that_is_named_twice_is_one(self):
        text = '[upstream]\norg="a"\nrepo="b"\nversion="v1"\nsource_sha="x"\n[[upstreams]]\norg="a"\nrepo="b"\nversion="v1"\n'
        self.assertEqual(self.pins(text), [("a/b", "v1", "x")])

    def test_two_commits_for_one_version_are_two_pins(self):
        table = 'org="a"\nrepo="b"\nversion="v1"\nsource_sha='
        self.assertEqual(self.pins(f'[upstream]\n{table}"x"\n[[upstreams]]\n{table}"y"\n'), [("a/b", "v1", "x"), ("a/b", "v1", "y")])


class World(unittest.TestCase):
    """The script itself, in a repository with one crate."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.top = Path(folder.name)
        self.root = self.top / "ours"
        self.manifest = self.root / "crates/data/cave-x/parity.manifest.toml"
        self.manifest.parent.mkdir(parents=True)
        self.git(self.top, "init", "-q", "-b", "main", str(self.root))

        upstream = self.top / "github/etcd-io/etcd"
        upstream.mkdir(parents=True)
        self.git(upstream, "init", "-q", "-b", "main")
        self.git(upstream, "commit", "-q", "--allow-empty", "-m", "one")
        self.git(upstream, "tag", "v3.6.0")
        self.older = self.git(upstream, "rev-parse", "HEAD")
        self.git(upstream, "commit", "-q", "--allow-empty", "-m", "two")
        self.git(upstream, "tag", "-a", "v3.7.5", "-m", "a tag with a text")
        self.commit = self.git(upstream, "rev-parse", "v3.7.5^{commit}")
        self.object = self.git(upstream, "rev-parse", "v3.7.5")

        self.files = {"server/mvcc/kvstore_test.go": GO, "server/mvcc/other_test.go": "func TestElsewhere(t *testing.T) {}"}
        self.licence = {"license": {"spdx_id": "Apache-2.0"}, "content": ""}
        self.asked = []
        self.breaks_off = ""  # in the middle of the answers with this in their path
        world = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                world.asked.append(self.path)
                if "/license" in self.path:
                    status, body = 200, json.dumps(world.licence).encode()
                elif self.path == f"/repos/etcd-io/etcd/commits/{world.commit[:12]}":
                    status, body = 200, json.dumps({"sha": world.commit}).encode()
                elif self.path == f"/etcd-io/etcd/tar.gz/{world.older}":
                    status, body = 200, world.archive({"kv_test.go": "func TestPut(t *testing.T) {}\nfunc TestOld(t *testing.T) {}"})
                elif self.path == f"/etcd-io/etcd/tar.gz/{world.commit}":
                    status, body = 200, world.archive()
                else:
                    status, body = 404, b"{}"
                self.send_response(status)
                if world.breaks_off and world.breaks_off in self.path:
                    self.send_header("Content-Length", str(len(body)))
                    body = body[: len(body) // 2]
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        here = f"http://127.0.0.1:{server.server_port}"
        self.env = {
            "PATH": os.environ["PATH"],
            "GITHUB_API_URL": here,
            "UPSTREAM_ARCHIVES": here,
            "UPSTREAM_WAITS": "0 0",
            "UPSTREAM_GIT": (self.top / "github").as_uri(),
        }

    def git(self, folder, *arguments):
        who = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"]
        return subprocess.check_output(["git", *who, *arguments], cwd=folder, text=True).strip()

    def archive(self, files=None):
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode="w:gz") as tar:
            for name, text in (files or self.files).items():
                member = tarfile.TarInfo(f"etcd-3.7.5/{name}")
                member.size = len(text.encode())
                tar.addfile(member, io.BytesIO(text.encode()))
        return out.getvalue()

    def write(self, *names, version="v3.7.5", sha=None, more=""):
        text = f'[upstream]\norg = "etcd-io"\nrepo = "etcd"\nversion = "{version}"\n'
        if sha != "":
            text += f'source_sha = "{sha or self.commit}"\n'
        text += "".join(f"[[tests]]\nupstream_test = {json.dumps(name)}\nlocal_test = \"a\"\n" for name in names)
        self.manifest.write_text(text + more)

    def save(self):
        self.git(self.root, "add", "-A")
        self.git(self.root, "commit", "-q", "-m", "saved")

    def run_script(self, *arguments):
        command = [sys.executable, str(REPO / "scripts/upstream_check.py"), *arguments, "--root", str(self.root)]
        return subprocess.run(command, capture_output=True, text=True, env=self.env, timeout=60)

    # Pins

    def test_the_commit_of_the_tag_is_right(self):
        self.write()
        result = self.run_script("pins")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_pin_that_is_not_the_commit_of_its_version_is_wrong_and_the_right_one_is_said(self):
        for sha in ("a1b2c3d4e5" * 4, "v3.7.5", self.commit[:12], self.object, ""):
            with self.subTest(sha=sha):
                self.write(sha=sha)
                result = self.run_script("pins")
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("cave-x", result.stdout)
                self.assertIn(self.commit, result.stdout)

    def test_a_version_without_v_is_the_same_tag_and_a_branch_is_no_version(self):
        self.write(version="3.7.5")
        self.assertEqual(self.run_script("pins").returncode, 0)
        self.write(version="main")
        result = self.run_script("pins")
        self.assertEqual(result.returncode, 1)
        self.assertIn("no tag", result.stdout)

    def test_tags_that_are_near_are_said(self):
        self.write(version="3.7")
        self.assertIn("near are `v3.7.5`", self.run_script("pins").stdout)

    def test_a_tag_that_is_named_otherwise_is_said_in_the_manifest(self):
        self.write(version="3.7", more="")
        text = self.manifest.read_text().replace('version = "3.7"', 'version = "3.7"\ntag = "v3.7.5"')
        self.manifest.write_text(text)
        self.assertEqual(self.run_script("pins").returncode, 0)

    def test_a_commit_without_a_tag_as_go_names_it(self):
        for commit, code in ((self.commit[:12], 0), ("a1b2c3d4e5f6", 1)):
            self.write(version=f"v0.0.0-20260218021500-{commit}")
            self.assertEqual(self.run_script("pins").returncode, code)

    def test_git_that_does_not_end_is_not_good(self):
        programs = self.top / "programs"
        programs.mkdir()
        (programs / "git").write_text("#!/bin/sh\nexec sleep 30\n")
        (programs / "git").chmod(0o755)
        self.write()
        self.env |= {"PATH": f"{programs}:{self.env['PATH']}", "UPSTREAM_SECONDS": "0.1"}
        result = self.run_script("pins")
        self.assertEqual(result.returncode, 2, result.stdout)

    def test_a_repository_that_does_not_answer_is_not_good(self):
        self.write()
        self.env["UPSTREAM_GIT"] = (self.top / "nowhere").as_uri()
        result = self.run_script("pins")
        self.assertEqual(result.returncode, 2, result.stdout)
        self.assertIn("not asked", result.stdout)

    # Names of tests

    def test_names_that_are_there(self):
        self.write(
            "TestPut",
            "TestPut/creates_a_key",
            "TestPut/second",
            "server/mvcc/kvstore_test.go::TestPut",
            "etcd-io/etcd TestElsewhere",
            more='[[upstream_test]]\nupstream_path = "server/mvcc/kvstore_test.go"\nupstream_name = "TestPut/second"\nstatus = "ported"\n',
        )
        result = self.run_script("tests")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_the_name_of_a_file_is_that_of_a_file_of_tests(self):
        self.files["README.md"] = "text"
        self.files["web/a.test.tsx"] = "it('x', f)"
        self.write("kvstore_test.go", "server/mvcc/kvstore_test.go", "a.test.tsx", "README.md")
        result = self.run_script("tests")
        self.assertIn("1 of 4", result.stdout)
        self.assertIn("README.md", result.stdout)

    def test_names_that_are_not_there(self):
        for name, said in (
            ("TestInvented", "not there"),
            ("qwen-scaffold pending review", "not there"),
            ("TestPut/no_such_case", "no such case"),
            ("server/mvcc/kvstore_test.go::TestElsewhere", "server/mvcc/other_test.go"),
            ("server/none_test.go::TestPut", "server/mvcc/kvstore_test.go"),
            ("", "no name"),
        ):
            with self.subTest(name=name):
                self.write("TestPut", name)
                result = self.run_script("tests")
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(said, result.stdout)
                self.assertIn("1 of 2", result.stdout)

    def test_a_class_and_its_method_and_a_class_alone(self):
        self.files["src/test/java/PutTest.java"] = "class PutTest { @Test public void one() {} }"
        self.files["src/test/java/OddTest.java"] = "class OddTest { @Odd public void one() {} }"
        self.write("PutTest", "PutTest.one", "PutTest#one", "OddTest", "PutTest.two")
        result = self.run_script("tests")
        self.assertIn("1 of 5", result.stdout)
        self.assertIn("PutTest.two", result.stdout)

    def test_sources_in_which_no_test_is_found_say_so(self):
        self.files = {"src/a.sql": "SELECT 1;"}
        self.write("select one")
        result = self.run_script("tests")
        self.assertEqual(result.returncode, 1)
        self.assertIn("no test is found in the sources of etcd-io/etcd", result.stdout)

    def test_what_was_read_is_said(self):
        self.write("TestPut")
        self.assertIn("etcd-io/etcd v3.7.5: 2 files, 4 tests", self.run_script("tests").stderr)

    def test_the_names_are_looked_up_at_the_tag_also_when_the_pin_is_wrong(self):
        self.write("TestPut", sha="a1b2c3d4e5" * 4)
        self.assertEqual(self.run_script("tests").returncode, 0)

    def test_a_free_licence_that_github_does_not_name_is_known_by_its_words(self):
        for words in (
            "PostgreSQL Database Management System\nPermission to use, copy, modify, and distribute this software and its",
            "Permission to use, copy, modify, and/or distribute this software for any\npurpose with or without fee",
        ):
            with self.subTest(words=words):
                content = base64.b64encode(words.encode()).decode()
                self.licence = {"license": {"spdx_id": "NOASSERTION"}, "content": content}
                self.write("TestPut")
                result = self.run_script("tests")
                self.assertEqual(result.returncode, 0, result.stdout)

    def test_sources_whose_licence_does_not_allow_it_are_not_opened(self):
        for licence in (
            {"license": {"spdx_id": "BUSL-1.1"}, "content": ""},
            {"license": {"spdx_id": "SSPL-1.0"}, "content": ""},
            {"license": {"spdx_id": "NOASSERTION"}, "content": ""},
            None,
        ):
            with self.subTest(licence=licence):
                self.licence, self.asked = licence or {}, []
                self.write("TestPut")
                result = self.run_script("tests")
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn("not opened", result.stdout)
                self.assertFalse([path for path in self.asked if "tar.gz" in path])

    def test_an_archive_that_does_not_come_is_not_good(self):
        self.write("TestPut")
        self.env["UPSTREAM_ARCHIVES"] = "http://127.0.0.1:9"
        self.assertEqual(self.run_script("tests").returncode, 2)

    def test_an_answer_that_breaks_off_is_asked_for_again_and_is_not_good(self):
        for path in ("/license", "/tar.gz/", "/commits/"):
            with self.subTest(path=path):
                self.write("TestPut", version=f"v0.0.0-20260218021500-{self.commit[:12]}")
                self.breaks_off, self.asked = path, []
                result = self.run_script("tests")
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertIn("not asked", result.stdout)
                self.assertEqual(len([asked for asked in self.asked if path in asked]), 3)

    def test_what_could_not_be_asked_is_counted_also_when_it_was_said_before(self):
        self.write("TestPut")
        self.save()
        self.env["UPSTREAM_ARCHIVES"] = "http://127.0.0.1:9"
        result = self.run_script("tests", "--since", "HEAD")
        self.assertEqual(result.returncode, 0)
        self.assertIn("1 could not be asked", result.stdout)

    # What was wrong before

    def test_what_was_wrong_before_is_listed_and_does_not_count(self):
        self.write("TestInvented", sha="v3.7.5")
        self.save()
        self.manifest.write_text(self.manifest.read_text() + "# a remark\n")
        for command in ("pins", "tests"):
            result = self.run_script(command, "--since", "HEAD")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("before", result.stdout)
            self.assertEqual(self.run_script(command).returncode, 1)

    def test_what_is_new_counts(self):
        self.write("TestInvented", sha="v3.7.5")
        self.save()
        self.write("TestInvented", "TestInventedToo", sha="a1b2c3d4e5" * 4)
        self.assertEqual(self.run_script("pins", "--since", "HEAD").returncode, 1)
        self.assertEqual(self.run_script("tests", "--since", "HEAD").returncode, 1)

    def test_a_test_that_is_gone_in_a_newer_version_counts(self):
        self.write("TestPut", "TestOld", "TestNever", version="v3.6.0", sha=self.older)
        self.save()
        self.write("TestPut", "TestOld", "TestNever")
        result = self.run_script("tests", "--since", "HEAD")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("2 of 3", result.stdout)
        self.assertIn("1 count", result.stdout)
        self.assertRegex(result.stdout, r"TestOld .*\*\*wrong\*\*")
        self.assertRegex(result.stdout, r"TestNever .*said before")

    def test_only_the_manifests_that_changed_are_asked_for(self):
        self.write("TestInvented")
        self.save()
        result = self.run_script("tests", "--since", "HEAD", "--changed")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("TestInvented", result.stdout)
        self.assertEqual(self.asked, [])

    def test_the_answers_as_json(self):
        self.write("TestPut", "TestInvented")
        out = self.top / "answers.json"
        self.run_script("tests", "--json", str(out))
        answers = {row["name"]: row["there"] for row in json.loads(out.read_text())}
        self.assertEqual(answers, {"TestPut": True, "TestInvented": False})


if __name__ == "__main__":
    unittest.main()
