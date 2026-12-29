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
LEFT OUT a_container_runs: it needs roottest only_for_users ... 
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
one::breaks printed this, from itself in another namespace:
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
        self.assertIn("a_container_runs: it needs root\n", result.stdout)
        self.assertIn("over_ipv6: this kernel has no IPv6", result.stdout)
        self.assertIn("impl pending: 1", result.stdout)

    def test_only_what_is_named_may_be_left_out(self):
        may = ("--may-be-left-out", "over_ipv6")
        result = self.report(AS_USER, options=may)
        self.assertEqual(result.returncode, 1)
        self.assertIn("a_container_runs: it needs root\n", result.stdout)
        result = self.report(AS_USER, options=(*may, "--may-be-left-out", "a_container_runs"))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("2 left out", result.stdout)

    def test_the_job_names_what_may_be_left_out(self):
        workflow = (SCRIPT.parents[1] / ".github/workflows/tests.yml").read_text()
        of_others = next(line for line in workflow.replace("\\\n", " ").splitlines() if "test_report.py" in line and "others.log" in line)
        self.assertIn("--may-be-left-out", of_others)

    def test_a_failure_has_its_name_and_its_program(self):
        result = self.report(FAILED)
        self.assertEqual(result.returncode, 1)
        self.assertIn("5 passed, 1 failed", result.stdout)
        self.assertIn("cave_x: one::breaks", result.stdout)
        self.assertIn("cargo test -p cave-x --lib", result.stdout)

    def test_a_test_that_fails_because_it_is_left_out_is_counted_once(self):
        text = FAILED.replace("test one::breaks", "pod_network: one::breaks: left out: no tool\ntest one::breaks", 1)
        self.assertIn("5 passed, 1 failed, 0 left out", self.report(text).stdout)
        # Some name the test without its variant.
        text = text.replace("test one::breaks", "test one::breaks::ipv6")
        self.assertIn("5 passed, 1 failed, 0 left out", self.report(text).stdout)

    def test_a_result_that_another_line_has_cut_in_two_is_found(self):
        cut = "test a_container_runs ... LEFT OUT only_for_users: it needs an ordinary user\nok\n"
        text = AS_ROOT.replace("test a_container_runs ... ok\n", cut).replace("\nLEFT OUT", "\n", 1)
        result = self.report(AS_USER.replace("over_ipv6", "a_container_runs"), text, options=["--none-left-out"])
        self.assertEqual(result.returncode, 0, result.stdout)
        text = FAILED.replace("one::breaks ... FAILED", "one::breaks ... LEFT OUT x: no tool\nFAILED")
        self.assertIn("cave_x: one::breaks", self.report(text).stdout)

    def test_a_result_with_another_line_right_behind_it_is_found(self):
        behind = "test a_container_runs ... okLEFT OUT only_for_users: it needs an ordinary user\n\n"
        text = AS_ROOT.replace("test a_container_runs ... ok\n", behind).replace("\nLEFT OUT", "\n", 1)
        out = self.report(AS_USER, text, options=["--none-left-out"]).stdout
        self.assertNotIn("a_container_runs", out)
        behind = "test only_for_users ... okpod_network: over_ipv6: left out: this kernel has no IPv6\n"
        text = AS_ROOT.replace("test only_for_users ... ok\n", behind)
        self.assertIn("over_ipv6: this kernel has no IPv6", self.report(text).stdout)

    def test_with_the_option_every_test_has_to_run_in_one_of_the_logs(self):
        option = ["--none-left-out"]
        self.assertEqual(self.report(AS_USER, AS_ROOT, options=option).returncode, 0)
        result = self.report(AS_ROOT, options=option)
        self.assertEqual(result.returncode, 1)
        self.assertIn("only_for_users", result.stdout)

    def test_a_program_that_ends_without_a_result_is_a_failure(self):
        text = AS_USER + """
     Running tests/other.rs (target/debug/deps/other-0123456789abcdef)
running 2 tests
test one ... ok
error: test failed, to rerun pass `-p cave-x --test other`

Caused by:
  process didn't exit successfully: `other` (signal: 6, SIGABRT: process abort signal)
"""
        result = self.report(text)
        self.assertEqual(result.returncode, 1)
        self.assertIn("1 failed", result.stdout)
        self.assertIn("other: it ended without a result", result.stdout)
        # What did not compile has no program at all.
        text = AS_USER + "error: test failed, to rerun pass `-p cave-x --lib`\n"
        self.assertEqual(self.report(text).returncode, 1)

    def test_the_last_result_of_a_program_counts(self):
        shown = "test result: ok. 40 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\ntest inner ... FAILED\n"
        result = self.report(AS_ROOT.replace("test only_for_users", shown + "test only_for_users", 1))
        self.assertEqual(result.returncode, 0)
        self.assertIn("2 passed, 0 failed, 1 left out", result.stdout)

    def test_a_test_counts_once_over_all_logs(self):
        text = AS_ROOT.replace("LEFT OUT only_for_users: it needs an ordinary user\n", "")
        self.assertIn("3 passed, 0 failed, 0 left out, 1 ignored", self.report(text, text).stdout)

    def test_examples_of_the_documentation_are_tests(self):
        text = """
   Doc-tests cave_y
test crates/y/src/lib.rs - f (line 3) ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
"""
        result = self.report(text)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("1 passed", result.stdout)

    def test_a_test_may_say_the_beginning_of_its_name(self):
        user = AS_USER.replace("test a_container_runs ...", "test a_container_runs_to_its_end ...")
        root = AS_ROOT.replace("test a_container_runs ...", "test a_container_runs_to_its_end ...")
        root += "test over_ipv6 ... ok\n"
        result = self.report(user, root, options=["--none-left-out"])
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.report(user, user, options=["--none-left-out"]).returncode, 1)

    def test_a_log_without_a_test_is_a_failure(self):
        self.assertEqual(self.report("error: could not compile").returncode, 1)
        self.assertEqual(self.report(AS_USER, "").returncode, 1)


if __name__ == "__main__":
    unittest.main()
