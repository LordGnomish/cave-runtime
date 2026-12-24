"""The dashboards and the alerts are those of their generator.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests

Whether they ask for names that the program has is tested in cave-runtime
(`src/metrics/tests.rs`).
"""
import importlib.util
import unittest
from pathlib import Path

GENERATOR = Path(__file__).resolve().parents[2] / "observability" / "generate.py"


def generator():
    spec = importlib.util.spec_from_file_location("generate", GENERATOR)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Observability(unittest.TestCase):
    def test_the_files_are_those_of_the_generator(self):
        wrong = [str(file) for file in generator().not_up_to_date()]
        self.assertEqual(wrong, [], "run python3 observability/generate.py")

    def test_no_name_is_there_twice(self):
        parts = generator().PARTS.values()
        alerts = [alert["name"] for part in parts for alert in part["alerts"]]
        self.assertEqual(len(alerts), len(set(alerts)))
        for part in parts:
            titles = [panel["title"] for panel in part["panels"]]
            self.assertEqual(len(titles), len(set(titles)))


if __name__ == "__main__":
    unittest.main()
