"""scripts/pins.py compares the pinned versions with the newest stable ones.

Run from the root of the repository:

    python3 -m unittest discover -s scripts/tests
"""
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "pins.py"
WORKFLOW = REPO / ".github" / "workflows" / "upstream-tracker.yml"
TODAY = "2026-12-23"


def script():
    spec = importlib.util.spec_from_file_location("pins", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    sys.modules["pins"] = module
    spec.loader.exec_module(module)
    return module


def release(tag, day, **more):
    return {"tag_name": tag, "published_at": f"{day}T10:00:00Z", "prerelease": False, "draft": False, **more}


class GitHub:
    """Answers with what it is given for a path, and with 404 otherwise."""

    def __init__(self, answers):
        outer = self
        self.asked = []

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                path = self.path.split("?")[0]
                outer.asked.append(path)
                answer = answers.get(path)
                if answer is None and re.fullmatch("/repos/[^/]+/[^/]+", path):
                    answer = {"full_name": path.removeprefix("/repos/"), "archived": False}
                if answer == "cut":
                    # The connection ends without a word.
                    self.close_connection = True
                    return
                self.send_response(200 if answer is not None else 404)
                self.end_headers()
                self.wfile.write(json.dumps(answer if answer is not None else {"message": "Not Found"}).encode())

            def log_message(self, *_):
                pass

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    @property
    def url(self):
        return f"http://127.0.0.1:{self.server.server_port}"

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class Pins(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def crate(self, name, pin, repo="example/project"):
        path = self.root / "crates" / "area" / name / "parity.manifest.toml"
        path.parent.mkdir(parents=True, exist_ok=True)
        org, repo = repo.split("/")
        path.write_text(f'[upstream]\norg = "{org}"\nrepo = "{repo}"\nversion = "{pin}"\n')

    def run_script(self, answers, rules="", *options):
        github = GitHub(answers)
        self.addCleanup(github.close)
        (self.root / "pins.toml").write_text(rules)
        env = {**os.environ, "GITHUB_API_URL": github.url, "GITHUB_TOKEN": ""}
        command = [sys.executable, SCRIPT, "--root", self.root, "--rules", self.root / "pins.toml", "--today", TODAY]
        result = subprocess.run([*map(str, command), *options], env=env, capture_output=True, text=True)
        self.asked = github.asked
        return result

    REQUIRED = '[[required]]\ncrate = "cave-a"\nreason = "the server runs it"\n'

    def releases(self, *found, repo="example/project"):
        return {f"/repos/{repo}/releases": list(found)}

    def test_a_crate_that_is_behind_is_in_the_table(self):
        self.crate("cave-a", "v1.2.0")
        result = self.run_script(self.releases(release("v1.4.1", "2026-12-20"), release("v1.3.0", "2026-11-01")))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertRegex(result.stdout, r"\| cave-a \| example/project \| v1\.2\.0 \| v1\.4\.1 \| 2026-12-20 \| 2 minor")

    def test_a_required_one_is_red_after_two_weeks(self):
        self.crate("cave-a", "v1.2.0")
        # The time counts from the first newer minor version, not from the newest.
        old = self.releases(release("v1.4.1", "2026-12-20"), release("v1.3.0", "2026-11-01"))
        self.assertEqual(self.run_script(old, self.REQUIRED).returncode, 3)
        self.assertEqual(self.run_script(old).returncode, 0)
        young = self.releases(release("v1.3.0", "2026-12-10"), release("v1.2.0", "2026-01-01"))
        self.assertEqual(self.run_script(young, self.REQUIRED).returncode, 0)
        patch = self.releases(release("v1.2.9", "2026-01-10"))
        self.assertEqual(self.run_script(patch, self.REQUIRED).returncode, 0)

    def test_what_is_not_a_stable_version_is_not_the_newest(self):
        self.crate("cave-a", "v1.2.0")
        found = [
            release("sdk/v2.75.0", "2026-12-01"),
            release("helm-chart-3.0.0", "2026-12-01"),
            release("v1-end-of-support", "2026-12-01"),
            release("v2.0.0-rc.1", "2026-12-01"),
            release("v3.0.0", "2026-12-01", prerelease=True),
            release("v4.0.0", "2026-12-01", draft=True),
            release("v1.2.0", "2026-01-01"),
        ]
        result = self.run_script(self.releases(*found), self.REQUIRED)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertRegex(result.stdout, r"\| v1\.2\.0 \| v1\.2\.0 \| 2026-01-01 \| current")

    def test_a_version_has_as_many_parts_as_the_pin(self):
        self.crate("cave-a", "v1.14.3")
        found = self.releases(release("v1.15.0", "2026-10-01"), release("v011", "2017-09-10"), release("v2", "2026-10-02"))
        self.assertRegex(self.run_script(found).stdout, r"\| v1\.15\.0 \| 2026-10-01 \| 1 minor, since 2026-10-01 \|")

    def test_what_has_the_name_of_the_project_is_the_project_or_a_chart(self):
        self.crate("cave-a", "v0.7.6")
        # The project goes on beside it: this is something else, such as a chart.
        chart = [release("v0.8.2", "2026-12-01"), release("project-1.8.9", "2025-07-24"), release("v0.7.6", "2025-01-01")]
        self.assertRegex(self.run_script(self.releases(*chart)).stdout, r"\| v0\.8\.2 \| 2026-12-01 \| 1 minor")
        # The same where there are only tags.
        answers = {
            "/repos/example/project/releases": [],
            "/repos/example/project/tags": [{"name": r["tag_name"], "commit": {"sha": r["tag_name"]}} for r in chart],
        }
        for r in chart:
            commit = {"commit": {"committer": {"date": r["published_at"]}}}
            answers[f"/repos/example/project/commits/{r['tag_name']}"] = commit
        self.assertRegex(self.run_script(answers).stdout, r"\| v0\.8\.2 \| 2026-12-01 \| 1 minor")
        # It has taken the place of the old form, after some time with both.
        both = [release("project/v0.8.1", "2026-10-01"), release("v0.8.2", "2026-11-01")]
        renamed = [release("project/v0.9.0", "2026-12-01"), *both, release("v0.7.6", "2025-01-01")]
        self.assertRegex(self.run_script(self.releases(*renamed)).stdout, r"\| project/v0\.9\.0 \| 2026-12-01 \| 2 minor")

    def test_a_date_is_behind_by_days(self):
        self.crate("cave-a", "release-20260520.0")
        self.crate("cave-b", "RELEASE.2025-04-22T22-12-26Z", "example/other")
        answers = self.releases(release("release-20260601.0", "2026-06-02"))
        answers |= self.releases(release("RELEASE.2025-05-02T17-29-55Z", "2025-05-03"), repo="example/other")
        result = self.run_script(answers)
        self.assertRegex(result.stdout, r"cave-a .*\| 12 days, since 2026-06-02 \|")
        self.assertRegex(result.stdout, r"cave-b .*\| 10 days, since 2025-05-03 \|")

    def test_a_pin_that_is_newer_than_every_release_is_not_current(self):
        self.crate("cave-a", "v1.5.0")
        result = self.run_script(self.releases(release("v1.4.0", "2026-11-01")), self.REQUIRED)
        self.assertEqual(result.returncode, 3)
        self.assertIn("ours is newer than every release", result.stdout)

    def test_a_list_that_does_not_reach_our_version_says_so(self):
        self.crate("cave-a", "v1.2.0")
        found = [release(f"v1.{n}.0", "2026-11-01") for n in range(10, 110)]
        self.assertIn("since 2026-11-01 or before", self.run_script(self.releases(*found)).stdout)

    def test_a_pin_that_is_twice_in_a_manifest_has_one_row(self):
        self.crate("cave-a", "v1.2.0")
        path = self.root / "crates/area/cave-a/parity.manifest.toml"
        path.write_text(path.read_text().replace("[upstream]", "[[upstreams]]") * 2)
        self.assertEqual(self.run_script(self.releases(release("v1.2.0", "2026-11-01"))).stdout.count("| cave-a |"), 1)

    def test_tags_are_asked_for_where_there_are_no_releases(self):
        self.crate("cave-a", "4.2.0")
        day = {"commit": {"committer": {"date": "2026-09-01T00:00:00Z"}}}
        answers = {
            "/repos/example/project/releases": [],
            "/repos/example/project/tags": [
                {"name": name, "commit": {"sha": name.replace(".", "")}} for name in ("4.4.0-rc1", "4.3.1", "4.3.0", "4.2.0")
            ],
            "/repos/example/project/commits/431": day,
            "/repos/example/project/commits/430": day,
        }
        result = self.run_script(answers, self.REQUIRED)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertRegex(result.stdout, r"\| 4\.2\.0 \| 4\.3\.1 \| 2026-09-01 \| 1 minor")

    def test_what_cannot_be_asked_is_named(self):
        self.crate("cave-a", "v1.2.0")
        self.crate("cave-b", "main", "example/other")
        answers = self.releases(release("v9.0.0", "2026-01-01"), repo="example/other")
        result = self.run_script(answers)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertRegex(result.stdout, r"\| cave-a \|.*not asked.*404")
        self.assertRegex(result.stdout, r"\| cave-b \| example/other \| main \|.*no version is pinned")
        # Nobody knows whether it is current.
        self.assertEqual(self.run_script(answers, self.REQUIRED).returncode, 3)

    def test_an_exception_has_a_reason_and_an_end(self):
        self.crate("cave-a", "v1.2.0")
        found = self.releases(release("v1.4.1", "2026-11-20"))
        rule = self.REQUIRED + '[[exception]]\ncrate = "cave-a"\nreason = "waits for the owner"\nuntil = 2027-01-31\n'
        result = self.run_script(found, rule)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("waits for the owner", result.stdout)
        self.assertEqual(self.run_script(found, rule.replace("2027-01-31", "2026-12-22")).returncode, 3)
        self.assertEqual(self.run_script(found, rule.replace("until = 2027-01-31\n", "")).returncode, 2)

    def test_a_required_crate_that_is_not_there_is_an_error(self):
        self.crate("cave-b", "v1.0.0")
        self.assertEqual(self.run_script({}, self.REQUIRED).returncode, 2)

    def test_a_version_in_a_source_file_is_compared_too(self):
        (self.root / "src.rs").write_text('const VERSION: &str = "v1.2.0";\n')
        rule = '[[constant]]\nname = "the API server says"\nfile = "src.rs"\n'
        rule += 'pattern = \'VERSION: &str = "(.*)"\'\nrepo = "example/project"\nreason = "clients ask it"\n'
        found = self.releases(release("v1.4.0", "2026-11-01"))
        result = self.run_script(found, rule)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertRegex(result.stdout, r"the API server says \| example/project \| v1\.2\.0 \| v1\.4\.0")
        self.assertEqual(self.run_script(found, rule.replace("VERSION:", "OTHER:")).returncode, 2)

    def test_a_repository_is_asked_once(self):
        self.crate("cave-a", "v1.2.0")
        self.crate("cave-b", "v1.2.0")
        self.run_script(self.releases(release("v1.2.0", "2026-11-01")))
        self.assertEqual(self.asked, ["/repos/example/project", "/repos/example/project/releases"])

    def test_a_connection_that_is_cut_has_a_row(self):
        self.crate("cave-a", "v1.2.0")
        self.crate("cave-b", "v1.2.0", "example/other")
        answers = {"/repos/example/project/releases": "cut"} | self.releases(
            release("v1.2.0", "2026-11-01"), repo="example/other"
        )
        result = self.run_script(answers, self.REQUIRED)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertRegex(result.stdout, r"\| cave-a \|.*not asked")
        self.assertRegex(result.stdout, r"\| cave-b \|.*\| current")

    def test_a_project_that_has_ended_or_moved_says_so(self):
        self.crate("cave-a", "v1.2.0")
        self.crate("cave-b", "v1.2.0", "example/other")
        answers = self.releases(release("v1.2.0", "2026-01-01"))
        answers |= self.releases(release("v1.2.0", "2026-01-01"), repo="example/other")
        answers["/repos/example/project"] = {"full_name": "example/project", "archived": True}
        answers["/repos/example/other"] = {"full_name": "example/renamed", "archived": False}
        result = self.run_script(answers)
        self.assertRegex(result.stdout, r"\| cave-a \|.*\| current; the project is archived")
        self.assertRegex(result.stdout, r"\| cave-b \|.*\| current; the project is now example/renamed")

    def test_a_younger_release_of_another_form_is_said(self):
        self.crate("cave-a", "v1.2.0.Final")
        found = [release("v1.9.0", "2026-12-01"), release("v1.2.0.Final", "2026-01-01"), release("sdk/v3.0.0", "2025-01-01")]
        self.assertIn("current; younger, of another form: v1.9.0 of 2026-12-01", self.run_script(self.releases(*found)).stdout)
        same = [release("v1.9.0", "2025-12-01"), release("v1.2.0.Final", "2026-01-01")]
        self.assertNotIn("another form", self.run_script(self.releases(*same)).stdout)

    def test_every_upstream_of_the_repository_has_a_row(self):
        expected = set()
        for path in REPO.glob("crates/*/*/parity.manifest.toml"):
            for value in tomllib.loads(path.read_text()).values():
                for table in value if isinstance(value, list) else [value]:
                    if isinstance(table, dict) and {"org", "repo", "version"} <= table.keys():
                        expected.add((path.parent.name, f"{table['org']}/{table['repo']}", table["version"]))
        pins = script()
        found = set(pins.pins(REPO))
        self.assertEqual({row for row in expected if row[1] != pins.OWN} - found, set())
        self.assertIn("opencontainers/runc", {repo for _, repo, _ in found})

    def test_the_project_itself_is_not_an_upstream(self):
        self.crate("cave-a", "v0.1.0", "LordGnomish/cave-runtime")
        self.assertNotIn("cave-a", self.run_script({}).stdout)
        self.assertEqual(self.asked, [])


class Versions(unittest.TestCase):
    def test_the_forms_that_our_upstreams_have(self):
        pins = script()
        for pin, repo, newest, others in (
            ("knative-v1.22.0", "knative/serving", "knative-v1.24.2", ["v0.1.0"]),
            ("v3.5.0.Final", "debezium/debezium-server", "v3.6.0.Final", ["v3.7.0.CR1"]),
            ("RELEASE.2025-04-22T22-12-26Z", "minio/minio", "RELEASE.2025-10-15T17-29-55Z", []),
            ("RELEASE.2025-04-22", "minio/minio", "RELEASE.2025-10-15T17-29-55Z", []),
            ("release-20260520.0", "google/gvisor", "release-20261223.0", ["pod-1"]),
            ("16.0", "postgres/postgres", "REL_18_1", ["REL_19_BETA1"]),
            ("v1.0.0", "n8n-io/n8n", "n8n@2.3.0", ["n8n@2.4.0-beta.1"]),
            ("v22.0.0", "keycloak/keycloak", "26.8.4", ["nightly"]),
            ("k8saudit-0.7.0", "falcosecurity/plugins", "k8saudit-0.9.1", ["json-0.8.0"]),
        ):
            with self.subTest(pin=pin):
                tags = [pin, newest, *others]
                self.assertEqual(max((v[0], t) for t in tags if (v := pins.version(t, pin, repo)))[1], newest)


class Rules(unittest.TestCase):
    def test_the_rules_of_the_repository_can_be_read(self):
        rules = tomllib.loads((REPO / "scripts" / "pins.toml").read_text())
        names = {rule["crate"] for rule in rules["required"]}
        self.assertGreaterEqual(names, {"cave-apiserver", "cave-kubelet", "cave-etcd", "cave-cri", "cave-net"})
        for rule in [*rules["required"], *rules["constant"], *rules.get("exception", [])]:
            self.assertGreater(len(rule["reason"]), 10, rule)
        for rule in rules["constant"]:
            self.assertRegex((REPO / rule["file"]).read_text(), rule["pattern"])

    def test_the_workflow_runs_it_once_a_day(self):
        text = WORKFLOW.read_text()
        self.assertEqual(re.findall(r'cron: ["\'](.*)["\']', text), ["17 5 * * *"])
        self.assertIn("scripts/pins.py", text)
        self.assertNotIn(".ci-cache", text)
        # What Python ends with after a mistake is not what a pin that is behind is.
        self.assertRegex(text, r'"\$code" -eq 3 \]')

    def test_the_programs_of_the_tests_are_compared_too(self):
        rules = tomllib.loads((REPO / "scripts/pins.toml").read_text())
        repos = {rule["repo"] for rule in rules["constant"] if rule["file"] == "scripts/test_programs.sh"}
        self.assertEqual(repos, {"kubernetes/kubernetes", "etcd-io/etcd", "coredns/coredns"})


if __name__ == "__main__":
    unittest.main()
