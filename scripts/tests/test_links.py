"""The papers at the top of the repository link to files that are there, and name
pages of the server that are there. And what somebody else does to an address of
theirs turns no pull request and no `main` red."""
import re
import unittest

from test_crate_dirs import REPO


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


class Outside(unittest.TestCase):
    """docs.yml: addresses of others are looked at once a week, by a job that is never red."""

    def setUp(self):
        text = (REPO / ".github/workflows/docs.yml").read_text("utf-8")
        self.events, jobs = text.split("\njobs:\n")
        parts = re.split(r"^  ([\w-]+):\n", jobs, flags=re.M)
        self.jobs = dict(zip(parts[1::2], parts[2::2]))

    def test_a_pull_request_and_main_look_only_at_files_of_ours(self):
        job = self.jobs["lychee-links"]
        self.assertRegex(job, r"\n +--offline\n")
        self.assertIn("\n          fail: true\n", job)
        self.assertIn("\n    if: github.event_name != 'schedule'\n", job)

    def test_files_without_a_link_turn_a_pull_request_not_red_but_main(self):
        self.assertIn("\n          failIfEmpty: ${{ github.event_name != 'pull_request' }}\n", self.jobs["lychee-links"])

    def test_addresses_of_others_are_for_the_clock_and_turn_nothing_red(self):
        job = self.jobs["addresses-outside"]
        self.assertRegex(self.events, r'\n  schedule:\n    - cron: "\d+ \d+ \* \* \d"\n')
        self.assertIn("\n    if: github.event_name == 'schedule' || github.event_name == 'workflow_dispatch'\n", job)
        self.assertNotIn("--offline", job)
        self.assertIn("\n          fail: false\n", job)

    def test_no_other_workflow_asks_them(self):
        for path in (REPO / ".github/workflows").glob("*.yml"):
            if path.name != "docs.yml":
                self.assertNotIn("lychee", path.read_text("utf-8"), path.name)


if __name__ == "__main__":
    unittest.main()
