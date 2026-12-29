"""The papers at the top of the repository link to files that are there, and name
pages of the server that are there. And what somebody else does to an address of
theirs turns no pull request and no `main` red."""
import re
import subprocess
import unittest
from unittest import mock

from test_crate_dirs import REPO, load

outside_links = load("outside_links")


class Links(unittest.TestCase):
    def test_every_link_to_a_file_leads_somewhere(self):
        for paper in sorted(REPO.glob("*.md")):
            for number, line in enumerate(paper.read_text("utf-8").splitlines(), 1):
                for target in re.findall(r"\]\(([^)#\s]+)", line):
                    if "://" in target or target.startswith("mailto:"):
                        continue
                    with self.subTest(place=f"{paper.name}:{number}", target=target):
                        self.assertTrue((REPO / target).exists())

    def test_a_page_of_the_portal_that_a_paper_names_is_there(self):
        code = "".join(path.read_text("utf-8") for crate in ("cave-portal", "cave-runtime")
                       for path in (REPO / "crates/ops" / crate / "src").rglob("*.rs"))
        for paper in [*sorted(REPO.glob("*.md")), REPO / "docs/quickstart.md"]:
            for page in re.findall(r"`(/admin/[\w/-]+|/api/(?:parity|portal/)[\w/-]*)`", paper.read_text("utf-8")):
                with self.subTest(paper=paper.name, page=page):
                    self.assertIn(f'"{page}"', code)


class Workflow(unittest.TestCase):
    """docs.yml: links between files of ours for every change, addresses of others once a week."""

    def setUp(self):
        text = (REPO / ".github/workflows/docs.yml").read_text("utf-8")
        self.events, jobs = text.split("\njobs:\n")
        parts = re.split(r"^  ([\w-]+):\n", jobs, flags=re.M)
        self.jobs = dict(zip(parts[1::2], parts[2::2]))

    def test_every_change_looks_at_all_papers_and_at_files_of_ours_only(self):
        job = self.jobs["lychee-links"]
        self.assertNotIn("paths", self.events)  # a link can also break when what it leads to goes
        self.assertRegex(job, r"\n +args: --offline --no-progress --hidden '\*\*/\*\.md'\n +fail: true\n")
        self.assertIn("\n    if: github.event_name != 'schedule'\n", job)
        self.assertIn('test "$ended" = 2', job)  # a broken link is planted

    def test_addresses_of_others_are_for_the_clock_and_turn_nothing_red(self):
        job = self.jobs["addresses-outside"]
        self.assertRegex(self.events, r'\n  schedule:\n    - cron: "\d+ \d+ \* \* \d"\n')
        self.assertIn("\n    if: github.ref == 'refs/heads/main' && contains('schedule workflow_dispatch', github.event_name)\n", job)
        self.assertIn("\n          fail: false\n", job)
        self.assertIn("--scheme http --scheme https", job)  # a file of ours is no address of others
        self.assertIn("\n    concurrency: addresses-outside\n", job)  # never two that write at once
        self.assertIn('run: scripts/outside_links.py addresses.md "${{ steps.lychee.outputs.exit_code }}"\n', job)

    def test_nothing_else_asks_them_or_writes_an_issue(self):
        for path in (REPO / ".github/workflows").glob("*.yml"):
            if path.name != "docs.yml":
                self.assertNotIn("lychee", path.read_text("utf-8"), path.name)
        self.assertEqual([name for name, job in self.jobs.items() if "issues: write" in job], ["addresses-outside"])


class Issue(unittest.TestCase):
    """outside_links.py: one issue, the same each time, and only after a whole look."""

    def test_what_becomes_of_the_issue(self):
        def issue(number, state, title=outside_links.TITLE):
            return {"number": number, "state": state, "title": title}

        other = issue(3, "open", "Something else")
        for ended, issues, expected in (
            ("2", [], [("new", "open")]),
            ("2", [other], [("new", "open")]),
            ("2", [other, issue(7, "open")], [(7, "open")]),
            ("2", [issue(7, "closed")], [(7, "open")]),
            ("2", [issue(9, "open"), issue(7, "closed"), issue(8, "closed")], [(7, "open"), (9, "closed")]),
            ("0", [], []),
            ("0", [other, issue(7, "closed")], []),
            ("0", [issue(9, "open"), issue(7, "closed"), issue(8, "open")], [(8, "closed"), (9, "closed")]),
        ):
            with self.subTest(ended=ended, issues=issues):
                self.assertEqual(outside_links.decide(ended, issues), expected)

    def test_nothing_changes_when_not_all_were_looked_at(self):
        for ended in ("", "1", "3", "101"):
            with self.subTest(ended=ended), self.assertRaisesRegex(SystemExit, "not all addresses"):
                outside_links.decide(ended, [{"number": 7, "state": "open", "title": outside_links.TITLE}])

    def test_what_github_is_asked(self):
        asked = []

        def run(command, **_):
            asked.append(command)
            return subprocess.CompletedProcess(command, 0, stdout=self.answer)

        ours = '{"number": 7, "state": "closed", "title": "%s"}\n' % outside_links.TITLE
        for self.answer, last in (("", ["repos/a/b/issues", "-f", f"title={outside_links.TITLE}"]),
                                  (ours, ["-X", "PATCH", "repos/a/b/issues/7", "-f", "state=open"])):
            with mock.patch.dict("os.environ", GITHUB_REPOSITORY="a/b"):
                outside_links.main("report.md", "2", run)
            self.assertIn("--paginate", asked[-2])
            self.assertIn("state=all", asked[-2][3])
            self.assertEqual(asked[-1], ["gh", "api", "--silent", *last, "-F", "body=@report.md"])


if __name__ == "__main__":
    unittest.main()
