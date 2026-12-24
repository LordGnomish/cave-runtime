"""The papers at the top of the repository link to files that are there."""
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


if __name__ == "__main__":
    unittest.main()
