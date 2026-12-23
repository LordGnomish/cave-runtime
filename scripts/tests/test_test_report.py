"""scripts/test_report.py says what the tests of a run did.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "test_report.py"

AS_USER = """
     Running tests/containers.rs (target/debug/deps/containers-0123456789abcdef)

running 3 tests
LEFT OUT a_container_runs: it needs root
pod_network: over_ipv6: left out: this kernel has no IPv6
test over_ipv6 ... ok
test a_container_runs ... ok
test only_for_users ... ok
test later ... ignored, impl pending

test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s
"""
AS_ROOT = """
     Running tests/containers.rs (target/debug/deps/containers-0123456789abcdef)
LEFT OUT only_for_users: it needs an ordinary user
test only_for_users ... ok
test a_container_runs ... ok
test over_ipv6 ... ok
test later ... ignored, impl pending
test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s
"""
FAILED = """
     Running unittests src/lib.rs (target/debug/deps/cave_x-0123456789abcdef)
test one::breaks ... FAILED
test result: FAILED. 4 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
error: test failed, to rerun pass `-p cave-x --lib`
   Doc-tests cave_y
test crates/y/src/lib.rs - f (line 3) ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
"""


class Report(unittest.TestCase):
    def report(self, *logs, options=()):
        with tempfile.TemporaryDirectory() as folder:
            paths = []
            for number, text in enumerate(logs):
                paths.append(Path(folder) / f"{number}.log")
                paths[-1].write_text(text)
            command = [sys.executable, SCRIPT, *options, *paths]
            return subprocess.run(command, capture_output=True, text=True)

    def test_it_counts_and_gives_the_reasons(self):
        result = self.report(AS_USER)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 passed, 0 failed, 2 left out, 1 ignored", result.stdout)
        self.assertIn("a_container_runs: it needs root", result.stdout)
        self.assertIn("over_ipv6: this kernel has no IPv6", result.stdout)
        self.assertIn("impl pending: 1", result.stdout)

    def test_a_failure_has_its_name_and_its_program(self):
        result = self.report(FAILED)
        self.assertEqual(result.returncode, 1)
        self.assertIn("5 passed, 1 failed", result.stdout)
        self.assertIn("cave_x: one::breaks", result.stdout)
        self.assertIn("cargo test -p cave-x --lib", result.stdout)

    def test_with_the_option_every_test_has_to_run_in_one_of_the_logs(self):
        option = ["--none-left-out"]
        self.assertEqual(self.report(AS_USER, AS_ROOT, options=option).returncode, 0)
        result = self.report(AS_ROOT, options=option)
        self.assertEqual(result.returncode, 1)
        self.assertIn("only_for_users", result.stdout)

    def test_a_log_without_a_test_is_a_failure(self):
        self.assertEqual(self.report("error: could not compile").returncode, 1)
        self.assertEqual(self.report(AS_USER, "").returncode, 1)


if __name__ == "__main__":
    unittest.main()
