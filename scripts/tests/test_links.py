"""The papers at the top of the repository link to files that are there, and name
pages of the server that are there."""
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


if __name__ == "__main__":
    unittest.main()
