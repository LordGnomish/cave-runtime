import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = "scripts/clippy_known.py"


def msg(crate, kind, file, line, col, level="warning", code=True, primary=True, text=None):
    body = {
        "level": level,
        "message": text or f"{kind} {file}:{line}:{col}",
        "spans": [],
        "children": [],
    }
    if code:
        body["code"] = {"code": kind, "explanation": None}
    body["spans"].append({
        "file_name": file,
        "line_start": line,
        "column_start": col,
        "line_end": line,
        "column_end": col + 1,
        "is_primary": primary,
        "label": None,
        "text": [],
    })
    return {
        "reason": "compiler-message",
        "manifest_path": f"/work/{crate}/Cargo.toml",
        "message": body,
    }


def finish(ok=True):
    return {"reason": "build-finished", "success": ok}


def artifact():
    return {"reason": "compiler-artifact", "package_id": "p"}


def render_lines(*items):
    return "".join(json.dumps(item) + "\n" for item in items)


def parse_list(text):
    lines = text.splitlines()
    header = lines[:2]
    entries = {}
    crate = None
    for line in lines[2:]:
        if not line:
            continue
        if line.startswith("["):
            crate = line[1:-1]
            entries[crate] = {}
        else:
            key, value = line.split(" = ", 1)
            entries[crate][key.strip('"')] = int(value)
    return header, entries


def render_list(header, entries):
    out = header + [""]
    for crate in sorted(entries):
        out.append(f"[{crate}]")
        for kind in sorted(entries[crate]):
            out.append(f'"{kind}" = {entries[crate][kind]}')
        out.append("")
    return "\n".join(out).rstrip() + "\n"


class TestClippyKnown(unittest.TestCase):
    def invoke(self, repo, path, *args):
        env = os.environ.copy()
        env["HOME"] = str(repo / "home")
        return subprocess.run(
            [sys.executable, SCRIPT, str(path), *args],
            cwd=repo,
            env=env,
            text=True,
            capture_output=True,
        )

    def make_repo(self, messages, write=True):
        repo = Path(tempfile.mkdtemp(prefix="clippy-known-"))
        self.addCleanup(shutil.rmtree, repo, True)
        (repo / "scripts").mkdir()
        shutil.copy(ROOT / SCRIPT, repo / "scripts/clippy_known.py")
        (repo / "home").mkdir()
        path = repo / "messages.jsonl"
        path.write_text(render_lines(*messages))
        if write:
            self.invoke(repo, path, "--write")
        return repo, path

    def write_messages(self, path, *items):
        path.write_text(render_lines(*items))

    def text(self, proc):
        return proc.stdout + proc.stderr

    def clean(self, proc, places, crates):
        self.assertEqual(proc.returncode, 0)
        last = self.text(proc).strip().splitlines()[-1]
        self.assertEqual(last, f"{places} places in {crates} crates, all of them known")

    def red(self, proc, *needles):
        self.assertEqual(proc.returncode, 1)
        out = self.text(proc)
        self.assertNotIn("all of them known", out)
        for needle in needles:
            self.assertIn(needle, out)
        return out

    def git(self, repo, *args):
        env = os.environ.copy()
        env["HOME"] = str(repo / "home")
        base = [
            "git", "-C", str(repo),
            "-c", "user.name=t",
            "-c", "user.email=t@example.com",
            "-c", "commit.gpgsign=false",
        ]
        return subprocess.run(base + list(args), env=env, text=True, capture_output=True)

    def commit_base(self, repo, base_text):
        self.git(repo, "init", "-q")
        if base_text is None:
            (repo / "README").write_text("base\n")
            self.git(repo, "add", "README")
        else:
            (repo / "clippy-known.toml").write_text(base_text)
            self.git(repo, "add", "clippy-known.toml")
        self.git(repo, "commit", "-q", "-m", "base")

    def base_repo(self, msgs, base_entries):
        repo, path = self.make_repo(msgs)
        current = (repo / "clippy-known.toml").read_text()
        header, _ = parse_list(current)
        if base_entries is None:
            self.commit_base(repo, None)
        else:
            self.commit_base(repo, render_list(header, base_entries))
            (repo / "clippy-known.toml").write_text(current)
        return repo, path

    def test_same_numbers(self):
        msgs = [msg("a", "k", "f", 10, 3), msg("a", "j", "g", 11, 4), finish()]
        repo, path = self.make_repo(msgs)
        self.clean(self.invoke(repo, path), 2, 1)

    def test_places_counted_once(self):
        m = msg("a", "k", "f", 1, 1)
        repo, path = self.make_repo([m, m, msg("a", "k", "f", 1, 2), finish()])
        self.clean(self.invoke(repo, path), 2, 1)

    def test_more_places(self):
        known = [msg("a", "k", f"known{i}", 10, 10) for i in range(7)]
        repo, path = self.make_repo(known + [finish()])
        extra = [msg("a", "k", "f0", 20, 1), msg("a", "k", "f1", 21, 1)]
        self.write_messages(path, *known, *extra, finish())
        out = self.red(self.invoke(repo, path), "a", "k", "f0:20:1")
        self.assertRegex(out, r"(?<!\d)7(?!\d)")
        self.assertRegex(out, r"(?<!\d)9(?!\d)")

    def test_many_more_places(self):
        repo, path = self.make_repo([msg("a", "k", "f", 100, 1), finish()])
        found = [msg("a", "k", "f", 100 + i, 1) for i in range(26)]
        self.write_messages(path, *found, finish())
        out = self.red(self.invoke(repo, path), "a", "k")
        self.assertEqual(len(re.findall(r"f:\d+:\d+", out)), 20)
        self.assertIn("and 6 more", out)

    def test_fewer_places(self):
        two = [msg("a", "k", "f", 10, 1), msg("a", "k", "f", 11, 1)]
        repo, path = self.make_repo(two + [finish()])
        self.write_messages(path, two[0], finish())
        self.red(self.invoke(repo, path), "a", "k", '"k" = 1')

    def test_no_place_left(self):
        repo, path = self.make_repo([msg("a", "k", "f", 10, 1), finish()])
        self.write_messages(path, finish())
        self.red(self.invoke(repo, path), "a", "k")

    def test_unknown_crate_and_kind(self):
        repo, path = self.make_repo([msg("a", "k1", "f", 1, 1), finish()])
        self.write_messages(
            path,
            msg("a", "k1", "f", 1, 1),
            msg("a", "k2", "g", 2, 2),
            msg("b", "k1", "h", 3, 3),
            finish(),
        )
        self.red(self.invoke(repo, path), "b", "k2")

    def test_base(self):
        two = [msg("a", "k", "f", 10, 1), msg("a", "k", "f", 11, 1)]
        msgs2 = two + [finish()]
        with self.subTest(name="greater"):
            repo, path = self.base_repo(msgs2, {"a": {"k": 1}})
            self.red(self.invoke(repo, path, "--base", "HEAD"), "a", "k")
        with self.subTest(name="new_kind"):
            msgs = two + [msg("a", "j", "g", 12, 1), finish()]
            repo, path = self.base_repo(msgs, {"a": {"k": 2}})
            self.red(self.invoke(repo, path, "--base", "HEAD"), "j")
        with self.subTest(name="new_crate"):
            msgs = two + [msg("b", "k", "h", 13, 1), finish()]
            repo, path = self.base_repo(msgs, {"a": {"k": 2}})
            self.red(self.invoke(repo, path, "--base", "HEAD"), "b")
        with self.subTest(name="smaller"):
            repo, path = self.base_repo(msgs2, {"a": {"k": 3}})
            self.clean(self.invoke(repo, path, "--base", "HEAD"), 2, 1)
        with self.subTest(name="no_file_in_base"):
            repo, path = self.base_repo(msgs2, None)
            self.clean(self.invoke(repo, path, "--base", "HEAD"), 2, 1)
        with self.subTest(name="unknown_base"):
            repo, path = self.base_repo(msgs2, {"a": {"k": 2}})
            self.red(self.invoke(repo, path, "--base", "0" * 40))

    def test_incomplete(self):
        cases = [
            ("no_finish", render_lines(msg("a", "k", "f", 1, 1))),
            ("false", render_lines(msg("a", "k", "f", 1, 1), finish(False))),
            ("bad_json", "not json\n"),
            ("bad_json_first", "not json\n" + render_lines(msg("a", "k", "f", 1, 1), finish())),
            ("json_array", "[1, 2]\n"),
            ("empty", ""),
        ]
        for name, raw in cases:
            with self.subTest(name=name):
                repo, path = self.make_repo([msg("a", "k", "f", 1, 1), finish()])
                header, entries = parse_list((repo / "clippy-known.toml").read_text())
                entries["a"]["k"] = 5
                (repo / "clippy-known.toml").write_text(render_list(header, entries))
                path.write_text(raw)
                out = self.red(self.invoke(repo, path))
                self.assertNotIn("f:1:1", out)
                self.assertNotIn('"k" = 1', out)

    def test_code_and_primary(self):
        with self.subTest(name="warning_without_code"):
            repo, path = self.make_repo([finish()])
            self.write_messages(path, msg("a", "k", "f", 1, 1, code=False), finish())
            self.clean(self.invoke(repo, path), 0, 0)
        with self.subTest(name="error_without_code"):
            repo, path = self.make_repo([finish()])
            m = msg("a", "k", "f", 1, 1, level="error", code=False, text="compiler boom")
            self.write_messages(path, m, finish())
            self.red(self.invoke(repo, path), "compiler boom")
        with self.subTest(name="only_warnings_and_errors"):
            repo, path = self.make_repo([finish()])
            self.write_messages(path, msg("a", "k", "f", 1, 1, level="note"), msg("a", "k", "f", 1, 1, level="help"), finish())
            self.clean(self.invoke(repo, path), 0, 0)
        with self.subTest(name="the_primary_one_counts"):
            m = msg("a", "k", "f", 7, 1)
            m["message"]["spans"].insert(0, {**m["message"]["spans"][0], "line_start": 3, "is_primary": False})
            repo, path = self.make_repo([finish()])
            self.write_messages(path, m, finish())
            self.assertNotIn("f:3:1", self.red(self.invoke(repo, path), "f:7:1"))
        with self.subTest(name="no_primary_text"):
            m = msg("a", "k", "f", 1, 1, primary=False, text="no primary span")
            repo, path = self.make_repo([m, finish()])
            self.write_messages(path, m, m, finish())
            self.clean(self.invoke(repo, path), 1, 1)

    def test_other_lines_ignored(self):
        m = msg("a", "k", "f", 1, 1)
        repo, path = self.make_repo([m, finish()])
        self.write_messages(path, artifact(), m, artifact(), finish())
        self.clean(self.invoke(repo, path), 1, 1)

    def test_list_format(self):
        good = [msg("a", "k", "f", 1, 1), finish()]
        cases = [
            ("unsorted", '[b]\n"k" = 1\n\n[a]\n"k" = 1\n', "not canonical"),
            ("zero", '[a]\n"k" = 0\n', "bad count"),
            ("true", '[a]\n"k" = true\n', "bad count"),
            ("text_number", '[a]\n"k" = "1"\n', "bad count"),
            ("nothing", "[a]\n", "bad crate"),
            ("kind_twice", '[a]\n"k" = 1\n"k" = 2\n', "list: "),
        ]
        for name, body, why in cases:
            with self.subTest(name=name):
                repo, path = self.make_repo(good)
                header = "\n".join((repo / "clippy-known.toml").read_text().splitlines()[:2])
                (repo / "clippy-known.toml").write_text(f"{header}\n\n{body}")
                self.red(self.invoke(repo, path), why)
        for name, text in [("not_toml", "not toml\n"),
                           ("wrong_comment", '# wrong\n# comment\n\n[a]\n"k" = 1\n')]:
            with self.subTest(name=name):
                repo, path = self.make_repo(good)
                (repo / "clippy-known.toml").write_text(text)
                self.red(self.invoke(repo, path))

    def test_write(self):
        msgs = [msg("a", "k", "f", 1, 1), msg("b", "j", "g", 2, 2), finish()]
        repo, path = self.make_repo(msgs, write=False)
        self.assertFalse((repo / "clippy-known.toml").exists())
        self.assertEqual(self.invoke(repo, path, "--write").returncode, 0)
        first = (repo / "clippy-known.toml").read_bytes()
        self.clean(self.invoke(repo, path), 2, 2)
        self.assertEqual(self.invoke(repo, path, "--write").returncode, 0)
        self.assertEqual((repo / "clippy-known.toml").read_bytes(), first)
        for wrong in (msg("a", "k", "f", 1, 1, level="error", code=False, text="compiler boom"), finish(False)):
            self.write_messages(path, msg("c", "k", "f", 1, 1), wrong, *([] if wrong == finish(False) else [finish()]))
            self.assertEqual(self.invoke(repo, path, "--write").returncode, 1)
            self.assertEqual((repo / "clippy-known.toml").read_bytes(), first)

    def test_two_reasons(self):
        repo, path = self.make_repo([msg("a", "k", "f", 1, 1), msg("a", "k", "f", 2, 1), finish()])
        self.write_messages(path, msg("a", "k", "f", 1, 1), msg("b", "k", "g", 3, 3), finish())
        self.red(self.invoke(repo, path), "b", '"k" = 1')
