#!/usr/bin/env python3
"""test_report.py — what the tests of a run did, from the output of `cargo test`.

Usage: scripts/test_report.py [--none-left-out] <log>...

It prints Markdown: how many tests passed, failed, were left out and were
ignored, the names of the first two and the reasons of the others. A test that
the computer has not what it needs for says `LEFT OUT <name>: <reason>` (that of
cave-net `pod_network: <name>: left out: <reason>`) and passes; it is counted as
left out and not as passed. Some say it on their standard output, which `cargo
test` shows with `-- --show-output` only.

With --none-left-out every test has to run in one of the logs: some need root,
and some an ordinary user.

Exit 0 = nothing failed, 1 = something did, or a log has no test in it.
"""
import argparse
import re
import sys
from collections import Counter
from pathlib import Path


def read(path):
    """The results of a log, the tests that are left out in it, and the commands
    that run again what has failed."""
    results, left_out, again, program = [], {}, [], "?"
    counted = 0
    # The harness writes `test <name> ... ` first and the result later, and what a
    # test writes itself may come between the two.
    waiting = None
    for line in path.read_text(errors="replace").splitlines():
        if waiting and re.match(r"(ok|FAILED|ignored(, .*)?)$", line):
            line = f"test {waiting} ... {line}"
        if found := re.search(r"test (\S+) \.\.\. (?!(ok|FAILED|ignored(, .*)?)$)", line):
            waiting = found[1]
        if found := re.match(r"\s+Running .*\(.*/(.+?)-[0-9a-f]{16}\)", line):
            program = found[1]
        elif found := re.match(r"\s+Doc-tests (\S+)", line):
            program = f"{found[1]} (documentation)"
        elif found := re.search(r"LEFT OUT (\S+): (.*)|^pod_network: (.+): left out: (.*)", line):
            # The harness may write to the same line.
            reason = re.sub(r"test \S+ \.\.\. $", "", found[2] or found[4])
            left_out[(program, found[1] or found[3])] = reason
        elif found := re.match(r"test (.+) \.\.\. (FAILED|ignored)(?:, (.*))?$", line):
            results.append((program, found[1], found[2], found[3]))
        elif found := re.match(r"test (\S+) \.\.\. ok$", line):
            results.append((program, found[1], "ok", None))
        elif found := re.match(r"test result: \w+\. (\d+) passed; (\d+) failed", line):
            counted += int(found[1])
        elif found := re.match(r"error: .*test failed, to rerun pass `(.*)`", line):
            again.append(f"`cargo test {found[1]}`")
    return results, left_out, again, counted


def main():
    parser = argparse.ArgumentParser(description="What the tests of a run did.")
    parser.add_argument("--none-left-out", action="store_true")
    parser.add_argument("logs", nargs="+", type=Path)
    options = parser.parse_args()

    failed, again, ignored, skipped, ran = [], [], Counter(), {}, set()
    passed, empty = 0, []
    for log in options.logs:
        results, left_out, commands, counted = read(log)
        again += commands
        broken = {(program, name) for program, name, result, _ in results if result == "FAILED"}
        for program, name in list(left_out):
            if any(p == program and (n == name or n.startswith(f"{name}::")) for p, n in broken):
                del left_out[(program, name)]
        passed += counted - len(left_out)
        skipped.update(left_out)
        if not results:
            empty.append(log)
        for program, name, result, reason in results:
            if result == "FAILED":
                failed.append(f"{program}: {name}")
            elif result == "ignored":
                ignored[reason or "no reason given"] += 1
            elif (program, name) not in left_out:
                ran.add((program, name))
    failed = sorted(set(failed))
    if options.none_left_out:
        skipped = {key: reason for key, reason in skipped.items() if key not in ran}

    print(f"**{passed} passed, {len(failed)} failed, {len(skipped)} left out, {sum(ignored.values())} ignored**\n")
    for title, lines in (
        ("Failed", failed),
        ("Again", again),
        ("Left out", [f"{program}: {name}: {reason}" for (program, name), reason in skipped.items()]),
        ("Ignored", [f"{reason}: {number}" for reason, number in ignored.most_common()]),
        ("Without a test", [str(log) for log in empty]),
    ):
        if lines:
            print(f"{title}:\n\n" + "\n".join(f"- {line}" for line in sorted(lines)) + "\n")
    return 1 if failed or empty or (options.none_left_out and skipped) else 0


if __name__ == "__main__":
    sys.exit(main())
