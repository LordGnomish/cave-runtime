#!/usr/bin/env python3
"""Writes into README.md which parts of the workspace the program starts.

    python3 scripts/parts.py            writes it
    python3 scripts/parts.py --check    ends with 1 when it is not up to date

It reads this in the code: what crates/ops/cave-runtime/src names is started, a
router that src/main.rs merges has paths on the port of the server, a crate that
the program depends on is in it, and `[[bin]]` or src/bin is a program of its
own. What a part was tried with is written below, next to the file that does so;
a file that is not there ends the script.
"""
import re
import sys
import tomllib
from pathlib import Path
from typing import NamedTuple

from crate_dirs import crate_dirs

REPO = Path(__file__).resolve().parents[1]
README = "README.md"
BEGIN = "<!-- written by scripts/parts.py, from here -->"
END = "<!-- to here -->"
SERVER = "cave-runtime"


class Part(NamedTuple):
    what: str
    crate: str
    starts: str  # A regular expression: cave-runtime starts it if it has this.
    where: str  # What to read when it does.
    tried_with: str
    in_file: str  # The test, below the repository.


PARTS = [
    Part("Portal and REST paths", "cave-portal", r"cave_portal::router", "port 8080, HTTP",
         "`curl` and `cavectl`, the lines of the quickstart", "scripts/quickstart_smoke.sh"),
    Part("etcd", "cave-etcd", r'serve\(\s*"cave-etcd"', "port 2379, TLS, with a cluster",
         "the Rust client `etcd-client`", "crates/ops/cave-runtime/src/cluster_tests/etcd_clients.rs"),
    Part("Kubernetes API", "cave-apiserver", r'serve\(\s*"cave-apiserver"', "port 6443, TLS, with a cluster",
         "answers recorded from a kube-apiserver 1.34.13",
         "crates/compute/cave-apiserver/tests/kubernetes_answers.rs"),
    Part("Copies on several nodes (Raft)", "cave-runtime", r"raft_driver::run_driver", "with a cluster of several nodes",
         "three nodes on one computer, one of them killed", "scripts/raft_3node_smoke.sh"),
    Part("Scheduler", "cave-scheduler", r"cave_scheduler::run\b", "with `--run-pods`, on Linux",
         "the same pods as kube-scheduler 1.38.0",
         "crates/compute/cave-scheduler/tests/compare_with_kubernetes.rs"),
    Part("Controllers", "cave-controller-manager", r"cave_controller_manager::run\b", "with `--run-pods`, on Linux",
         "the same manifests as kube-controller-manager 1.38.0",
         "crates/compute/cave-controller-manager/tests/compare_with_kubernetes.rs"),
    Part("Pods", "cave-kubelet", r"cave_kubelet::node::run\b", "with `--run-pods`, on Linux",
         "a kube-apiserver 1.38.0 and real containers", "crates/compute/cave-kubelet/tests/node_real.rs"),
    Part("Containers", "cave-cri", r"cave_kubelet::node::run\b", "with `--run-pods`, on Linux",
         "real containers", "crates/compute/cave-cri/tests/containers.rs"),
    Part("Pod network", "cave-net", r"cave_net::pod_network\b", "with `--run-pods`, on Linux",
         "network namespaces and nftables of Linux", "crates/networking/cave-net/tests/pod_network.rs"),
    Part("Addresses of services", "cave-kube-proxy", r"cave_kube_proxy::service_rules\b", "with `--run-pods`, on Linux",
         "network namespaces and nftables of Linux, a kube-apiserver 1.38.0",
         "crates/compute/cave-kube-proxy/tests/service_rules.rs"),
    Part("Names of services", "cave-dns", r"cave_dns::cluster\b", "with `--run-pods`, on Linux",
         "the questions of a pod, the same to CoreDNS", "crates/networking/cave-dns/tests/cluster_dns.rs"),
    Part("Kafka and Pulsar protocols", "cave-streams", r"cave_streams::(?:server|kafka_protocol)\b", "ports of their own",
         "tests of its own", "crates/data/cave-streams/tests/upstream_port.rs"),
    Part("MongoDB protocol", "cave-docdb", r"cave_docdb::server\b", "a port of its own",
         "tests of its own", "crates/data/cave-docdb/tests/integration.rs"),
    Part("PostgreSQL protocol", "cave-rdbms", r"cave_rdbms::server\b", "a port of its own",
         "tests of its own", "crates/data/cave-rdbms/tests/test_gap_close_edges.rs"),
    Part("Redis protocol", "cave-cache", r"cave_cache::server\b", "a port of its own",
         "tests of its own", "crates/data/cave-cache/tests/upstream_port.rs"),
]


class Wrong(Exception):
    """A name in this script is not one of the code any more."""


class Crate(NamedTuple):
    folder: Path
    depends_on: set  # Names of folders.
    programs: list


def crates(root):
    found, names = {}, {}
    for folder in crate_dirs(root):
        manifest = folder / "Cargo.toml"
        if manifest.is_file():
            found[folder.name] = (folder, tomllib.loads(manifest.read_text("utf-8")))
            names[found[folder.name][1]["package"]["name"]] = folder.name
    result = {}
    for name, (folder, manifest) in found.items():
        tables = [manifest, *manifest.get("target", {}).values()]
        needs = {names[key] for table in tables for key in table.get("dependencies", {}) if key in names}
        programs = {entry["name"] for entry in manifest.get("bin", [])}
        paths = {entry.get("path") for entry in manifest.get("bin", [])}
        programs |= {path.stem for path in (folder / "src/bin").glob("*.rs")
                     if f"src/bin/{path.name}" not in paths}
        result[name] = Crate(folder, needs, sorted(programs))
    return result


def in_program(found, program):
    """The crates that a program has in it."""
    seen, to_do = set(), [program]
    while to_do:
        name = to_do.pop()
        if name not in seen:
            seen.add(name)
            to_do += found[name].depends_on
    return seen


def code_of(folder):
    """The code of a crate without comments, tests in files of their own left out."""
    texts = []
    for path in sorted((folder / "src").rglob("*.rs")):
        if "tests" not in path.stem and not any(part.endswith("tests") for part in path.parts):
            texts.append(re.sub(r"^\s*//.*$", "", path.read_text("utf-8"), flags=re.M))
    return "\n".join(texts)


def listed(names):
    return ", ".join(f"`{name}`" for name in sorted(names))


def text(root, parts=PARTS):
    found = crates(root)
    server = found[SERVER]
    code = code_of(server.folder)
    main = (server.folder / "src/main.rs").read_text("utf-8")
    routed = {name.replace("_", "-") for name in re.findall(r"\.merge\(\s*(cave_\w+)::", main)}
    has = in_program(found, SERVER)
    rows = []
    for part in parts:
        if part.crate not in found:
            raise Wrong(f"there is no crate {part.crate}")
        if not (root / part.in_file).is_file():
            raise Wrong(f"{part.what}: {part.in_file} is not there")
        started = re.search(part.starts, code)
        state = part.where if started else "**not started yet**"
        if not started and part.crate in found[part.crate].programs:
            state += "; it is a program of its own"
        rows.append(f"| {part.what} | `{part.crate}` | {state} | [{part.tried_with}]({part.in_file}) |")
    others = {name: crate.programs for name, crate in found.items() if name not in has and crate.programs}
    alone = set(found).difference(has, *(in_program(found, name) for name in others))
    return "\n".join([
        "| Part | Crate | `cave-runtime` starts it | Tried with |",
        "|---|---|---|---|",
        *rows,
        "",
        f"**Paths on port 8080** come from {len(routed)} crates: {listed(routed)}.",
        "",
        f"**In the program, without paths of their own**, are {listed(has - routed - {SERVER})}.",
        "",
        "**Programs of their own** are " + ", ".join(
            f"{listed(programs)} (`{name}`)" if programs != [name] else f"`{name}`"
            for name, programs in sorted(others.items())) + ".",
        "",
        f"**Libraries only**, which no program of these has started, are {len(alone)} crates: {listed(alone)}.",
    ])


def written(root):
    readme = (root / README).read_text("utf-8")
    parts = re.split(f"^{re.escape(BEGIN)}$|^{re.escape(END)}$", readme, flags=re.M)
    if len(parts) != 3:
        raise Wrong(f"{README} has not the two lines between which the table is")
    return f"{parts[0]}{BEGIN}\n\n{text(root)}\n\n{END}{parts[2]}"


def main(root=REPO, arguments=()):
    try:
        new = written(root)
    except Wrong as error:
        print(error, file=sys.stderr)
        return 1
    if (root / README).read_text("utf-8") == new:
        return 0
    if "--check" in arguments:
        print(f"{README} is not up to date: run python3 scripts/parts.py", file=sys.stderr)
        return 1
    (root / README).write_text(new, "utf-8")
    print(f"wrote {README}")
    return 0


if __name__ == "__main__":
    sys.exit(main(arguments=sys.argv[1:]))
