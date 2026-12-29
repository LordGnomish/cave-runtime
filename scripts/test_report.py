#!/usr/bin/env python3
"""test_report.py — what the tests of a run did, from the output of `cargo test`.

Usage: scripts/test_report.py [--none-left-out] [--may-be-left-out <test>]... <log>...

It prints Markdown: how many tests passed, failed, were left out and were
ignored, the names of those that failed or were left out, and the reasons of the
last two. A test that the computer has not what it needs for says `LEFT OUT
<name>: <reason>` (that of cave-net `pod_network: <name>: left out: <reason>`)
and passes; it is counted as left out and not as passed. Some say it on their
standard output, which `cargo test` shows with `-- --show-output` only.

The numbers are those of the last `test result` line of each program. A program
that is in several logs, as root and as an ordinary user for example, is counted
once. With --none-left-out every test has to run in one of the logs, and with
--may-be-left-out every test but those that are named.

Exit 0 = nothing failed, 1 = something did, a program ended without a result, or
a log has no program in it, or a test was left out that has to run.
"""
import argparse
import re
import sys
from collections import Counter
from pathlib import Path

RESULT = re.compile(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
STATUS = r"(ok|FAILED|ignored(?:, .*)?)"
LEFT_OUT = r"LEFT OUT (\S+): (.*)|pod_network: (.+): left out: (.*)"


def is_test(name, test):
    """Some tests name themselves without their variant, `<name>::ipv6`, or only
    by the beginning of their name."""
    return test == name or test.startswith((f"{name}::", f"{name}_"))


class Program:
    """What one run of a program of tests has written."""

    def __init__(self, name):
        self.name = name
        self.counts = None  # passed, failed, ignored
        self.tests = {}  # name: "ok", "FAILED" or "ignored, <reason>"
        self.left_out = {}  # name: reason

    def left_out_and_passed(self):
        broken = [name for name, status in self.tests.items() if status == "FAILED"]
        return {
            name: reason
            for name, reason in self.left_out.items()
            if not any(is_test(name, other) for other in broken)
        }


def read(path):
    """The programs of a log by their key, and the commands that run again what
    has failed."""
    programs, again = {}, []
    program = waiting = None
    # Two tests write at the same time: what one says may stand right behind the
    # result of another, in the same line.
    text = re.sub(rf"(?<=.)(?={LEFT_OUT})", "\n", path.read_text(errors="replace"))
    for line in text.splitlines():
        if found := re.match(r"\s+Running .*\((?:.*/)?((.+?)-[0-9a-f]{16})\)$", line):
            program, waiting = programs.setdefault(found[1], Program(found[2])), None
        elif found := re.match(r"\s+Doc-tests (\S+)$", line):
            name = f"{found[1]} (documentation)"
            program, waiting = programs.setdefault(name, Program(name)), None
        elif found := re.match(r"error: .*test failed, to rerun pass `(.*)`", line):
            again.append(f"`cargo test {found[1]}`")
        if program is None:
            continue

        if found := RESULT.match(line):
            program.counts = tuple(map(int, found.groups()))
        # The harness writes `test <name> ... ` first and the result later, and
        # what a test writes itself may come between the two.
        if waiting and re.fullmatch(STATUS, line):
            line = f"test {waiting} ... {line}"
        if found := re.match(rf"test (.+) \.\.\. {STATUS}$", line):
            program.tests[found[1]] = found[2]
            waiting = None
        elif found := re.search(r"test (\S+) \.\.\. ", line):
            waiting = found[1]
        if found := re.match(LEFT_OUT, line):
            reason = re.sub(r"test \S+ \.\.\. $", "", found[2] or found[4])
            program.left_out[found[1] or found[3]] = reason
    return programs, again


def main():
    parser = argparse.ArgumentParser(description="What the tests of a run did.")
    parser.add_argument("--none-left-out", action="store_true")
    parser.add_argument("--may-be-left-out", action="append", default=[], metavar="TEST")
    parser.add_argument("logs", nargs="+", type=Path)
    options = parser.parse_args()

    runs, again, empty = {}, [], []
    for log in options.logs:
        programs, commands = read(log)
        again += commands
        if not programs:
            empty.append(str(log))
        for key, program in programs.items():
            runs.setdefault(key, []).append(program)

    passed = failures = ignored = 0
    failed, left_out, reasons = [], [], Counter()
    missed = False
    for of_program in runs.values():
        name = of_program[0].name
        if any(run.counts is None for run in of_program):
            failures += 1
            failed.append(f"{name}: it ended without a result")
        finished = [run for run in of_program if run.counts]
        if not finished:
            continue

        broken = {test for run in finished if run.counts[1] for test, s in run.tests.items() if s == "FAILED"}
        number = max(run.counts[1] for run in finished)
        if len(finished) > 1:
            number = max(number, len(broken))
        failures += number
        failed += [f"{name}: {test}" for test in broken] or [f"{name}: a test without a name"] * bool(number)

        # Left out in one run counts only if no other run has done it.
        out = {}
        for run in finished:
            out.update(run.left_out_and_passed())
        for run in finished:
            done = [test for test, status in run.tests.items() if status == "ok"]
            for left in [left for left in out if left not in run.left_out]:
                if any(is_test(left, test) for test in done):
                    del out[left]
        missed |= any(test not in options.may_be_left_out for test in out)
        left_out += [f"{name}: {test}: {reason}" for test, reason in out.items()]

        passed += max(sum(run.counts[:2]) for run in finished) - number - len(out)
        ignored += max(run.counts[2] for run in finished)
        said = {test: s for run in finished for test, s in run.tests.items() if s.startswith("ignored")}
        reasons.update(s.partition(", ")[2] or "no reason given" for s in said.values())

    print(f"**{passed} passed, {failures} failed, {len(left_out)} left out, {ignored} ignored**\n")
    for title, lines in (
        ("Failed", failed),
        ("Again", dict.fromkeys(again)),
        ("Left out", left_out),
        ("Ignored", [f"{reason}: {number}" for reason, number in reasons.items()]),
        ("Without a test", empty),
    ):
        if lines:
            print(f"{title}:\n\n" + "\n".join(f"- {line}" for line in sorted(lines)) + "\n")
    if missed and (options.none_left_out or options.may_be_left_out):
        return 1
    return 1 if failures or again or empty else 0


if __name__ == "__main__":
    sys.exit(main())
