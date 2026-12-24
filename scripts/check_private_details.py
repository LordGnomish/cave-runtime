#!/usr/bin/env python3
"""No file of the repository says how one computer is set up, or whom to write to privately.

Two patterns, over every text file that git knows:

1. a home folder with the name of an account in it, below `/Users` or `/home`.
   Write `$HOME`, a relative path or a setting. A name that stands for any
   account (ANY_ACCOUNT) is an example and may stay.
2. an e-mail address that is not one of the project, not a noreply address and
   not an example. The project's own are in SECURITY.md. An example is best at
   `example.com`; the domains that the tests use already are in EXAMPLES.

Not looked at: AUTHORS, where people give their address themselves, and the
decision records, which are changed by the owner of the repository only.

    python3 scripts/check_private_details.py

Says file and line of what it finds, not the text, and then ends with 1.
"""
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]

NOT_LOOKED_AT = re.compile(r"AUTHORS$|docs/adr/")

ANY_ACCOUNT = {"user", "username", "you", "me", "x", "runner"}

PROJECT = {"cave-runtime.dev", "cave-runtime.org", "caveplatform.dev"}

# Names that nobody can register (RFC 2606, RFC 6761) or that are inside only.
RESERVED = ("example", "test", "invalid", "localhost", "local")

EXAMPLES = {
    "a.com", "acme.com", "acme.io", "b.com", "b.org", "bad.realm", "cave.dev",
    "corp.com", "corp.io", "e.com", "email.com", "ex.com",
    "evil.test.attacker.com", "example.com.evil", "mycompany.com", "other.io",
    "other.org", "partner.io", "platform.cave", "proj.iam", "t.com",
    "techcorp.com", "tenant1.cave", "test.com", "twenty.co.uk", "twenty.dev",
    "x.com", "x.io", "y.io",
    # Not a person: the name of a certificate format, and mailing lists.
    "openssh.com", "lists.debian.org", "lists.ubuntu.com",
}

HOME = re.compile(r"(?<![\w$}.-])/(?:Users|home)/([A-Za-z0-9_][\w.-]*)")
MAIL = re.compile(r"([A-Za-z0-9._%+-]+)@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})")
# `postgres://name:password@host` has the form of an address and is none.
LOGIN_OF_A_URL = re.compile(r"://[^\s/@\"'<>]*$")


def is_example(domain):
    domain = domain.lower()
    if domain.rsplit(".", 1)[-1] in RESERVED:
        return True
    known = PROJECT | EXAMPLES | {"example.com", "example.org", "example.net"}
    return any(domain == d or domain.endswith("." + d) for d in known)


def findings_in(text):
    """(number of the line, what it is) for each finding."""
    found = []
    for number, line in enumerate(text.splitlines(), 1):
        for match in HOME.finditer(line):
            if match[1].rstrip(".").lower() not in ANY_ACCOUNT:
                found.append((number, "a home folder with the name of an account"))
        for match in MAIL.finditer(line):
            local, domain = match.groups()
            if local.lower() in ("noreply", "no-reply") or is_example(domain):
                continue
            if LOGIN_OF_A_URL.search(line[: match.start()]):
                continue
            found.append((number, "an e-mail address that is not the project's"))
    return found


def files(root):
    listed = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z"], check=True, capture_output=True
    ).stdout.decode("utf-8")
    return [f for f in listed.split("\0") if f and not NOT_LOOKED_AT.match(f)]


def check(root):
    found = []
    for name in files(root):
        path = root / name
        if path.is_symlink() or not path.is_file():
            continue
        data = path.read_bytes()
        if b"\0" in data:
            continue
        found += [(name, *f) for f in findings_in(data.decode("utf-8", "replace"))]
    return found


def main(root=REPO):
    found = check(root)
    for name, number, what in found:
        print(f"{name}:{number}: {what}", file=sys.stderr)
    if found:
        print(
            "\nWrite $HOME, a relative path or a setting in place of a home folder,\n"
            "and an address at example.com or the project's (SECURITY.md) in place\n"
            "of a person's. scripts/check_private_details.py says what is allowed.",
            file=sys.stderr,
        )
        return 1
    print("no home folder and no address of a person in the files of the repository")
    return 0


if __name__ == "__main__":
    sys.exit(main())
