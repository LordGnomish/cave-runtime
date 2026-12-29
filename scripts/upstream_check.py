#!/usr/bin/env python3
"""upstream_check.py — what the manifests say of their upstreams, asked there.

Usage: scripts/upstream_check.py pins  [--since <ref>] [--changed] [--json <file>]
       scripts/upstream_check.py tests [--since <ref>] [--changed] [--json <file>]

`pins`: every upstream in a crates/*/*/parity.manifest.toml has a `version` that is
a tag of its repository, and a `source_sha` that is the commit of this tag. A tag
that is written in another way than the version stands beside it as `tag`. Go names
a commit without a tag `v0.0.0-<time>-<commit>`; that is asked for too.

`tests`: every test of an upstream that a manifest names, in `[[tests]]` and in
`[[upstream_test]]`, is a test in the sources of that version. The names may be
`TestPut`, `TestPut/a_case`, `Class::name`, `Class#name`, or have the path of the file in
front, `server/kv_test.go::TestPut`. A name of a file or of a class of tests is
found as well. The sources are read as they come and not kept, and only after the
licence at that version was looked at: see `may_be_opened`.

--since <ref>  What was as wrong in the manifest of <ref> is listed and does not
               count. Without it everything counts.
--changed      Ask only for the manifests that are not those of <ref>.

It ends with 1 when something is wrong, with 2 when something could not be asked,
and with 0 otherwise. GITHUB_TOKEN is used for the API when it is there.
"""
from __future__ import annotations

import argparse
import base64
import http.client
import json
import os
import re
import subprocess
import sys
import tarfile
import time
import tomllib
import urllib.error
import urllib.request
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[1]
API = os.environ.get("GITHUB_API_URL", "https://api.github.com")
GIT = os.environ.get("UPSTREAM_GIT", "https://github.com")
ARCHIVES = os.environ.get("UPSTREAM_ARCHIVES", "https://codeload.github.com")
OWN = "lordgnomish/cave-runtime"
# The seconds between two tries; after the last one there is no answer.
WAITS = [*(float(n) for n in os.environ.get("UPSTREAM_WAITS", "2 10 40").split()), None]
SECONDS = float(os.environ.get("UPSTREAM_SECONDS", "60"))  # how long one answer may take

# Free licences by their SPDX names. The sources of a project under another one,
# such as BUSL, SSPL or that of a company, are not opened.
FREE = re.compile(r"(Apache-2\.0|MIT|MIT-0|ISC|0BSD|BSD-[23]-Clause|MPL-2\.0|PostgreSQL|(A|L)?GPL-[23]\.[01](-only|-or-later)?)")
# GitHub says NOASSERTION when a text has more than one licence in it.
FREE_TEXT = re.compile(
    r"Apache License|Permission is hereby granted, free of charge|Mozilla Public License"
    r"|GNU (AFFERO |LESSER )?GENERAL PUBLIC LICENSE|Redistribution and use in source and binary forms|PostgreSQL License"
    r"|Permission to use, copy, modify,?\s+and(/or)?\s+distribute this software",
    re.I,
)
OTHER_TEXT = re.compile(r"Business Source|Server Side Public|Elastic License|Functional Source|Commons Clause|Sustainable Use", re.I)
# The parts of a free project that have a licence of a company.
CLOSED_FOLDERS = {"ee", "enterprise"}


class NotAsked(Exception):
    """There was no answer."""


# ── What the manifests say ────────────────────────────────────────────────────


@dataclass(frozen=True)
class Pin:
    repo: str
    version: str
    sha: str | None
    tag: str | None = None


def pins_of(manifest):
    """Every upstream of a manifest, but for our own project."""
    tables = [manifest["upstream"]] if "upstream" in manifest else []
    tables += manifest.get("upstreams", []) + manifest.get("secondary_upstreams", [])
    tables += [v for k, v in manifest.items() if k.startswith("upstream_") and isinstance(v, dict)]
    found = {}
    for number, table in enumerate(tables):
        repo = f"{table.get('org')}/{table.get('repo')}"
        if repo.lower() == OWN or not table.get("repo"):
            continue
        sha = table.get("source_sha", table.get("sha"))
        if sha is None and number == 0:
            sha = manifest.get("parity", {}).get("source_sha")
        version = str(table.get("version", ""))
        pin = Pin(repo, version, sha if isinstance(sha, str) else None, table.get("tag"))
        found.setdefault((repo, version), {})[pin.sha] = pin
    # One without a commit says nothing beside one that has it. Two commits are two
    # pins, and one of them is wrong.
    return [pin for same in found.values() for sha, pin in same.items() if sha or len(same) == 1]


@dataclass(frozen=True)
class Claim:
    """A test of an upstream that a manifest names."""

    path: str
    name: str

    def __str__(self):
        return "::".join(part for part in (self.path, self.name) if part)


def claims_of(manifest):
    entries = [*manifest.get("tests", []), *manifest.get("upstream_test", [])]
    return [
        Claim(e.get("upstream_path", ""), str(e.get("upstream_name") or e.get("upstream_test") or e.get("upstream") or "").strip())
        for e in entries
    ]


# ── The names of tests in a source file ──────────────────────────────────────


@dataclass(frozen=True)
class Test:
    group: str  # the class or suite, where there is one
    name: str


SCRIPT = re.compile(r"\b(?:it|test)(?:\.\w+)*(?:\([^()\n]*\))?\s*\(\s*([\"'`])(.+?)\1")
ANNOTATED = r"@(?:\w*Test|TestFactory|TestTemplate)\b(?:\([^)]*\))?(?:\s*@\w+(?:\([^)]*\))?)*\s*"
JAVA = re.compile(ANNOTATED + r"(?:(?:public|protected|private|final|static|synchronized)\s+)*[\w<>\[\].?, ]+?\s+(\w+)\s*\(")
JUNIT_3 = re.compile(r"^[ \t]*public\s+(?:final\s+)?void\s+(test\w*)\s*\(", re.M)
KOTLIN = re.compile(ANNOTATED + r"(?:\w+\s+)*?(?:fun|def)\s+(?:`([^`]+)`|(\w+))")
RUST = re.compile(r"#\[(?:\w+::)*test\b[^\]]*\]\s*(?:#\[[^\]]*\]\s*|//[^\n]*\n\s*)*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)")
TCL = re.compile(r"^[ \t]*test\s+(?:\{([^\n]+?)\}|\"([^\"\n]+)\")", re.M)
CPP = re.compile(r"^[ \t]*(?:TEST|TEST_F|TEST_P|TYPED_TEST)\s*\(\s*(\w+)\s*,\s*(\w+)\s*\)", re.M)
CPP_CASE = re.compile(r"^[ \t]*(?:TEST_CASE|SCENARIO)\s*\(\s*\"([^\"]+)\"", re.M)
GO = re.compile(r"^func\s+(?:\(\s*\w*\s*\*?(\w+)[^)]*\)\s*)?((?:Test|Fuzz|Benchmark|Example)(?![a-z])\w*)\s*\(", re.M)

GINKGO = re.compile(r"^[ \t]*[FPX]?(?:It|Specify|Entry|DescribeTable)\(\s*(?:\"((?:[^\"\\\n]|\\.)+)\"|`([^`]+)`)", re.M)


def tests_in(path, text):
    """The tests that a file has. A file that is none of tests has none."""
    file = PurePosixPath(path)
    kind, stem = file.suffix, file.name.split(".")[0]
    of_tests = re.search(r"test|spec", path, re.I)
    if kind == ".go":
        if not path.endswith("_test.go"):
            return []
        return [Test(*found) for found in GO.findall(text)] + [Test("", a or b) for a, b in GINKGO.findall(text)]
    if kind == ".rs":
        return [Test("", name) for name in RUST.findall(text)]
    if not of_tests:
        return []
    if kind == ".py":
        found, group = [], ""
        for line in text.splitlines():
            if opened := re.match(r"class\s+(\w+)", line):
                group = opened[1]
            elif made := re.match(r"(\s*)(?:async\s+)?def\s+(test\w*)", line):
                found.append(Test(group if made[1] else "", made[2]))
        return found
    if kind in (".java", ".groovy"):
        return [Test(stem, name) for name in dict.fromkeys([*JAVA.findall(text), *JUNIT_3.findall(text)])]
    if kind in (".kt", ".scala"):
        return [Test(stem, quoted or name) for quoted, name in KOTLIN.findall(text)]
    if kind in (".ts", ".tsx", ".js", ".jsx", ".mjs", ".lua"):
        return [Test("", name) for _, name in SCRIPT.findall(text)]
    if kind in (".tcl", ".test"):
        return [Test("", braced or quoted) for braced, quoted in TCL.findall(text)]
    if kind in (".cc", ".cpp", ".cxx"):
        return [Test(*found) for found in CPP.findall(text)] + [Test("", name) for name in CPP_CASE.findall(text)]
    if kind == ".php":
        return [Test(stem, name) for name in re.findall(r"function\s+(test\w+)\s*\(", text)]
    return []


READ = {".go", ".rs", ".py", ".java", ".groovy", ".kt", ".scala", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".lua", ".tcl", ".test", ".cc", ".cpp", ".cxx", ".php"}


def as_case(text):
    """The name that `go test` gives to a case: spaces are underscores."""
    return re.sub(r"\s", "_", text)


@dataclass
class Sources:
    """The files and the tests of an upstream at one version."""

    repo: str
    files: set = field(default_factory=set)
    tests: dict = field(default_factory=lambda: defaultdict(list))  # name → [(file, group)]
    groups: set = field(default_factory=set)  # classes, and files without their ending
    of_tests: set = field(default_factory=set)  # the files that are of tests
    texts: dict = field(default_factory=dict)  # file → what the strings in it say

    def add(self, path, text, wanted):
        found = tests_in(path, text)
        for test in found:
            self.tests[test.name].append((path, test.group))
            if test.group:
                self.groups.add(test.group)
        if re.search(r"test|spec", path, re.I):
            self.groups.add(PurePosixPath(path).name.split(".")[0])
            self.of_tests.add(path)
        if found:
            if wanted & {test.name for test in found}:
                strings = re.findall(r"\"((?:[^\"\\\n]|\\.)*)\"|`([^`]*)`", text)
                self.texts[path] = {as_case(a or b) for a, b in strings}

    def look(self, claim):
        """None when the test is there, or what is wrong."""
        path, name = claim.path, claim.name
        ours = self.repo.split("/")[1]
        name = re.sub(rf"^(?:{re.escape(self.repo)}\s+|{re.escape(ours)}:)", "", name)
        path = path.removeprefix(f"{ours}:")
        if not name:
            return "no name"
        if not self.tests:
            return f"no test is found in the sources of {self.repo}"
        if self.tests.get(name) and not path:
            return None
        if "::" in name:
            first, rest = name.split("::", 1)
            if "/" in first or PurePosixPath(first).suffix[1:].isalpha():
                path, name = first, rest
        group = ""
        if found := re.fullmatch(r"([\w.$]+)(?:::|#)(.+)", name):
            group, name = found.groups()
        if not path and not group:
            if any(name in (file, file.rsplit("/", 1)[-1]) for file in self.of_tests):
                return None
            if name in self.groups:
                return None

            # `Class.method`, as Java has it.
            if name not in self.tests and (found := re.fullmatch(r"([A-Z]\w*)\.(\w+)", name)):
                group, name = found.groups()

        # `a/b` is the case b of the test a, or the test b of the class a.
        places, case = self.tests.get(name, []), None
        if not places and "/" in name:
            first, rest = name.split("/", 1)
            if self.tests.get(first):
                places, case = self.tests[first], rest
            elif first in self.groups:
                places, group = self.tests.get(rest, []), first
        if group:
            of_group = lambda place: group in (place[1], PurePosixPath(place[0]).name.split(".")[0])
            places = [place for place in places if of_group(place)]
        if not places:
            return "not there"
        if path and not any(file == path for file, _ in places):
            return f"not in that file, but in {places[0][0]}"
        if case is not None:
            files = [file for file, _ in places if not path or file == path]
            strings = set().union(*(self.texts.get(file, set()) for file in files))
            # A case may have cases of its own, and a name may have a slash.
            if as_case(case) not in strings and not strings.issuperset(as_case(case).split("/")):
                return "the test is there, and it has no such case"
        return None


# ── Asking ───────────────────────────────────────────────────────────────────


def get(url, api=False):
    """An open answer, or what the JSON of the API says. It is asked again before
    that is an error, also when the JSON breaks off; a 404 is an answer, None."""
    request = urllib.request.Request(url, headers={"User-Agent": "upstream-check"})
    if api:
        request.add_header("Accept", "application/vnd.github+json")
        if token := os.environ.get("GITHUB_TOKEN"):
            request.add_header("Authorization", f"Bearer {token}")
    for wait in WAITS:
        try:
            answer = urllib.request.urlopen(request, timeout=60)
            if not api:
                return answer
            with answer:
                return json.load(answer)
        except urllib.error.HTTPError as error:
            if error.code in (404, 422):
                return None
            why = f"{error.code} from {url}"
        except (http.client.HTTPException, OSError, ValueError) as error:
            why = f"{error} from {url}"
        if wait is None:
            raise NotAsked(why)
        time.sleep(wait)


class Upstreams:
    """The answers, each asked for once."""

    def __init__(self):
        self.lists = {}

    def tags(self, repo):
        """The tags of a repository with their commits, or None when it has no
        public repository."""
        if repo not in self.lists:
            command = ["git", "ls-remote", "--tags", f"{GIT}/{repo}"]
            quiet = {**os.environ, "GIT_TERMINAL_PROMPT": "0"}
            for wait in WAITS:
                try:
                    done = subprocess.run(command, capture_output=True, text=True, env=quiet, timeout=SECONDS)
                except subprocess.TimeoutExpired:
                    done = subprocess.CompletedProcess(command, 1, "", f"git has no answer after {SECONDS:g} seconds")
                if done.returncode == 0:
                    found = {}
                    for line in done.stdout.splitlines():
                        commit, name = line.split("\t")
                        # The line with ^{} comes second and has the commit of a tag
                        # that is an object of its own.
                        found[name.removeprefix("refs/tags/").removesuffix("^{}")] = commit
                    self.lists[repo] = found
                    break
                if re.search(r"could not read Username|Repository not found", done.stderr):
                    self.lists[repo] = None
                    break
                if wait is None:
                    raise NotAsked((done.stderr.strip().splitlines() or ["git says nothing"])[-1])
                time.sleep(wait)
        return self.lists[repo]

    def commit(self, pin):
        """(tag or None, commit) of the version of a pin, or what is wrong with it."""
        tags = self.tags(pin.repo)
        if tags is None:
            return f"there is no repository {pin.repo}"
        names = [pin.tag] if pin.tag else [pin.version, f"v{pin.version}", pin.version.removeprefix("v")]
        if name := next((name for name in names if name in tags), None):
            return name, tags[name]
        if go := re.fullmatch(r"v0\.0\.0-\d{14}-([0-9a-f]{7,40})", pin.version):
            if answer := get(f"{API}/repos/{pin.repo}/commits/{go[1]}", api=True):
                return None, answer["sha"]
        ours = re.findall(r"\d+", pin.version)
        near = [tag for tag in tags if ours and re.findall(r"\d+", tag)[: len(ours)] == ours]
        hint = f"; near are {', '.join(f'`{tag}`' for tag in near[:3])}" if near else ""
        return f"there is no tag `{pin.tag or pin.version}`{hint}"


def may_be_opened(repo, tag):
    """None when the licence at that version is a free one, or why not. Only the
    text of the licence is looked at for this."""
    said = get(f"{API}/repos/{repo}/license?ref={tag}", api=True)
    if said is None:
        return "no licence is found"
    name = (said.get("license") or {}).get("spdx_id") or "none"
    if FREE.fullmatch(name):
        return None
    text = base64.b64decode(said.get("content") or "").decode(errors="replace")
    if name == "NOASSERTION" and FREE_TEXT.search(text) and not OTHER_TEXT.search(text):
        return None
    return f"its licence is {name}"


def sources(repo, commit, wanted):
    """The tests in the archive of a commit, which is read as it comes."""
    for wait in WAITS:
        try:
            answer = get(f"{ARCHIVES}/{repo}/tar.gz/{commit}")
            if not answer:
                raise NotAsked(f"there is no archive of {commit}")
            found = Sources(repo)
            with answer, tarfile.open(fileobj=answer, mode="r|gz") as tar:
                for member in tar:
                    path = member.name.partition("/")[2]
                    if not member.isfile() or CLOSED_FOLDERS & set(path.split("/")):
                        continue
                    found.files.add(path)
                    if PurePosixPath(path).suffix in READ and member.size < 5_000_000:
                        found.add(path, tar.extractfile(member).read().decode(errors="replace"), wanted)
            return found
        except (tarfile.TarError, http.client.HTTPException, EOFError, OSError) as error:
            if wait is None:
                raise NotAsked(f"the archive of {repo} does not come whole ({error})")
            time.sleep(wait)


# ── The two questions ────────────────────────────────────────────────────────


@dataclass
class Row:
    crate: str
    name: str
    where: str
    wrong: str | None  # what is wrong
    unknown: bool = False  # it could not be asked
    old: bool = False  # the manifest said it before


def check_pins(manifests, upstreams):
    for crate, manifest, before in manifests:
        old = set(pins_of(before))
        for pin in pins_of(manifest):
            row = Row(crate, pin.sha or "none", f"{pin.repo} {pin.version}", None, old=pin in old)
            try:
                found = upstreams.commit(pin)
                if isinstance(found, str):
                    row.wrong = found
                elif pin.sha != found[1]:
                    row.wrong = f"the commit is `{found[1]}`"
            except NotAsked as error:
                row.wrong, row.unknown = f"not asked: {error}", True
            yield row


def check_tests(manifests, upstreams):
    """The claims of every crate against all the upstreams that it has."""
    manifests = [entry for entry in manifests if claims_of(entry[1])]
    wanted = defaultdict(set)
    for _, manifest, before in manifests:
        # The versions of before, too: a test that was there then and is not now
        # is one that this change makes wrong.
        for pin in pins_of(manifest) + pins_of(before):
            for claim in claims_of(manifest):
                last = re.split(r"::|#| (?=\S+$)", claim.name)[-1]
                wanted[pin.repo, pin.version, pin.tag] |= {last, last.split("/")[0]}

    def read(key):
        pin = Pin(key[0], key[1], None, key[2])
        try:
            found = upstreams.commit(pin)
            if isinstance(found, str):
                return f"not opened: {found}"
            if why := may_be_opened(pin.repo, found[0] or found[1]):
                return f"not opened: {pin.repo}, {why}"
            got = sources(pin.repo, found[1], wanted[key])
            count = sum(map(len, got.tests.values()))
            print(f"{pin.repo} {pin.version}: {len(got.files)} files, {count} tests", file=sys.stderr)
            return got
        except NotAsked as error:
            return error

    with ThreadPoolExecutor(4) as pool:
        read_sources = dict(zip(wanted, pool.map(read, list(wanted))))

    def look(pins, claim):
        """What each upstream says of a claim; None is that it is there."""
        answers = [read_sources[pin.repo, pin.version, pin.tag] for pin in pins]
        return [answer.look(claim) if isinstance(answer, Sources) else answer for answer in answers]

    for crate, manifest, before in manifests:
        old = {str(claim) for claim in claims_of(before)}
        pins = pins_of(manifest)
        where = ", ".join(f"{pin.repo} {pin.version}" for pin in pins)
        for claim in claims_of(manifest):
            row = Row(crate, str(claim), where, None, old=str(claim) in old)
            said = look(pins, claim)
            if not said:
                row.wrong = "the manifest names no other project"
            elif None not in said:
                nothing = next((answer for answer in said if isinstance(answer, NotAsked)), None)
                row.unknown = nothing is not None
                texts = [str(answer) for answer in said]
                row.wrong = f"not asked: {nothing}" if nothing else next((t for t in texts if t != "not there"), "not there")
                row.old = row.old and None not in look(pins_of(before), claim)
            yield row


def manifests_of(root, since, changed):
    """(crate, manifest, the manifest of `since`) of every crate, or of those whose
    manifest is not that of `since`."""
    for path in sorted(root.glob("crates/*/*/parity.manifest.toml")):
        text, before = path.read_text(), ""
        if since:
            name = path.relative_to(root).as_posix()
            before = subprocess.run(["git", "show", f"{since}:{name}"], cwd=root, capture_output=True, text=True).stdout
            if changed and before == text:
                continue
        yield path.parent.name, tomllib.loads(text), tomllib.loads(before)


def main():
    parser = argparse.ArgumentParser(description="What the manifests say of their upstreams, asked there.")
    parser.add_argument("what", choices=["pins", "tests"])
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--since")
    parser.add_argument("--changed", action="store_true")
    parser.add_argument("--json", type=Path)
    options = parser.parse_args()
    if options.changed and not options.since:
        parser.error("--changed needs --since")
    if options.since:
        subprocess.run(["git", "rev-parse", "--verify", "-q", f"{options.since}^{{commit}}"], cwd=options.root, check=True, stdout=subprocess.DEVNULL)

    manifests = list(manifests_of(options.root, options.since, options.changed))
    question = {"pins": check_pins, "tests": check_tests}[options.what]
    rows = list(question(manifests, Upstreams()))

    if options.json:
        said = [{"crate": r.crate, "name": r.name, "upstream": r.where, "there": r.wrong is None, "wrong": r.wrong, "before": r.old} for r in rows]
        options.json.write_text(json.dumps(said, indent=1) + "\n")
    wrong = [r for r in rows if r.wrong]
    new = [r for r in wrong if not r.old and not r.unknown]
    unknown = [r for r in wrong if r.unknown]
    noun = {"pins": "pins", "tests": "names of tests"}[options.what]
    print(f"**{len(wrong)} of {len(rows)} {noun} are not right; {len(new)} count, {len(unknown)} could not be asked**\n")
    if wrong:
        print("| Crate | Upstream | Said | Found | |\n|---|---|---|---|---|")
        cell = lambda text: text.replace("|", "\\|").replace("\n", " ")
        for r in sorted(wrong, key=lambda r: (r.old, r.crate)):
            note = "not asked" if r.old and r.unknown else "said before" if r.old else "**not asked**" if r.unknown else "**wrong**"
            print(f"| {r.crate} | {cell(r.where)} | {cell(r.name) or '(empty)'} | {cell(r.wrong)} | {note} |")
    return 1 if new else 2 if any(not r.old for r in unknown) else 0


if __name__ == "__main__":
    sys.exit(main())
