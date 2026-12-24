# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""Writes down what Cilium shows to others, for `wire_faithful.rs`.

    git clone --filter=blob:none --no-checkout https://github.com/cilium/cilium
    python3 record.py cilium v1.20.6

reads the source at that tag and writes `values.txt` beside this file, one
value in a line: the metrics of the agent with their kinds, the reserved
identities, and the reasons for a drop as Hubble names them.
"""

import pathlib
import re
import subprocess
import sys

checkout, tag = sys.argv[1:]


def source(path):
    command = ["git", "-C", checkout, "show", f"{tag}:{path}"]
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout


def metrics():
    text = source("pkg/metrics/metrics.go")
    names = dict(re.findall(r'(?m)^\s*(\w+)\s*=\s*"([^"]*)"', text))
    # A parameter of NewLoggingHook's metric, which the agent calls with this.
    names["namespace"] = names["CiliumAgentNamespace"]
    names["Namespace"] = names["CiliumAgentNamespace"]

    def value(parts):
        return "".join(
            p.strip().strip('"') if '"' in p else names[p.strip()]
            for p in parts.split("+")
        )

    for kind, body in re.findall(
        r"metric\.New\w+\(metric\.(\w+)Opts\{(.*?)\n\t*\}", text, re.S
    ):
        fields = dict(re.findall(r"\b(Namespace|Subsystem|Name):\s*(.+),", body))
        given = [fields.get(f) for f in ("Namespace", "Subsystem", "Name")]
        yield "_".join(value(g) for g in given if g), kind.lower()


def identities():
    numbers = dict(
        re.findall(
            r"(Identity\w+ID)\s+Identity\s*=\s*(\d+)",
            source("pkg/datapath/types/types_generated.go"),
        )
    )
    labels = dict(re.findall(r'(IDName\w+)\s*=\s*"([^"]+)"', source("pkg/labels/labels.go")))
    text = source("pkg/identity/numericidentity.go")
    given = dict(re.findall(r"(\w+)\s*=\s*NumericIdentity\(datapath\.(\w+)\)", text))
    for name, label in re.findall(r"(\w*Identity\w+):\s+(?:labels\.)?([\w\"]+),", text):
        if name in given and (label in labels or label.startswith('"')):
            yield numbers[given[name]], labels.get(label, label.strip('"'))


def drops():
    text = source("api/v1/flow/flow.proto")
    body = re.search(r"enum DropReason \{(.*?)\n\}", text, re.S)[1]
    for name, number in re.findall(r"(?m)^\s*(\w+)\s*=\s*(\d+)", body):
        yield number, name


lines = [f"# cilium/cilium {tag} (Apache-2.0), written by record.py"]
lines += [f"metric {name} {kind}" for name, kind in sorted(set(metrics()))]
lines += [f"identity {n} {name}" for n, name in sorted(identities(), key=lambda i: int(i[0]))]
lines += [f"drop {n} {name}" for n, name in sorted(drops(), key=lambda d: int(d[0]))]
target = pathlib.Path(__file__).with_name("values.txt")
target.write_text("\n".join(lines) + "\n")
