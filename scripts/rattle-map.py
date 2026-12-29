#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""The way to Rattle: how much of our code is over, and what goes next.

    scripts/rattle-map.py            prints the number and the summary
    scripts/rattle-map.py --write    writes docs/rattle-map.md
    scripts/rattle-map.py --check    ends with 1 if it would write another page now

ADR-RUNTIME-RATTLE-002 says what counts as Rattle. The number is: the lines of the
crates in the lane (scripts/rattle-lane.txt), divided by the lines of all crates.

A line is one with code or text in it, not a blank one or one of a comment. It is in
a file below `src` that a library or a program of the crate compiles. What only a test
build has does not count: an item under `#[cfg(test)]` or `#[test]`, a file that only
such an item names, and one that says `#![cfg(test)]`.

Where a cut goes is an estimate: the script reads the words of formatted code, follows
`mod`, `use` and paths, and asks no compiler. A file is free if neither it nor a file
that it needs, here or in another crate of ours, names a library of others. A line with
`mod` or `pub use` needs nothing by itself, for it stays behind.
"""
import re
import runpy
import subprocess
import sys
import tomllib
from collections import Counter, defaultdict
from pathlib import Path

from crate_dirs import crate_dirs

ROOT = Path(__file__).resolve().parents[1]
PAGE, LANE, TRIED = "docs/rattle-map.md", "scripts/rattle-lane.txt", "scripts/rattle-map.toml"
orphan = runpy.run_path(str(ROOT / "scripts/find-orphan-sources.py"))

NO_CODE = re.compile(r"""(?P<comment>//[^\n]*|/\*.*?\*/) | \b[bc]?r(?P<fence>\#*)".*?"(?P=fence)
    | "[^"\\]*(?:\\.[^"\\]*)*" | '(?:[^'\\\n]|\\(?:u\{[^}]*\}|x..|.))'""", re.S | re.X)
TEST = re.compile(r"#\[(?:cfg\((?:test\)|all\(test\b[^\]]*)|(?:\w+::)*test\b[^\]]*)\]")
ALL_TEST = re.compile(r"\s*(?:#!\[(?!cfg\(test)[^\]]*\]\s*)*#!\[cfg\(test\)\]")
HEAD = re.compile(r"""(?:\s*\#\[(?:[^\[\]]|\[[^\[\]]*\])*\])*\s*(?:(?:pub(?:\([^)]*\))?|unsafe|async|extern\s*"+
    |const(?=\s+(?:unsafe|async|extern|fn)\b))\s+)*(\w*)""", re.X)
SIGN, DEPTH = re.compile(r"[()\[\]{};,]"), {"(": 1, "[": 1, "{": 1, ")": -1, "]": -1, "}": -1}
TO_SEMICOLON = {"use", "const", "static", "type", "let"}
ITEMS = TO_SEMICOLON | {"fn", "mod", "impl", "struct", "enum", "union", "trait", "macro_rules"}
USE = re.compile(r"\b(?P<open>pub(?:\([^)]*\))?\s+)?use\s+(?P<tree>[\w:{}*,\s]+);")
NAME = re.compile(r"""(?m)^(?:pub(?:\([^)]*\))?\ )?(?:(?:unsafe|async|const|extern\ "+)\ )*
    (?:struct|enum|union|trait|type|fn|static(?:\ mut)?|const|macro_rules!)\ (\w+)""", re.X)
WORD = re.compile(r"(?<!\w)(?<!(?<!\.)\.)(?<!fn )([A-Za-z_]\w*(?:\s*::\s*[A-Za-z_]\w*)*)\s*([(!]?)")


def bare(text):
    """The text with nothing in its comments and texts: no name and no brace there counts."""
    def instead(it):
        kept = it[0] if text.endswith("path = ", 0, it.start()) else re.sub(r"\S+", '"', it[0])
        return re.sub(r"[^\n]+", " ", it[0]) if it["comment"] else kept
    return NO_CODE.sub(instead, text).replace("r#", " ")


def end_of_item(code, at):
    """Where the item ends that begins at `at`, with the attributes before it."""
    head, depth = HEAD.match(code, at), 0
    for sign in SIGN.finditer(code, head.end()):
        depth += DEPTH.get(sign[0], 0)
        if depth < 0:
            return sign.start()
        ends = {";": True, "}": head[1] not in TO_SEMICOLON, ",": head[1] not in ITEMS}
        if depth == 0 and ends.get(sign[0]):
            return sign.end()
    return len(code)


def code_of(file):
    """The lines that count: no comment, no blank, and nothing that only a test build has."""
    code, kept, at = bare(file.read_text("utf-8")), "", 0
    for test in TEST.finditer(code):
        if test.start() >= at:
            kept, at = kept + code[at : test.start()], end_of_item(code, test.end())
    code = "" if ALL_TEST.match(code) else kept + code[at:]
    return "\n".join(line for line in code.splitlines() if line.strip())


def leaves(tree):
    """Each path that a `use` names, with the name that it gets here."""
    tree = re.sub(r"\s*([:{},])\s*", r"\1", tree)
    while "{" in tree:
        tree = re.sub(r"([\w:]*)\{([^{}]*)\}", lambda it: ",".join(it[1] + one for one in it[2].split(",") if one), tree)
    for one in filter(None, tree.split(",")):
        path, _, name = one.strip().partition(" as ")
        path = tuple(path.removesuffix("::self").removeprefix("::").split("::"))
        yield path, name or path[-1]


class Module:
    """A module: what it defines, what it takes from elsewhere, and what it names."""

    def __init__(self, crate, file, folder, code, parent):
        self.crate, self.file, self.parent, self.root = crate, file, parent, parent.root if parent else self
        self.children, self.imports, self.stars, self.written, own, at = {}, {}, [], set(), "", 0
        crate.modules.append(self)
        for found in orphan["MOD"].finditer(code):
            if found.start() < at:
                continue
            name, path = found["name"], orphan["PATH"].search(found["attributes"])
            if found["end"] == "{":
                own, at = own + code[at : found.start()], end_of_item(code, found.start())
                inner = code[found.end() : at - 1].replace("\n    ", "\n")
                self.children[name] = Module(crate, file, folder / name, inner, self)
            else:
                places = [file.parent / path[1]] if path else [folder / f"{name}.rs", folder / name / "mod.rs"]
                self.children |= {name: crate.read(place.resolve(), self) for place in places if place.is_file()}
        code = own + code[at:]
        for found in USE.finditer(code):
            for path, name in leaves(found["tree"]):
                if name == "*":
                    path = path[:-1]
                    self.stars.append(path)
                self.imports[name] = path
                self.written |= set() if found["open"] else {path}
        code = USE.sub(" ", code)
        self.names = set(NAME.findall(code))
        for path, sign in WORD.findall(code):
            path = tuple(re.split(r"\s*::\s*", path))
            if path[1:] or sign or path[0][0].isupper() or path[0] in self.imports:
                self.written.add(path)

    def look_up(self, name, seen=frozenset()):
        """A module, the file that defines the name, a library, or None: of std, or not to be seen."""
        if name in self.children or name in self.names or (self, name) in seen:
            return self.children.get(name) or (self.file if name in self.names else None)
        seen |= {(self, name)}
        if name in self.imports:
            return self.find(self.imports[name], seen)
        for there in (self.find(star, seen) for star in self.stars):
            if isinstance(there, Module) and (found := there.look_up(name, seen)):
                return found
        return None

    def find(self, path, seen=frozenset()):
        """What a path is that is written here."""
        if path[0] in ("crate", "self", "super"):
            here = {"crate": self.root, "self": self, "super": self.parent}[path[0]]
        else:
            here = self.look_up(path[0], seen) or self.crate.outside(path[0])
        for name in path[1:]:
            if isinstance(here, Module):
                # A name that the text does not show, of a macro perhaps, is in that file.
                here = here.parent if name == "super" else here.look_up(name, seen) or here.file
        return here


class Crate:
    def __init__(self, crates, folder, manifest, shared):
        self.crates, self.folder, self.manifest, self.name = crates, folder, manifest, manifest["package"]["name"]
        self.called = {manifest.get("lib", {}).get("name", self.name.replace("-", "_")): self.name}
        self.own, self.apart, self.ours, self.optional, self.files, self.modules = set(), set(), {}, {}, {}, []
        for place in (manifest, *manifest.get("target", {}).values()):
            for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
                for key, said in place.get(kind, {}).items():
                    said = said if isinstance(said, dict) else {}
                    common = shared.get(key) if said.get("workspace") else None
                    said = (common if isinstance(common, dict) else {}) | said
                    package = said.get("package", key)
                    if kind != "dependencies":
                        self.apart |= {package} - crates.keys()
                        continue
                    self.called[key.replace("-", "_")] = package
                    if package in crates:
                        self.ours.setdefault(package, set()).update(said.get("features", []))
                    elif said.get("optional"):
                        self.optional[key] = package
                    else:
                        self.own.add(package)
        self.own |= self.switched_on(())
        self.apart = self.apart.union(self.optional.values()) - self.own
        src, programs = folder / "src", {folder / table["path"] for table in manifest.get("bin", []) if "path" in table}
        programs |= {src / "main.rs", *src.glob("bin/*.rs"), *src.glob("bin/*/main.rs")}
        self.programs = [file for file in sorted(programs) if file.is_file()]
        library = folder / manifest.get("lib", {}).get("path", "src/lib.rs")
        self.library = self.read(library) if library.is_file() else None
        for file in self.programs:
            self.read(file)
        beside = [file for place in ("tests", "examples", "benches") for file in folder.glob(f"{place}/**/*.rs")]
        rest = set(src.rglob("*.rs")) - set(self.files) - orphan["compiled"]([library, *self.programs, *beside])
        self.lines, self.lost = sum(self.files.values()), sum(len(code_of(file).splitlines()) for file in rest)

    def read(self, file, parent=None):
        code = code_of(file)
        self.files[file] = len(code.splitlines())
        return Module(self, file, orphan["modules_of"](file, parent is None), code, parent)

    def switched_on(self, features):
        """The libraries that are there only with these features, or that are on anyway."""
        waiting, seen = ["default", *features], set()
        while waiting:
            seen.add(feature := waiting.pop())
            waiting += set(self.manifest.get("features", {}).get(feature, [])) - seen
        return {package for key, package in self.optional.items() if {key, f"dep:{key}"} & seen}

    def through(self):
        """What it does not name itself, by the crate of ours that brings it."""
        found = {name: self.crates[name].libraries(more) - self.own for name, more in self.ours.items()}
        return {name: libraries for name, libraries in sorted(found.items()) if libraries}

    def libraries(self, features=()):
        return self.own.union(self.switched_on(features), *self.through().values())

    def outside(self, name):
        """What the code calls so: the library of a crate of ours, or one of others."""
        package = self.called.get(name)
        return self.crates[package].library if package in self.crates else package


def spread(own, needs):
    """For each file its own, and what the files have that it needs."""
    every, before = {file: set(things) for file, things in own.items()}, -1
    while before != (before := sum(map(len, every.values()))):
        for file, things in every.items():
            things.update(*(every[other] for other in needs[file]))
    return every


def table(head, rows):
    """A table in Markdown. A column with `>` before its name has numbers."""
    names = head.split(" | ")
    rows = [[f"{cell:,}" if isinstance(cell, int) else cell for cell in row] for row in rows]
    rows = [[name.lstrip(">") for name in names], ["--:" if name[0] == ">" else "---" for name in names], *rows]
    return "\n".join(f"| {' | '.join(row)} |" for row in rows)


class Map:
    def __init__(self, root):
        shared = tomllib.loads((root / "Cargo.toml").read_text("utf-8"))["workspace"].get("dependencies", {})
        folders = [folder for folder in crate_dirs(root) if (folder / "Cargo.toml").is_file()]
        manifests = [(folder, tomllib.loads((folder / "Cargo.toml").read_text("utf-8"))) for folder in folders]
        self.root, self.crates = root, dict.fromkeys(sorted(manifest["package"]["name"] for _, manifest in manifests))
        for folder, manifest in manifests:
            self.crates[manifest["package"]["name"]] = Crate(self.crates, folder, manifest, shared)
        self.crate_of = {file: crate.name for crate in self.crates.values() for file in crate.files}
        self.lines = {file: lines for crate in self.crates.values() for file, lines in crate.files.items()}
        self.total = sum(self.lines.values())
        self.read_lane()
        self.follow()
        self.cuts = list(self.choose())

    def count(self, files):
        return sum(self.lines[file] for file in files)

    def read_lane(self):
        tried, lane = self.root / TRIED, self.root / LANE
        self.tried = tomllib.loads(tried.read_text("utf-8")) if tried.is_file() else {}
        said = [line.split("#")[0].strip() for line in lane.read_text("utf-8").splitlines()] if lane.is_file() else []
        self.lane = {line for line in said if line and not line.startswith("not ")}
        self.refused = {line[4:].split(":")[0].strip(): line.partition(":")[2].strip() for line in said if line[:4] == "not "}
        if unknown := (self.lane | set(self.refused)) - set(self.crates):
            raise SystemExit(f"{LANE} names what is no crate: {', '.join(sorted(unknown))}")
        self.whole = [name for name, crate in self.crates.items() if name not in self.lane and not crate.libraries()]

    def follow(self):
        """Which files each file needs, and which libraries, itself and through them."""
        self.needs, self.names = defaultdict(set), {file: set() for file in self.lines}
        for module in (module for crate in self.crates.values() for module in crate.modules):
            for there in {module.find(path) for path in module.written}:
                if isinstance(there, (str, Path)):
                    (self.names if isinstance(there, str) else self.needs)[module.file].add(there)
        self.libraries, self.waits = spread(self.names, self.needs), Counter()
        self.free = {file for file, libraries in self.libraries.items() if not libraries}
        for file, libraries in self.libraries.items():
            self.waits.update({min(libraries): self.lines[file]} if len(libraries) == 1 else {})

    def choose(self):
        """The cuts: a crate, the lines that it brings, and those elsewhere that wait only for
        it. The next is always the one with most lines of both kinds."""
        here, beyond = defaultdict(set), {file: set() for file in self.lines}
        for file, others in self.needs.items():
            for other in others:
                (here if self.crate_of[other] == self.crate_of[file] else beyond)[file].add(other)
        beyond = spread(beyond, here)
        over = {file for name in (*self.lane, *self.whole) for file in self.crates[name].files}
        while left := self.free - over:
            wait = {file: beyond[file] - over for file in left}
            ready = {name: {file for file in left if self.crate_of[file] == name and not wait[file]} for name in self.crates}
            cuts = [(name, self.count(files), self.count(file for file in left if set() < wait[file] <= files))
                    for name, files in ready.items() if files]
            yield (best := max(cuts, key=lambda cut: cut[1] + cut[2]))
            over |= ready[best[0]]

    def page(self):
        def share(lines):
            return f"{100 * lines / max(self.total, 1):.1f} %"
        def crate(name):
            return f"`{name}`" + ("" if name in started else " \\*")
        def named(files, many):
            lines = Counter()
            for file in files:
                lines.update(dict.fromkeys(self.names[file], self.lines[file]))
            names = [f"`{name}`" for name in sorted(lines, key=lambda name: (-lines[name], name))]
            return ", ".join(names[:many]) + (f" and {len(names) - many} more" if names[many:] else "")
        ours = {name: one.ours.keys() for name, one in self.crates.items()}
        started = {name for name, one in self.crates.items() if one.programs}
        started = started.union(*(needs for name, needs in spread(ours, ours).items() if name in started))
        over, whole = (sum(self.crates[name].lines for name in names) for names in (self.lane, self.whole))
        states = {name: "as it is" if name in self.tried.get("takes", []) else "not tried" for name in self.whole}
        states |= dict.fromkeys(self.lane, "over") | self.refused
        stays = [file for file in self.lines if file not in self.free]
        done, itself, cuts, libraries, crates = over + whole, self.count(file for file in stays if self.names[file]), [], [], []
        for number, (name, brings, unlocks) in enumerate(self.cuts, 1):
            done, states[name] = done + brings, f"{number}, {states[name]}" if name in states else f"{number}"
            left = [file for file in stays if self.crate_of[file] == name]
            cuts.append((number, crate(name), brings, unlocks, share(done), self.count(left), named(left, 4)))
        first = sorted(self.waits, key=lambda name: (-self.waits[name], name))[:12]
        for at, name in enumerate(first, 1):
            free = self.count(file for file, needs in self.libraries.items() if needs <= set(first[:at]))
            libraries.append((f"`{name}`", sum(name in one.own for one in self.crates.values()), self.waits[name], share(free)))
        for name, one in self.crates.items():
            through = ", ".join(f"{other} ({len(brought)})" for other, brought in one.through().items())
            free = self.count(self.free & one.files.keys())
            crates.append((crate(name), one.lines, free, states.get(name, "–"), ", ".join(sorted(one.own)), through, len(one.apart)))
        kinds = {"Over: the crates in the lane": over, "Goes over whole: crates that need no library of others": whole,
                 "Comes with a cut: files that need none": done - over - whole, "Stays behind: files that name one": itself,
                 "Stays behind: files that need such a file": self.count(stays) - itself}
        git = ["git", "log", "-1", "--format=%h", "--abbrev=12", "--", "crates", "Cargo.toml"]
        commit = subprocess.run(git, cwd=self.root, capture_output=True, text=True).stdout.strip() or "none"
        return f"""# The way to Rattle

<!-- Written by scripts/rattle-map.py --write. Do not change it by hand. -->

**{share(over)} of our lines are Rattle: {over:,} of {self.total:,}.** Counted at commit `{commit}`, the last one that
changed a crate. A line is one with code in it, in a file that is compiled and that is no test. What counts as Rattle is
in [ADR-RUNTIME-RATTLE-002](adr/ADR-RUNTIME-RATTLE-002.md). The order below is a proposal until whoever reviews it has
answered. \\* marks a crate that no program of ours uses.

{table("What | >Lines | >Share", [(kind, lines, share(lines)) for kind, lines in kinds.items()])}

## 1. What is over, and what goes over whole

These crates need no cut: no library of others is in them, not even through another crate of ours. "As it is" means that
the pinned compiler (`{self.tried.get("compiler", "")[:12]}`), asked once by hand at `{self.tried.get("commit", "")[:12]}`, takes them so.

{table("Crate | >Lines | State", [(crate(name), self.crates[name].lines, states[name]) for name in (*sorted(self.lane), *self.whole)])}

## 2. The cuts, the best one first

A cut moves the files of a crate that need no library, word for word, into a crate without one. Each is chosen when
those before it are done. "Elsewhere" are lines of other crates that wait only for this cut. A file stays behind as a
whole if it names a library or needs such a file. The cuts after these are in the table of all crates.

{table(">No. | Crate | >Brings | >Elsewhere | >Over then | >Stays | Libraries there", cuts[:12])}

## 3. The edge, last

{self.count(stays):,} lines ({share(self.count(stays))}) stay behind when all cuts are done.
What their files name, the library with most lines first: {named(stays, 9)}.

## 4. What would bring many over at once

If Rattle had a library, or if we did without it, the files that need nothing else would be free. For these twelve
wait most lines.

{table("Library | >Crates that name it | >Lines that wait for it alone | >Free with it and those above", libraries)}

## What this map does not see

- A file counts as one piece. One `derive` ties all of it, also the functions in it that need no library. A cut within
  the file brings more.
- It is an estimate from the text: a type that no path names, or an `impl` in another file, is not seen. And Rattle's
  `std` is not that of Rust. For each cut the two compilers have the last word.

## All crates

"Free" are the lines in files that need no library. The state is the number of the cut, if there is one. In brackets:
how many more libraries come through that crate of ours. "Apart": libraries that only tests, a build script or a feature
that is off by default need. Not counted are {sum(one.lost for one in self.crates.values()):,} lines in files that nothing compiles.

{table("Crate | >Lines | >Free | State | Libraries of others | Through | >Apart", crates)}
"""


def main(arguments, root=ROOT):
    if arguments not in ([], ["--write"], ["--check"]):
        raise SystemExit(__doc__)
    page, file = Map(root).page(), root / PAGE
    if arguments == ["--write"]:
        file.write_text(page, encoding="utf-8")
    same = file.is_file() and file.read_text("utf-8") == page
    print(f"{PAGE} is {'' if same else 'not '}the page of today" if arguments == ["--check"] else page.split("\n## ")[0])
    return 0 if same or arguments != ["--check"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
