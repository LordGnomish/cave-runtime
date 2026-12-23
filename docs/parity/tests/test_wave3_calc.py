"""wave3-calc.py finds the crates in area folders (`crates/<area>/<crate>`).

Run from the root of the repository:

    python3 -m unittest discover -s docs/parity/tests
"""
import json
import subprocess
import sys
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "wave3-calc.py"


class Wave3Calc(unittest.TestCase):
    def test_the_crates_of_this_repository_are_found(self):
        done = subprocess.run(
            [sys.executable, SCRIPT, "--json"], capture_output=True, text=True, check=True
        )
        crates = json.loads(done.stdout)
        self.assertGreater(len(crates), 50)
        self.assertGreater(sum("overall" in crate for crate in crates), 50)


if __name__ == "__main__":
    unittest.main()
