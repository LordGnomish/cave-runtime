#!/usr/bin/env python3
"""pins.py — the pinned versions of our upstreams against the newest stable ones.

Usage: scripts/pins.py [--root <folder>] [--rules <file>] [--today <date>]

It reads every crates/*/*/parity.manifest.toml, asks GitHub for the releases of
each upstream, or for its tags where it has no releases, and prints one table as
Markdown. A prerelease, a draft, and a tag of another kind (`sdk/v2.75.0`,
`helm-chart-3.0.0`, `v1-end-of-support`) is no newest version.

scripts/pins.toml names the crates that have to be current. It ends with 3 when
one of them has been behind by a minor version or more for longer than 14 days,
counted from the first newer one, or could not be compared; with 2 when the rules
are wrong; and with 0 otherwise. 1 is what Python ends with after a mistake in
this file. GITHUB_TOKEN is used when it is there.
"""
import argparse
import datetime
import http.client
import json
import os
import re
import sys
import time
import tomllib
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
API = os.environ.get("GITHUB_API_URL", "https://api.github.com")
OWN = "LordGnomish/cave-runtime"
PATIENCE = datetime.timedelta(days=14)
# No answer, one that ends too early, or one that is no JSON.
NO_ANSWER = (OSError, http.client.HTTPException, ValueError)
BEFORE_A_RELEASE = re.compile(r"(?<![a-z])(rc|alpha|beta|dev|nightly|preview|canary|snapshot|m|cr)(?![a-z])", re.I)


class WrongRules(Exception):
    pass


def split(tag):
    """What is before the numbers, the numbers, and what is after them. The
    numbers are `1.2.3`, `1_2` or a date with a time, `2025-04-22T22-12-26Z`; a digit
    in a name, as in `n8n@1.2.3`, is none of them."""
    found = re.fullmatch(
        r"(?P<before>(?:.*?[-_@/.])??[vV]?)(?P<numbers>\d{4}-\d\d-\d\d(?:T[\d-]+Z)?|\d+(?:[._]\d+)*)(?P<after>.*)", tag
    )
    if not found:
        return None
    numbers = tuple(int(n) for n in re.findall(r"\d+", found["numbers"]))
    return found["before"], numbers, found["after"]


def version(tag, pin, repo):
    """The numbers of a tag that is a stable version of the kind of the pin, and
    whether the tag has the form of the pin, or None. `v` counts for nothing, and an
    upstream may have put its own name or `release` in front since."""
    ours, theirs = split(pin), split(tag)
    if not ours or not theirs or theirs[2] != ours[2] or len(theirs[1]) < min(len(ours[1]), 2):
        return None
    before = lambda text: re.sub(r"v$", "", text.lower())
    kind = before(theirs[0])
    if kind == before(ours[0]):
        return theirs[1], True
    name = re.escape(repo.split("/")[1].lower())
    if before(ours[0]) == "" and re.fullmatch(rf"({name}|release|rel)[-_@/.]v?", kind):
        return theirs[1], False
    return None


def date(numbers):
    """The day that a version is named after, `20260520.0` or `2025-04-22`."""
    first = numbers[0]
    parts = (first // 10000, first // 100 % 100, first % 100) if first > 19000000 else numbers[:3]
    try:
        return datetime.date(*parts) if parts[0] > 1900 and len(parts) == 3 else None
    except ValueError:
        return None


def ask(path):
    """What GitHub answers. It is asked three times before that is an error."""
    request = urllib.request.Request(f"{API}{path}", headers={"Accept": "application/vnd.github+json"})
    if token := os.environ.get("GITHUB_TOKEN"):
        request.add_header("Authorization", f"Bearer {token}")
    for wait in (1, 4, None):
        try:
            with urllib.request.urlopen(request, timeout=30) as answer:
                return json.load(answer)
        except urllib.error.HTTPError as error:
            if error.code < 500 or wait is None:
                raise
        except NO_ANSWER:
            if wait is None:
                raise
        time.sleep(wait)


class Upstream:
    """The tags of a repository, each with the day it is from. That of a tag
    without a release is asked for when it is needed."""

    def __init__(self, repo):
        self.repo, self.days, self.commits, self.why = repo, {}, {}, None
        self.whole = True  # Whether the list has every release or tag
        self.others = {}  # Releases that are marked as not stable
        self.fate = ""
        try:
            itself = ask(f"/repos/{repo}")
            if itself["full_name"].lower() != repo.lower():
                self.fate += f"; the project is now {itself['full_name']}"
            if itself["archived"]:
                self.fate += "; the project is archived"
            releases = ask(f"/repos/{repo}/releases?per_page=100")
            self.whole = len(releases) < 100
            for found in releases:
                if not found["prerelease"] and not found["draft"]:
                    self.days[found["tag_name"]] = found["published_at"][:10]
                elif not found["draft"]:
                    self.others[found["tag_name"]] = found["published_at"][:10]
            if not self.days:
                tags = ask(f"/repos/{repo}/tags?per_page=100")
                self.whole = len(tags) < 100
                for found in tags:
                    self.commits[found["name"]] = found["commit"]["sha"]
        except urllib.error.HTTPError as error:
            self.why = f"GitHub answers {error.code}"
        except NO_ANSWER as error:
            self.why = f"GitHub does not answer ({error})"

    def versions(self, pin):
        found = {tag: v for tag in [*self.days, *self.commits] if (v := version(tag, pin, self.repo))}
        # When the newest one has the old form, those with a name in front are
        # something else, such as a chart.
        newest = lambda form: max((n, tag) for tag, (n, same) in found.items() if same is form)[1]
        forms = {same for _, same in found.values()}
        beside = len(forms) == 2 and self.day(newest(True)) > self.day(newest(False))
        return sorted((numbers, tag) for tag, (numbers, same) in found.items() if same or not beside)

    def younger(self, pin, day):
        """What came after `day` and has another form than the pin: an upstream may
        have begun to name its versions in another way."""
        found = {
            tag: since
            for tag, since in {**self.days, **self.others}.items()
            if since > str(day) and version(tag, pin, self.repo) is None and not BEFORE_A_RELEASE.search(tag)
        }
        if not found:
            return ""
        tag = max(found, key=found.get)
        return f"; younger, of another form: {tag} of {found[tag]}"

    def day(self, tag):
        if tag not in self.days:
            commit = ask(f"/repos/{self.repo}/commits/{self.commits[tag]}")
            self.days[tag] = commit["commit"]["committer"]["date"][:10]
        return datetime.date.fromisoformat(self.days[tag])


class Row:
    """A pin beside the newest version."""

    def __init__(self, name, upstream, pin, today):
        self.name, self.repo, self.pin = name, upstream.repo, pin
        self.newest = self.day = ""
        self.late = self.unknown = False
        self.said = self.compare(upstream, today)
        self.current = self.said == "current"
        if self.said in ("current", "a patch"):
            self.said += upstream.younger(pin, self.day)
        self.said += upstream.fate

    def compare(self, upstream, today):
        self.unknown = True
        if upstream.why:
            return f"not asked: {upstream.why}"
        ours = split(self.pin)
        try:
            if not ours:
                found = next(reversed(upstream.versions("0")), None)
                self.newest = found[1] if found else ""
                return "no version is pinned"
            versions = upstream.versions(self.pin)
            if not versions:
                return "not compared: no release or tag has the form of the pin"
            numbers, self.newest = versions[-1]
            self.day = upstream.day(self.newest)
            if numbers < ours[1] and ours[1][: len(numbers)] != numbers:
                return "ours is newer than every release"
            self.unknown = False
            if numbers <= ours[1]:
                return "current"
            days = date(numbers) and date(ours[1]) and (date(numbers) - date(ours[1])).days
            both = lambda v: v if days else (*v, 0, 0)[:2]
            newer = [tag for found, tag in versions if both(found) > both(ours[1])]
            if not newer:
                return "a patch"
            since = min(upstream.day(tag) for tag in (newer if not upstream.commits else newer[:1]))
        except NO_ANSWER as error:
            self.unknown = True
            return f"not asked: the day of a tag is missing ({error})"
        self.late = today - since > PATIENCE
        if not upstream.whole and versions[0][0] > ours[1]:
            since = f"{since} or before"
        if days:
            return f"{days} days, since {since}"
        (major, minor), (our_major, our_minor) = both(numbers), both(ours[1])
        far = f"{major - our_major} major" if major != our_major else f"{minor - our_minor} minor"
        return f"{far}, since {since}"


def pins(root):
    """(crate, repository, version) of every upstream in the manifests."""
    for path in sorted(root.glob("crates/*/*/parity.manifest.toml")):
        manifest = tomllib.loads(path.read_text())
        lists = [value if isinstance(value, list) else [value] for value in manifest.values()]
        for upstream in (table for tables in lists for table in tables):
            if not isinstance(upstream, dict) or not {"org", "repo"} <= upstream.keys():
                continue
            repo = f"{upstream.get('org')}/{upstream.get('repo')}"
            if repo != OWN:
                yield path.parent.name, repo, str(upstream.get("version", ""))


def constants(root, rules):
    """The same for the versions that a source file has."""
    for rule in rules.get("constant", []):
        found = re.search(rule["pattern"], (root / rule["file"]).read_text())
        if not found:
            raise WrongRules(f"{rule['file']} has nothing like {rule['pattern']}")
        yield rule["name"], rule["repo"], found[1]


def main():
    parser = argparse.ArgumentParser(description="Pinned versions against the newest stable ones.")
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--rules", type=Path, default=ROOT / "scripts" / "pins.toml")
    parser.add_argument("--today", type=datetime.date.fromisoformat, default=datetime.date.today())
    options = parser.parse_args()

    rules = tomllib.loads(options.rules.read_text())
    try:
        found = list(dict.fromkeys([*pins(options.root), *constants(options.root, rules)]))
        required = {rule["crate"] for rule in rules.get("required", [])}
        if missing := required - {name for name, _, _ in found}:
            raise WrongRules(f"no upstream in the manifest of {', '.join(sorted(missing))}")
        required |= {rule["name"] for rule in rules.get("constant", [])}
        exceptions = {}
        for rule in rules.get("exception", []):
            if not rule.get("reason") or not isinstance(rule.get("until"), datetime.date):
                raise WrongRules(f"an exception needs a reason and a day in `until`: {rule}")
            if rule["until"] >= options.today:
                exceptions[rule["crate"]] = f"{rule['reason']}, until {rule['until']}"
    except WrongRules as error:
        print(error, file=sys.stderr)
        return 2

    upstreams = {}
    rows = []
    for name, repo, pin in found:
        if repo not in upstreams:
            upstreams[repo] = Upstream(repo)
        rows.append(Row(name, upstreams[repo], pin, options.today))

    red = [r for r in rows if r.name in required and (r.late or r.unknown) and r.name not in exceptions]
    order = lambda r: (r not in red, r.name not in required, r.current, r.name)
    current = sum(r.current for r in rows)
    print(f"**{len(rows)} pins, {current} current, {sum(r.unknown for r in rows)} not compared, {len(red)} have to change**\n")
    print("| Crate | Upstream | Ours | Newest stable | From | Behind | |")
    print("|---|---|---|---|---|---|---|")
    for r in sorted(rows, key=order):
        note = "**has to change**" if r in red else exceptions.get(r.name, "has to be current" if r.name in required else "")
        print(f"| {r.name} | {r.repo} | {r.pin} | {r.newest} | {r.day} | {r.said} | {note} |")
    return 3 if red else 0


if __name__ == "__main__":
    sys.exit(main())
