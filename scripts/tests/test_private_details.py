"""scripts/check_private_details.py finds what belongs to one computer or person.

The names below are put together from two parts, so that the check does not
find this file.
"""
import contextlib
import io
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_crate_dirs import REPO, load, write

check = load("check_private_details")

MAC = "/Users" + "/somebody"
LINUX = "/home" + "/somebody"
PERSON = "somebody" + "@mail.net"


class Patterns(unittest.TestCase):
    def found(self, text):
        return [line for line, _ in check.findings_in(text)]

    def test_a_home_folder_is_found_with_its_line(self):
        text = f"first\ncd {MAC}/Code\n<string>{LINUX}/bin:/bin</string>\nPath('{MAC}')\n"
        self.assertEqual(self.found(text), [2, 3, 4])

    def test_every_folder_of_a_line_is_found(self):
        self.assertEqual(self.found(f"{MAC}/a:{MAC}/b"), [1, 1])

    def test_a_folder_that_stands_for_any_account_may_stay(self):
        for text in (
            "$HOME/Code", "~/Code", "/Users/<user>/x", "/Users/$USER/x", "/Users/you/.cave",
            "/home/user/project", "/home/runner/work", "$WORK/home/.cave", "${ROOT}/home/a",
            "docs/home/page.md", "the folder /home.",
        ):
            self.assertEqual(self.found(text), [], text)

    def test_an_address_of_a_person_is_found(self):
        self.assertEqual(self.found(f"Owner: Somebody ({PERSON})\n\n<{PERSON}>"), [1, 3])

    def test_addresses_of_the_project_noreply_and_examples_may_stay(self):
        for text in (
            "security@cave-runtime.dev", "noreply@anthropic.com",
            "1+name@users.noreply.example.com", "alice@example.com", "a@mail.example.org",
            "ada@acme.test", "admin@cave.local", "HTTP/a.example.com@EXAMPLE.COM",
            "postgres://user:password@database.net:5432/x", "actions/checkout@v7",
        ):
            self.assertEqual(self.found(text), [], text)

    def test_a_domain_that_only_ends_like_an_example_is_found(self):
        self.assertEqual(self.found("somebody@" + "notexample.com"), [1])

    def test_an_address_after_a_url_is_not_its_login(self):
        self.assertEqual(self.found(f"https://example.com/a {PERSON}"), [1])


class Repository(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)

    def run_check(self):
        subprocess.run(["git", "-C", str(self.root), "add", "-A"], check=True)
        said = io.StringIO()
        with contextlib.redirect_stderr(said), contextlib.redirect_stdout(said):
            code = check.main(self.root)
        return code, said.getvalue()

    def test_it_says_where_and_not_what(self):
        write(self.root, "docs/a b.md", f"x\n{MAC}/x {PERSON}\n")
        code, said = self.run_check()
        self.assertEqual(code, 1)
        self.assertEqual(said.count("docs/a b.md:2: "), 2)
        self.assertNotIn("somebody", said)

    def test_authors_records_and_files_that_are_not_text_are_left_out(self):
        write(self.root, "AUTHORS", PERSON)
        write(self.root, "docs/adr/ADR-1.md", PERSON)
        write(self.root, "picture.png", f"\0{MAC}/x")
        write(self.root, "good.md", "$HOME/x")
        self.assertEqual(self.run_check()[0], 0)

    def test_only_authors_itself_is_left_out(self):
        write(self.root, "AUTHORS.md", PERSON)
        self.assertEqual(self.run_check()[0], 1)

    def test_this_repository_has_none(self):
        self.assertEqual(check.check(REPO), [])


if __name__ == "__main__":
    unittest.main()
