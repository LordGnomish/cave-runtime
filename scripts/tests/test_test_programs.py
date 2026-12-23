"""scripts/test_programs.sh fetches the programs that some tests compare with.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "test_programs.sh"
PINNED = REPO / "crates/networking/cave-dns/tests/cluster_support/programs.rs"


class Programs(unittest.TestCase):
    def test_the_sums_are_those_that_the_tests_have(self):
        script = SCRIPT.read_text()
        releases = re.findall(r'url: "([^"]+)",\s+digest: "([0-9a-f]{64})"', re.sub(r"///.*", "", PINNED.read_text()))
        self.assertEqual(len(releases), 3)
        for url, digest in releases:
            with self.subTest(url=url):
                self.assertRegex(script, rf"{digest} +{re.escape(url)}")

    def run_with(self, content, folder):
        """With another curl, which gives `content` for every address."""
        folder = Path(folder)
        (folder / "bin").mkdir(exist_ok=True)
        (folder / "answer").write_bytes(content)
        curl = folder / "bin" / "curl"
        curl.write_text(f'#!/bin/sh\nfor to; do :; done\necho x >>"{folder}/asked"\ncat "{folder}/answer" >"$to"\n')
        curl.chmod(0o755)
        env = {**os.environ, "PATH": f"{folder / 'bin'}:{os.environ['PATH']}"}
        return subprocess.run([SCRIPT, folder / "out"], env=env, capture_output=True, text=True)

    def test_a_file_with_another_sum_is_not_kept(self):
        with tempfile.TemporaryDirectory() as folder:
            result = self.run_with(b"something else", folder)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("is not the file it should be", result.stderr)
            self.assertEqual([p.name for p in (Path(folder) / "out").iterdir()], [])

    def test_what_is_there_is_not_fetched_again(self):
        with tempfile.TemporaryDirectory() as folder:
            out = Path(folder) / "out"
            out.mkdir()
            names = re.findall(r"^fetch (\S+)", SCRIPT.read_text(), re.M)
            self.assertEqual(len(names), 6)
            for name in names:
                (out / name).write_text("#!/bin/sh\n")
            result = self.run_with(b"", folder)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse((Path(folder) / "asked").exists())
            for name in ("kube-apiserver", "kube-scheduler", "kube-controller-manager", "etcd"):
                self.assertTrue((out / name).exists(), name)


if __name__ == "__main__":
    unittest.main()
