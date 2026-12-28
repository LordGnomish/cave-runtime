# Dashboards and alerts

What the server says about itself at `/metrics`, and what to make of it.

| File | What it is |
| --- | --- |
| `metrics.txt` | every name that the program has: type, labels, meaning. Made from the program by the test `every_name_is_in_the_list` of cave-runtime |
| `originals/` | the names of the originals, read from programs that ran; a test compares ours with them |
| `generate.py` | the source of the two folders |
| `dashboards/<crate>.json` | a dashboard for Grafana 10 or newer |
| `alerts/<crate>.yml` | a group of rules for Prometheus |

A part of the program has its files here when it measures something, and not
before. How Prometheus gets the numbers and what to do about an alert is in
[docs/runbook/11-numbers-and-alerts.md](../docs/runbook/11-numbers-and-alerts.md);
the decisions are in
[ADR-RUNTIME-METRICS-001](../docs/adr/ADR-RUNTIME-METRICS-001.md).

## A change

1. A new number in the program: `CAVE_WRITE_METRICS=1 cargo test -p cave-runtime
   every_name_is_in_the_list` writes `metrics.txt`. Look at the difference.
2. A panel or an alert: change `PARTS` in `generate.py`, and run
   `python3 observability/generate.py`. An alert needs a section in the runbook.
3. `cargo test -p cave-runtime metrics` compares all of them, and
   `python3 -m unittest discover -s scripts/tests` says whether the files are
   those of the generator.
