"""scripts/check-spdx.sh: every part of the project says AGPL-3.0-or-later."""
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_crate_dirs import REPO, SCRIPTS, write

HEADER = "// SPDX-License-Identifier: AGPL-3.0-or-later\n"


class LicenceLine(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        (self.root / "scripts").mkdir()
        shutil.copy(SCRIPTS / "check-spdx.sh", self.root / "scripts")
        write(self.root, "Cargo.toml", '[workspace.package]\nlicense = "AGPL-3.0-or-later"\n')
        write(self.root, "crates/ops/cave-a/src/lib.rs", HEADER)
        write(self.root, "crates/ops/cave-a/Cargo.toml",
              '[package]\nlicense.workspace = true\n\n[package.metadata.upstream]\nlicense = "Apache-2.0"\n')
        write(self.root, "crates/ops/cave-a/README.md",
              "# a\n\n- upstream (License: Apache-2.0)\n\n## License\n\nAGPL-3.0-or-later (matches workspace policy).\n")
        write(self.root, "tools/b/README.md", "# b\n\nNothing about it.\n")

    def run_it(self):
        return subprocess.run(["bash", str(self.root / "scripts/check-spdx.sh")], capture_output=True, text=True)

    def refuses(self, name, text):
        old = (self.root / name).read_text()
        write(self.root, name, text)
        result = self.run_it()
        self.assertEqual(result.returncode, 1, text)
        self.assertIn(name, result.stderr)
        write(self.root, name, old)

    def test_a_right_tree_passes(self):
        result = self.run_it()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_a_file_without_the_header_is_refused(self):
        self.refuses("crates/ops/cave-a/src/lib.rs", "// SPDX-License-Identifier: Apache-2.0\n")

    def test_a_readme_with_another_licence_is_refused(self):
        for text in (
            "## License\n\nApache-2.0 (matches workspace policy).\n",
            "## License\nThis project is licensed under the Apache License.\n",
            "## Licence\n\nMIT\n",
            "## License\n",
            "## License\n\n## See also\n\nAGPL-3.0-or-later\n",
        ):
            with self.subTest(text=text):
                self.refuses("crates/ops/cave-a/README.md", text)

    def test_a_manifest_with_another_licence_is_refused(self):
        self.refuses("crates/ops/cave-a/Cargo.toml", '[package]\nlicense = "Apache-2.0"\n')
        self.refuses("Cargo.toml", '[workspace.package]\nlicense = "MIT"\n')

    def test_the_licence_is_that_of_the_repository(self):
        self.assertIn("GNU AFFERO GENERAL PUBLIC LICENSE", (REPO / "LICENSE").read_text()[:200])


if __name__ == "__main__":
    unittest.main()
