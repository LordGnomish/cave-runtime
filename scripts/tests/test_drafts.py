"""A draft leaves out what takes long, and that runs when it is ready.

CONTRIBUTING.md says it under "Drafts". Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import re
import unittest

from test_crate_dirs import REPO

#: Only a draft is without them: not `main`, a tag, a run by hand or by the clock.
WAITS = "github.event_name != 'pull_request' || !github.event.pull_request.draft"
LONG = {
    ("ci.yml", "Test"),
    ("image.yml", "Image (${{ matrix.arch }})"),
    ("release.yml", "Build (${{ matrix.target }})"),
    ("smoke.yml", "Quickstart and three nodes"),
    ("tests.yml", "Real containers and networks"),
}


class Drafts(unittest.TestCase):
    def setUp(self):
        self.waiting, self.types = {}, {}
        for path in sorted((REPO / ".github/workflows").glob("*.yml")):
            events, jobs = path.read_text("utf-8").split("\njobs:\n")
            for job in re.split(r"^  [\w-]+:\n", jobs, flags=re.M)[1:]:
                asks = re.search(r"^    if: (.*\.draft\b.*)$", job, re.M)
                if asks:
                    self.waiting[path.name, re.search(r"^    name: (.+)$", job, re.M)[1]] = asks[1]
            of_pull_requests = re.search(r"^  pull_request:\n((?:    .*\n)*)", events + "\n", re.M)
            named = re.search(r"^    types: \[(.+)\]$", of_pull_requests[1] if of_pull_requests else "", re.M)
            self.types[path.name] = set(named[1].split(", ")) if named else set()

    def test_what_takes_long_waits_and_nothing_else_does(self):
        self.assertEqual(self.waiting, dict.fromkeys(LONG, WAITS))

    def test_what_waits_begins_when_it_is_ready_and_with_each_push(self):
        for name, _ in LONG:
            with self.subTest(workflow=name):
                self.assertGreaterEqual(self.types[name], {"opened", "synchronize", "reopened", "ready_for_review"})


if __name__ == "__main__":
    unittest.main()
