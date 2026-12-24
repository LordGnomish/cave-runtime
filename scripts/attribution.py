#!/usr/bin/env python3
"""Writes the lists of the projects that the crates follow.

    python3 scripts/attribution.py            writes them
    python3 scripts/attribution.py --check    ends with 1 when one is not up to date

Which crate follows which project, and in which version, comes from the
`crates/*/*/parity.manifest.toml`; licence and copyright of a project from
packaging/upstreams.toml. It writes docs/upstream-attribution.md, and in NOTICE
the part between the two lines that name this script.
"""
import re
import sys
import tomllib
from collections import defaultdict
from pathlib import Path

from crate_dirs import crate_dirs

REPO = Path(__file__).resolve().parents[1]
PROJECTS = "packaging/upstreams.toml"
NOTICE = "NOTICE"
TABLE = "docs/upstream-attribution.md"

# This project: a crate that follows nobody names it as its upstream.
OWN = "LordGnomish/cave-runtime"
# A manifest has its main project in [upstream] and more of them in lists.
LISTS = ("upstreams", "secondary_upstreams")

BEGIN = "--- written by scripts/attribution.py, from here ---"
END = "--- to here ---"


class Wrong(Exception):
    """What the files say does not go together."""


def upstreams(manifest):
    """(project, version, licence or None) for each project of a manifest."""
    first = manifest.get("upstream", {})
    entries = [first] if isinstance(first, dict) else []
    for name in LISTS:
        entries += manifest.get(name, [])
    # More projects in tables of their own: [upstream_trivy].
    entries += [v for k, v in manifest.items() if k.startswith("upstream_") and isinstance(v, dict)]
    # The project that went before the main one: cave-cache followed Redis.
    if "legacy_upstream" in first:
        org, repo = first["legacy_upstream"].split("/")
        entries.append({"org": org, "repo": repo, "version": first.get("legacy_source_sha")})
    found = {}
    for entry in entries:
        if not entry.get("org") or not entry.get("repo"):
            continue
        project = f"{entry['org']}/{entry['repo']}"
        if project != OWN:
            _, version, licence = found.get(project, (project, None, None))
            found[project] = (project, version or entry.get("version"), licence or entry.get("license"))
    return list(found.values())


def same_licence(known, said):
    """A manifest may leave out whether later versions are allowed."""
    return known == said or known in (f"{said}-only", f"{said}-or-later")


def read(root):
    """({crate: [(project, version)]}, {project: {license, copyright}})"""
    projects = tomllib.loads((root / PROJECTS).read_text("utf-8"))
    crates, wrong = {}, []
    for folder in crate_dirs(root):
        path = folder / "parity.manifest.toml"
        if not path.is_file():
            continue
        crates[folder.name] = []
        for project, version, licence in upstreams(tomllib.loads(path.read_text("utf-8"))):
            if project not in projects:
                wrong.append(f"{folder.name}: {project} is not in {PROJECTS}")
                continue
            if licence and not same_licence(projects[project]["license"], licence):
                wrong.append(
                    f"{folder.name}: {project} is under {licence} in the manifest"
                    f" and under {projects[project]['license']} in {PROJECTS}"
                )
            if not version:
                wrong.append(f"{folder.name}: {project} has no version")
            crates[folder.name].append((project, version))
    named = {project for found in crates.values() for project, _ in found}
    wrong += [f"{PROJECTS}: no manifest names {project}" for project in projects if project not in named]
    if wrong:
        raise Wrong("\n".join(wrong))
    return crates, projects


def notice(crates, projects):
    """The projects by licence, with their versions and the crates."""
    used = defaultdict(lambda: defaultdict(list))
    for crate, found in crates.items():
        for project, version in found:
            used[project][version].append(crate)
    by_licence = defaultdict(list)
    for project in sorted(used, key=str.lower):
        by_licence[projects[project]["license"]].append(project)
    lines = [f"Projects: {len(used)}"]
    for licence in sorted(by_licence):
        lines += ["", f"{licence}:"]
        for project in by_licence[licence]:
            lines.append(f"  - {project}")
            if "copyright" in projects[project]:
                lines.append(f"      {projects[project]['copyright']}")
            for version, names in sorted(used[project].items()):
                lines.append(f"      {version}: {', '.join(names)}")
    return "\n".join(lines)


def table(crates, projects):
    rows = [
        f"| `{crate}` | [{project}](https://github.com/{project}) | {version} | {projects[project]['license']} |"
        for crate, found in sorted(crates.items())
        for project, version in found
    ]
    own = [f"`{crate}`" for crate, found in sorted(crates.items()) if not found]
    named = {project for found in crates.values() for project, _ in found}
    return "\n".join([
        "# The projects that the crates follow",
        "",
        "Which project a crate follows, and in which version. Written by",
        "`scripts/attribution.py` from the `parity.manifest.toml` of the crates and",
        "`packaging/upstreams.toml`; a change here is lost. [NOTICE](../NOTICE) has the",
        "projects by licence and names the files that are not ours.",
        "",
        "| Crate | Project | Version | Licence |",
        "|---|---|---|---|",
        *rows,
        "",
        f"{len(named)} projects, {len(crates) - len(own)} crates. These {len(own)} crates name no other project:",
        ", ".join(own) + ".",
        "",
    ])


def written(root):
    """{file: its text as it has to be}"""
    crates, projects = read(root)
    text = (root / NOTICE).read_text("utf-8")
    parts = re.split(f"^{re.escape(BEGIN)}$|^{re.escape(END)}$", text, flags=re.M)
    if len(parts) != 3:
        raise Wrong(f"{NOTICE} has not the two lines between which the list is")
    parts[1] = f"{BEGIN}\n\n{notice(crates, projects)}\n\n{END}"
    return {NOTICE: "".join(parts), TABLE: table(crates, projects)}


def main(root=REPO, arguments=()):
    try:
        files = written(root)
    except Wrong as error:
        print(error, file=sys.stderr)
        return 1
    old = [name for name, text in files.items()
           if not (root / name).is_file() or (root / name).read_text("utf-8") != text]
    if "--check" in arguments:
        for name in old:
            print(f"{name} is not up to date: run python3 scripts/attribution.py", file=sys.stderr)
        return 1 if old else 0
    for name in old:
        (root / name).write_text(files[name], "utf-8")
        print(f"wrote {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main(arguments=sys.argv[1:]))
