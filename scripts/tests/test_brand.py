"""The brand rule of docs/oss-launch-metadata.md: no emoji in what people read,
and no names of cloud companies in the papers. Who has the copyright of a
ported file is no brand: the line stays as its project writes it."""
import re
import unittest

from test_crate_dirs import REPO

PAPERS = ("README.md", "NOTICE", "CONTRIBUTING.md")
EMOJI = re.compile("[\U0001f000-\U0001faff\u2600-\u27bf\u23e9-\u23fa\u231a\u231b\u2b50\u2b55\ufe0f]")
# The name of a project may have one in it: microsoft/presidio.
COMPANIES = re.compile(r"^(?!\s*Copyright ).*(?:\b(?:Amazon|AWS|Azure\w*|Google Cloud|GCP|Hetzner|Alibaba|Oracle)\b|\bMicrosoft (?!Presidio))")
# What the server and its helpers write for people. The pages of the
# administrator and the first page are not in the list yet.
WRITERS = (
    "crates/observability/cave-alerts/src/receivers.rs",
    "crates/observability/cave-dashboard/src/renderer.rs",
    "crates/ops/cave-runbook/src/templates.rs",
    "crates/ops/cave-runtime-tracker/src/registry.rs",
    "crates/ops/cave-runtime-tracker/src/report.rs",
)


class Brand(unittest.TestCase):
    def check(self, names, pattern):
        for name in names:
            for number, line in enumerate((REPO / name).read_text("utf-8").splitlines(), 1):
                with self.subTest(place=f"{name}:{number}"):
                    self.assertIsNone(pattern.search(line), line)

    def test_no_emoji(self):
        self.check(PAPERS + WRITERS, EMOJI)

    def test_no_names_of_cloud_companies(self):
        self.check(PAPERS, COMPANIES)

    def test_the_line_of_a_copyright_is_no_brand(self):
        self.assertIsNone(COMPANIES.search("      Copyright 2017-2020 Amazon.com, Inc. or its affiliates."))
        for line in ("It runs on Amazon.", "  - Azure", "The Copyright of Oracle", "Microsoft Teams"):
            self.assertIsNotNone(COMPANIES.search(line), line)


if __name__ == "__main__":
    unittest.main()
