"""There is one library for TLS in the program, and it is rustls.

A second one comes in through a feature of a dependency, and what one crate
asks for, all of them get.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import tomllib
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
OTHERS = {"native-tls", "tokio-native-tls", "hyper-tls", "openssl", "openssl-sys", "boring"}
# One reads files and git, and one starts a container.
WITHOUT_CONNECTIONS = {"cave-tdd-check", "cave-cri-monitor"}


class OneTls(unittest.TestCase):
    def test_no_other_library_is_in_the_lock_file(self):
        locked = tomllib.loads((REPO / "Cargo.lock").read_text())["package"]
        self.assertIn("rustls", {one["name"] for one in locked})
        self.assertEqual({one["name"] for one in locked} & OTHERS, set())

    def test_nothing_installs_openssl_for_the_build(self):
        for name in ("Dockerfile", ".github/workflows/release.yml"):
            text = (REPO / name).read_text()
            for package in ("libssl", "openssl"):
                self.assertNotIn(package, text, name)

    def test_every_program_with_connections_installs_the_provider(self):
        # Without one of the process, reqwest takes another.
        checked = set()
        for manifest in REPO.glob("crates/*/*/Cargo.toml"):
            crate = manifest.parent
            for program in [crate / "src/main.rs", *crate.glob("src/bin/*.rs")]:
                if program.stem in WITHOUT_CONNECTIONS or not program.exists():
                    continue
                needs = tomllib.loads(manifest.read_text()).get("dependencies", {})
                if {"reqwest", "kube"} & set(needs):
                    self.assertIn("cave_core::tls::install();", program.read_text(), program.name)
                    checked.add(program)
        self.assertGreater(len(checked), 8)


if __name__ == "__main__":
    unittest.main()
