#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""One issue lists the addresses of others that do not answer (docs.yml, once a week).

    scripts/outside_links.py REPORT ENDED

ENDED is what lychee ended with. 0: all of them answer. 2: some do not. With anything
else, or with nothing, it has not looked at all of them. Then no issue changes and this
ends with 1. Needs `gh` and GITHUB_REPOSITORY.
"""
import json
import os
import subprocess
import sys

TITLE = "Addresses of others that do not answer"


def decide(ended, issues):
    """What becomes of which issue: its number, or "new", and the state that it gets. The first
    one stays, and others of the same name are closed. `issues` are all that a workflow has
    ever written here, open and closed."""
    if ended not in ("0", "2"):
        raise SystemExit(f"not all addresses were looked at: lychee ended with {ended or 'nothing'}")
    ours = sorted((one["number"], one["state"]) for one in issues if one["title"] == TITLE)
    stays = [(ours[0][0] if ours else "new", "open")] if ended == "2" else []
    return stays + [(number, "closed") for number, state in ours[len(stays):] if state == "open"]


def main(report, ended, run=subprocess.run):
    issues = f"repos/{os.environ['GITHUB_REPOSITORY']}/issues"
    every = ["gh", "api", "--paginate", f"{issues}?state=all&creator=github-actions%5Bbot%5D&per_page=100"]
    found = run([*every, "--jq", ".[] | {number, title, state}"], check=True, capture_output=True, text=True).stdout
    for number, state in decide(ended, [json.loads(line) for line in found.splitlines()]):
        there = ["-X", "PATCH", f"{issues}/{number}", "-f", f"state={state}"]
        where = [issues, "-f", f"title={TITLE}"] if number == "new" else there
        run(["gh", "api", "--silent", *where, "-F", f"body=@{report}"], check=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
