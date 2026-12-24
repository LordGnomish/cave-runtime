#!/usr/bin/env python3
"""Makes the list of the names that an original has, from its own /metrics.

    curl -s http://127.0.0.1:2379/metrics | observability/originals/read.py > etcd-3.7.5.txt

A line is `name | type | labels | bounds of the buckets`. The test
`a_name_of_an_original_means_the_same` of cave-runtime compares the names of the
program with these lists. An original shows only what has happened, so use it a
little before: the first line of a list says what was done.
"""

import re
import sys


def main():
    found, name = {}, ""
    for line in sys.stdin.read().splitlines():
        if line.startswith("# TYPE "):
            _, _, name, kind = line.split(" ")
            found[name] = (kind, set(), [])
        elif line and not line.startswith("#"):
            series, labels = re.match(r"([\w:]+)(?:\{(.*)\})?", line).groups()
            labels = dict(re.findall(r'(\w+)="((?:[^"\\]|\\.)*)"', labels or ""))
            bound = labels.pop("le", None)
            _, names, bounds = found[name]
            names.update(labels)
            if series.endswith("_bucket") and bound not in bounds:
                bounds.append(bound)
    for name, (kind, labels, bounds) in sorted(found.items()):
        if not name.startswith(("go_", "process_", "promhttp_")):
            print(f"{name} | {kind} | {','.join(sorted(labels))} | {','.join(bounds)}".rstrip())


if __name__ == "__main__":
    main()
