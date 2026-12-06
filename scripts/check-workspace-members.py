#!/usr/bin/env python3
"""check-workspace-members.py — `[workspace] members` in the root Cargo.toml
must be resolvable by Dependabot and must cover every crate.

Why: Dependabot's cargo updater does not expand a member pattern whose glob
spans more than one directory level. With `members = ["crates/*/*"]` it
fetched no member manifest at all, cargo then read the pattern literally, and
every cargo job (weekly version updates and security updates alike) ended
with

    dependency_file_not_resolvable: failed to load manifest for workspace
    member `dependabot_tmp_dir/crates/*/*` ... failed to read
    `dependabot_tmp_dir/crates/*/*/Cargo.toml`

(observed in the Dependabot runs of 2026-12-06). A pattern with one `*` as
its last path segment, such as `crates/security/*`, is the common form that
Dependabot resolves.

Rules checked:
  1. every member entry is a plain path or ends in exactly one `*` segment
     (`<dir>/*`); no other glob character anywhere;
  2. every `crates/<area>/<crate>/Cargo.toml` in the tree is matched by a
     member entry, so a new area directory cannot silently stay outside the
     workspace;
  3. every member entry matches at least one crate directory.

Used by:
  - .github/workflows/ci.yml (job `workspace-members`)

Exits 0 if all rules hold, 1 otherwise (problems are listed on stderr).
"""

from __future__ import annotations

import glob
import sys
import tomllib
from pathlib import Path

GLOB_CHARS = set("*?[]{}")


def entry_problem(entry: str) -> str | None:
    """Return why Dependabot cannot resolve `entry`, or None if it can."""
    segments = entry.split("/")
    head, last = segments[:-1], segments[-1]
    if any(GLOB_CHARS & set(segment) for segment in head):
        return "a glob before the last path segment spans directory levels"
    if last != "*" and GLOB_CHARS & set(last):
        return "the last segment must be a plain name or exactly `*`"
    return None


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    with open(root / "Cargo.toml", "rb") as handle:
        manifest = tomllib.load(handle)
    members = manifest.get("workspace", {}).get("members", [])

    problems: list[str] = []
    if not members:
        problems.append("`[workspace] members` is missing or empty")

    covered: set[str] = set()
    for entry in members:
        why = entry_problem(entry)
        if why is not None:
            problems.append(f"member `{entry}`: {why}")
            continue
        matched = {
            Path(path).relative_to(root).as_posix()
            for path in glob.glob(str(root / entry))
            if (Path(path) / "Cargo.toml").is_file()
        }
        if not matched:
            problems.append(f"member `{entry}`: matches no crate directory")
        covered |= matched

    crates = {
        manifest_path.parent.relative_to(root).as_posix()
        for manifest_path in root.glob("crates/*/*/Cargo.toml")
    }
    # Coverage is only meaningful once every entry is in a resolvable form.
    if not problems:
        for missing in sorted(crates - covered):
            problems.append(
                f"crate `{missing}` is not matched by any member entry"
            )

    if problems:
        print(
            f"❌ `[workspace] members` has {len(problems)} problem(s):",
            file=sys.stderr,
        )
        for problem in problems:
            print(f"  - {problem}", file=sys.stderr)
        print(file=sys.stderr)
        print(
            "Use one `crates/<area>/*` entry per area directory "
            "(see the comment above `members` in Cargo.toml).",
            file=sys.stderr,
        )
        return 1

    print(
        f"✅ {len(members)} member entries cover all {len(crates)} crates "
        "and are resolvable by Dependabot."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
