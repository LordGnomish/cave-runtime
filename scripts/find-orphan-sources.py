#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""Finds Rust files that no program and no test compiles.

A file belongs to a crate when a target of `cargo metadata` begins there (a
library, a program, a test, an example, a build script), or when a file that
belongs to it names it: with `mod name;`, with `#[path = "…"]`, or with
`include!("…")`. Every other `.rs` file is in the repository and in nothing else:
its tests never run, and nobody sees when it stops being true.

Files below `fixtures/` are what a test reads, and do not count.

    scripts/find-orphan-sources.py            lists them; ends with 1 if any
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# Nobody has looked at these yet; they go like the others, by whoever works on
# their crates. Nothing is added here.
WAITING = {
    "crates/networking/cave-dns/src": "cache discovery forward manager message models plugin resolver types",
    "crates/security/cave-vault/src": "audit database kv models pki routes transit",
}

MOD = re.compile(
    r"""^[ \t]*(?P<attributes>(?:\#\[[^\n]*\][ \t]*\n?[ \t]*)*)
        (?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+(?:r\#)?(?P<name>\w+)[ \t]*(?P<end>[;{])""",
    re.M | re.X,
)
PATH = re.compile(r'path\s*=\s*"([^"]+)"')
INCLUDE = re.compile(r'include!\(\s*"([^"]+\.rs)"\s*\)')


def without_comments(text):
    """The text without comments, so that `// mod old;` names nothing."""
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return re.sub(r"(?m)^\s*//[^\n]*$", "", text)


def end_of_block(text, start):
    """Where the block that begins before `start` ends. Good enough for the
    `mod name {` of formatted code: the brace stands under its beginning."""
    depth = 1
    for at in range(start, len(text)):
        depth += {"{": 1, "}": -1}.get(text[at], 0)
        if depth == 0:
            return at
    return len(text)


def named_by(text, folder, file_folder):
    """The files that `text` names. `folder` is where its modules are."""
    text = without_comments(text)
    found, after = [], 0
    for match in MOD.finditer(text):
        if match.start() < after:
            continue
        name, path = match["name"], PATH.search(match["attributes"])
        if match["end"] == "{":
            after = end_of_block(text, match.end())
            inner = text[match.end() : after]
            found += named_by(inner, folder / name, folder / name)
        elif path:
            found.append(file_folder / path[1])
        else:
            found += [folder / f"{name}.rs", folder / name / "mod.rs"]
    return found + [file_folder / path for path in INCLUDE.findall(text)]


def modules_of(file, is_root):
    """The folder in which the modules that `file` names are."""
    if is_root or file.name == "mod.rs":
        return file.parent
    return file.parent / file.stem


def compiled(roots):
    """Every file that is reached from `roots`."""
    seen, waiting = set(), [(Path(root).resolve(), True) for root in roots]
    while waiting:
        file, is_root = waiting.pop()
        if file in seen or not file.is_file():
            continue
        seen.add(file)
        text = file.read_text(encoding="utf-8")
        for path in named_by(text, modules_of(file, is_root), file.parent):
            waiting.append((path.resolve(), False))
    return seen


def orphans(root):
    command = ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"]
    text = subprocess.run(command, cwd=root, check=True, capture_output=True).stdout
    packages = json.loads(text)["packages"]
    roots = [target["src_path"] for p in packages for target in p["targets"]]
    crates = {Path(p["manifest_path"]).parent for p in packages}
    there = {file.resolve() for crate in crates for file in crate.rglob("*.rs")}
    there = {file for file in there if "fixtures" not in file.relative_to(root).parts}
    return sorted(there - compiled(roots))


def waiting():
    return {ROOT / folder / f"{name}.rs" for folder, names in WAITING.items() for name in names.split()}


def main():
    found = [file for file in orphans(ROOT) if file not in waiting()]
    for file in found:
        print(file.relative_to(ROOT))
    if found:
        print(
            f"{len(found)} files are in no target: give each a `mod` line, or delete it.",
            file=sys.stderr,
        )
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
