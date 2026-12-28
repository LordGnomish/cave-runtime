"""scripts/parts.py says what the program starts, from the code."""
import contextlib
import io
import tempfile
import unittest
from pathlib import Path

from test_crate_dirs import REPO, load, write

parts = load("parts")


def manifest(name, needs=(), more=""):
    lines = "".join(f'{need} = {{ path = "../{need}" }}\n' for need in needs)
    return f'[package]\nname = "{name}"\n\n[dependencies]\nserde = "1"\n{lines}{more}'


class Text(unittest.TestCase):
    PARTS = [
        parts.Part("Queue", "cave-q", r"cave_q::server\b", "port 1", "a client", "crates/ops/cave-q/tests/a.rs"),
        parts.Part("Node", "cave-n", r"cave_n::run\b", "on Linux", "real pods", "crates/ops/cave-q/tests/a.rs"),
    ]

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        for name, needs, more in (
            ("cave-runtime", ["cave-q", "cave-n", "cave-lib"], ""),
            ("cave-q", ["cave-deep"], ""),
            ("cave-deep", [], ""),
            ("cave-n", [], ""),
            ("cave-lib", [], ""),
            ("cave-tool", ["cave-of-tool"], '\n[[bin]]\nname = "tool"\npath = "src/bin/tool.rs"\n'),
            ("cave-of-tool", [], ""),
            ("cave-alone", [], ""),
        ):
            write(self.root, f"crates/ops/{name}/Cargo.toml", manifest(name, needs, more))
        write(self.root, "crates/ops/cave-tool/src/bin/tool.rs")
        write(self.root, "crates/ops/cave-n/src/bin/cave-n.rs")
        write(self.root, "crates/ops/cave-q/tests/a.rs")
        self.main("let app = Router::new()\n    .merge(cave_q::router(state))\n    .merge(cave_n::router());")

    def main(self, code):
        write(self.root, "crates/ops/cave-runtime/src/main.rs", code)

    def text(self):
        return parts.text(self.root, self.PARTS)

    def test_a_router_is_no_start(self):
        text = self.text()
        self.assertIn("| Queue | `cave-q` | **not started yet** | [a client](crates/ops/cave-q/tests/a.rs) |", text)
        self.assertIn("| Node | `cave-n` | **not started yet**; it is a program of its own |", text)

    def test_what_the_server_names_is_started(self):
        self.main("cave_q::server::run().await;\n// cave_n::run()\n")
        text = self.text()
        self.assertIn("| Queue | `cave-q` | port 1 |", text)
        self.assertIn("| Node | `cave-n` | **not started yet**", text, "a comment starts nothing")

    def test_a_test_of_the_server_starts_nothing(self):
        write(self.root, "crates/ops/cave-runtime/src/node_tests.rs", "cave_q::server::run();")
        write(self.root, "crates/ops/cave-runtime/src/more_tests/a.rs", "cave_q::server::run();")
        self.assertIn("| Queue | `cave-q` | **not started yet**", self.text())

    def test_every_crate_is_in_one_place(self):
        text = self.text()
        self.assertIn("come from 2 crates: `cave-n`, `cave-q`.", text)
        self.assertIn("without paths of their own**, are `cave-deep`, `cave-lib`.", text)
        self.assertIn("**Programs of their own** are `tool` (`cave-tool`).", text)
        self.assertIn("are 1 crates: `cave-alone`.", text)

    def test_a_name_that_is_gone_ends_it(self):
        (self.root / "crates/ops/cave-q/tests/a.rs").unlink()
        with self.assertRaisesRegex(parts.Wrong, "tests/a.rs is not there"):
            self.text()
        with self.assertRaisesRegex(parts.Wrong, "no crate cave-none"):
            parts.text(self.root, [parts.Part("x", "cave-none", "x", "", "", "")])


class Repository(unittest.TestCase):
    def test_the_readme_is_up_to_date(self):
        said = io.StringIO()
        with contextlib.redirect_stderr(said):
            self.assertEqual(parts.main(REPO, ["--check"]), 0, said.getvalue())

    def test_the_two_ports_of_a_cluster_are_started(self):
        text = parts.text(REPO)
        self.assertIn("| etcd | `cave-etcd` | port 2379", text)
        self.assertIn("| Kubernetes API | `cave-apiserver` | port 6443", text)


if __name__ == "__main__":
    unittest.main()
