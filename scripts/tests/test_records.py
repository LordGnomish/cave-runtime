"""The index of the decision records says the same as the records.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import re
import unittest

from test_crate_dirs import REPO

RECORDS = REPO / "docs/adr"
WAITS = "Pending the owner's ratification"


class Records(unittest.TestCase):
    def setUp(self):
        self.group_of, group = {}, ""
        for line in (RECORDS / "README.md").read_text("utf-8").splitlines():
            if line.startswith("### "):
                group = line[4:]
            for name in re.findall(r"^\| \[[^\]]+\]\((ADR-[^)]+)\)", line):
                self.group_of[name] = group

    def test_every_record_has_a_row(self):
        self.assertEqual(set(self.group_of), {path.name for path in RECORDS.glob("ADR-*.md")})

    def test_what_waits_for_the_owner_says_so_in_both_places(self):
        for name, group in self.group_of.items():
            with self.subTest(record=name):
                state = re.search(r"^\W*Status:.*", (RECORDS / name).read_text("utf-8"), re.M)
                waits = state is not None and WAITS.lower() in state[0].lower()
                self.assertEqual(waits, group == WAITS)


if __name__ == "__main__":
    unittest.main()
