#!/usr/bin/env python3
"""Writes the lists of the projects that the crates follow.

    python3 scripts/attribution.py            writes them
    python3 scripts/attribution.py --check    ends with 1 when one is not up to date

Which crate follows which project, and in which version, comes from the
`crates/*/*/parity.manifest.toml`; licence and copyright of a project from
packaging/upstreams.toml. It writes docs/upstream-attribution.md, and in NOTICE
and CREDITS.md the part between the two lines that name this script.

A file that is ported from another project, or made after a part of one, says so
in a line of its own near the top:

    // Ported in part from <project>, <licence>: <copyright>

A part of a project that has another licence is a project of its own there, with
the name of the part behind that of the project: cilium/cilium/bpf.

How a crate came to be is `method` in the [upstream] of its manifest, see METHODS.
"""
import re
import sys
import tomllib
from collections import defaultdict
from pathlib import Path
from typing import NamedTuple

from crate_dirs import crate_dirs

REPO = Path(__file__).resolve().parents[1]
PROJECTS = "packaging/upstreams.toml"
NOTICE = "NOTICE"
TABLE = "docs/upstream-attribution.md"
CREDITS = "CREDITS.md"

# This project: a crate that follows nobody names it as its upstream.
OWN = "LordGnomish/cave-runtime"
# A manifest has its main project in [upstream] and more of them in lists.
LISTS = ("upstreams", "secondary_upstreams")

BEGIN = "--- written by scripts/attribution.py, from here ---"
END = "--- to here ---"

METHODS = {
    "ported": "ported in part",  # Files below src/ say so.
    "reimplemented": "written anew",  # None says so; tests may be ported.
    "own": "our own",  # Neither the files nor the manifest name another project.
}
PORTED = re.compile(r"^// Ported in part from (\S+/\S+), (\S+): (.+)$", re.M)
# What a file says that is ported, in the words that are in use. It has to have
# the line above then. Ports of a network are written without these words.
SAYS_PORTED = re.compile(
    r"""^(?=\s*//).*(?:
        \b[Ll]ine[- ]port
      | \b[Pp]orted\ (?:verbatim\ |directly\ |line-by-line\ )?from\b
      | \b(?:[Ff]aithful|[Vv]isual|[Dd]eep(?:er)?|[Ll]ine-by-line|[Cc]urated|[Ff]ocused|[Uu]serspace|[Pp]arity)
        \W[\w\s*()-]{0,30}\bport\ of\ (?!the\ (?:whole|server)\b)
      | [Tt]ransliterat
      | (?<!-)(?<!the\ )\b[Dd]eep[-\ ]port(?:\)?[.:]|\ \()
      | [Vv]erbatim\ from\ upstream
      | \bported\ verbatim\b
      | \b(?:module|file|gitleaks)\ ports\ the\b
      | (?:^\s*///?!?|[.:;—(|])\s*Ports?\ (?:of\ |`)
      | —\ port\ (?:of|from)\b
      | NOTICE:.*(?:adapted\ from|upstream\ is)
      | (?<=^//)\ (?:Source|Upstream):\ (?!META\b|ZapParser\b|cave-|.*\b(?:spec|standard)\b)[A-Za-z]
    )""",
    re.X | re.M,
)
# The same said with a verb: "Ports OnCall's Slack bot", "we port the shape". Such
# a sentence goes over several lines, so whole paragraphs are looked at.
PORTS = re.compile(
    r"""(?:^|[.:]\ )Ports\ (?!of\b|that\b)\S
      | \b(?:[Ww]e|[Tt]hese(?:\ \w+)?|[Ss]everal)\ port\ \S
      | \b[Tt]his\ (?:module|implementation)\ ports\ \S
      | \bthat\ ports?\ upstream\b
      | \b[Tt]his\ port\ (?:covers|focuses|mirrors|models)\b
      | \b[Ss]cope\ (?:of|for)\ this\ port\b
      | \b[Pp]orted\ (?:faithfully|field-by-field|here\ as)\b
      | ,\ ported\.
      | \bport\ of\ the\ [A-Z]""",
    re.X | re.M,
)
# "Source: <project>@<version> <file>" is the same without a verb.
SOURCE = re.compile(r"^\s*//[/!]?\s*Source(?: upstream)?:.*", re.M)
# These words are there and nothing is ported.
NOT_PORTED = {
    "crates/compute/cave-controller-manager/src/types.rs",  # What a citation is.
    "crates/networking/cave-net/src/cilium/types.rs",  # The same.
    "crates/ops/cave-runtime-tracker/src/registry.rs",  # What a pin is.
    "crates/security/cave-sandbox/tests/parity_self_audit.rs",  # Looks for the line of others.
    "crates/security/cave-bench/src/plugin_marketplace.rs",  # Made in another way.
}


class Crate(NamedTuple):
    projects: list  # (project, version)
    method: str
    ported: list  # (file, [project])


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


def copyright_of(project, projects):
    return projects[project].get("copyright", f"Copyright the authors of {project}")


def whole(project):
    """The project that a part with another licence belongs to."""
    return "/".join(project.split("/")[:2])


def paragraphs(text):
    """What the comments of a file say, each paragraph in one line."""
    said = [m[1].strip() if (m := re.match(r"\s*//[/!]?(.*)", line)) else "" for line in text.splitlines()]
    return re.sub(r"(?<=.)\n(?=.)", " ", "\n".join(said))


def sources(text, projects):
    """The projects that a file names as its source."""
    named = " ".join(SOURCE.findall(text))
    return {p for p in projects if re.search(rf"(?<![\w/.-]){re.escape(p)}(?![\w/-])", named)}


def ported_files(folder, root, projects, wrong):
    """[(file, [project])] of a crate, for the files that have the line"""
    found = []
    for path in sorted(folder.rglob("*.rs")):
        name = path.relative_to(root).as_posix()
        if "/target/" in name:
            continue
        text = path.read_text("utf-8")
        lines = PORTED.findall(text)
        for project, licence, copyright in lines:
            if project not in projects:
                wrong.append(f"{name}: {project} is not in {PROJECTS}")
            elif (licence, copyright) != (projects[project]["license"], copyright_of(project, projects)):
                wrong.append(f"{name}: {project} has another licence or copyright in {PROJECTS}")
        if lines:
            found.append((name, [project for project, _, _ in lines]))
        elif name not in NOT_PORTED and (SAYS_PORTED.search(text) or PORTS.search(paragraphs(text))):
            wrong.append(f"{name}: says that it is ported and has no line `// Ported in part from ...`")
        for project in sorted(sources(text, projects) - {whole(project) for project, _, _ in lines}):
            wrong.append(f"{name}: names {project} as its source and has no line `// Ported in part from ...` for it")
    return found


def read(root):
    """({crate: Crate}, {project: {license, copyright}})"""
    projects = tomllib.loads((root / PROJECTS).read_text("utf-8"))
    crates, wrong = {}, []
    for folder in crate_dirs(root):
        path = folder / "parity.manifest.toml"
        if not path.is_file():
            continue
        manifest = tomllib.loads(path.read_text("utf-8"))
        found = []
        for project, version, licence in upstreams(manifest):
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
            found.append((project, version))
        ported = ported_files(folder, root, projects, wrong)
        method = manifest.get("upstream", {}).get("method", "own" if not found else None)
        crates[folder.name] = Crate(found, method, ported)
        wrong += [f"{folder.name}: {what}" for what in wrong_method(crates[folder.name])]
    named = {project for crate in crates.values() for project, _ in crate.projects}
    named |= {project for crate in crates.values() for _, of in crate.ported for project in of}
    wrong += [f"{PROJECTS}: nothing names {project}" for project in projects if project not in named]
    if wrong:
        raise Wrong("\n".join(wrong))
    return crates, projects


def wrong_method(crate):
    in_src = [name for name, _ in crate.ported if name.split("/")[3] == "src"]
    if crate.method not in METHODS:
        yield f"[upstream] needs a method, one of {', '.join(METHODS)}"
    elif (crate.method == "ported") != bool(in_src):
        yield f"the method is {crate.method}, and {len(in_src)} files below src/ say that they are ported"
    elif crate.method != "ported" and (crate.method == "own") != (not crate.projects):
        yield f"the method is {crate.method}, and the manifest names {len(crate.projects)} projects"


def notice(crates, projects):
    """The projects by licence, with their versions and the crates."""
    used = defaultdict(lambda: defaultdict(list))
    files = defaultdict(list)
    for name, crate in crates.items():
        for project, version in crate.projects:
            used[project][version].append(name)
        for file, of in crate.ported:
            for project in of:
                files[project].append(file)
    by_licence = defaultdict(list)
    for project in sorted(used.keys() | files.keys(), key=str.lower):
        by_licence[projects[project]["license"]].append(project)
    lines = [f"Projects: {len({whole(project) for project in used.keys() | files.keys()})}"]
    for licence in sorted(by_licence):
        lines += ["", f"{licence}:"]
        for project in by_licence[licence]:
            lines.append(f"  - {project}")
            if "copyright" in projects[project] or files[project]:
                lines.append(f"      {copyright_of(project, projects)}")
            for version, names in sorted(used.get(project, {}).items()):
                lines.append(f"      {version}: {', '.join(names)}")
            if files[project]:
                lines.append(f"      files that say they are ported: {len(files[project])}")
    return "\n".join(lines)


def table(crates, projects):
    rows = [
        f"| `{crate}` | [{project}](https://github.com/{project}) | {version} | {projects[project]['license']} |"
        for crate, found in sorted(crates.items())
        for project, version in found.projects
    ]
    own = [f"`{crate}`" for crate, found in sorted(crates.items()) if not found.projects]
    named = {project for found in crates.values() for project, _ in found.projects}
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


def credits(crates, projects):
    """Each crate with its projects, how it was made, and its ported files."""
    rows = []
    for name, crate in sorted(crates.items()):
        if crate.method == "own":
            continue
        tests = sum(file.split("/")[3] == "tests" for file, _ in crate.ported)
        names = [project for project, _ in crate.projects]
        names += sorted({project for _, of in crate.ported for project in of} - set(names))
        rows.append(f"| {name} | {', '.join(names)} | {METHODS[crate.method]}"
                    f" | {len(crate.ported) - tests} | {tests} |")
    own = sorted(name for name, crate in crates.items() if crate.method == "own")
    return "\n".join([
        "| Crate | Projects | Method | Ported files | of tests |",
        "|---|---|---|---|---|",
        *rows,
        "",
        f"Our own, after no other project: {', '.join(own)}.",
    ])


def between(root, name, text, begin=BEGIN, end=END):
    """The file with the text between its two lines."""
    parts = re.split(f"^{re.escape(begin)}$|^{re.escape(end)}$", (root / name).read_text("utf-8"), flags=re.M)
    if len(parts) != 3:
        raise Wrong(f"{name} has not the two lines between which the list is")
    return f"{parts[0]}{begin}\n\n{text}\n\n{end}{parts[2]}"


def written(root):
    """{file: its text as it has to be}"""
    crates, projects = read(root)
    return {
        NOTICE: between(root, NOTICE, notice(crates, projects)),
        CREDITS: between(root, CREDITS, credits(crates, projects), f"<!-- {BEGIN[4:-4]} -->", f"<!-- {END[4:-4]} -->"),
        TABLE: table(crates, projects),
    }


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
