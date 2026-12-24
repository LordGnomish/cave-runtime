#!/usr/bin/env python3
"""Writes the dashboards and the alerts of the server.

    python3 observability/generate.py            writes the files
    python3 observability/generate.py --check    says which are not up to date

PARTS below is the source: a dashboard and a group of alerts for each part of
the program that measures something. `metrics.txt` has every name that the
program has, with its type and its labels; a test of cave-runtime
(`src/metrics/tests.rs`) makes it from the program, and compares every
expression here with it. So a part comes in here when it measures something, and
not before.
"""

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
RUNBOOK = (
    "https://github.com/LordGnomish/cave-runtime/blob/main/docs/runbook/11-numbers-and-alerts.md"
)

# The name of the job in the configuration of Prometheus, for the alerts. On a
# dashboard one can pick another.
JOB = "cave-runtime"


def panel(title, unit, queries, about):
    return {"title": title, "unit": unit, "queries": queries, "about": about}


def alert(name, expression, wait, severity, summary, description):
    return {
        "name": name,
        "expression": expression,
        "wait": wait,
        "severity": severity,
        "summary": summary,
        "description": description,
    }


def quantile(q, by):
    """How long it takes at the front door, for all but 1 - q of the requests."""
    rate = 'rate(cave_http_request_duration_seconds_bucket{job="$job"}[$__rate_interval])'
    return f"histogram_quantile({q}, sum by ({by}) ({rate}))"


PARTS = {
    "cave-runtime": {
        "title": "Cave / server",
        "about": "The front door and the process",
        "panels": [
            panel(
                "Requests by route",
                "reqps",
                [
                    (
                        "topk(10, sum by (method, route) "
                        '(rate(cave_http_requests_total{job="$job"}[$__rate_interval])))',
                        "{{method}} {{route}}",
                    )
                ],
                "The ten routes with the most requests. `refused` is what the front door has not "
                "let in, `none` is where there is no route.",
            ),
            panel(
                "Errors by route",
                "reqps",
                [
                    (
                        "topk(10, sum by (method, route, code) (rate("
                        'cave_http_requests_total{job="$job",code=~"5..|499"}[$__rate_interval])))',
                        "{{code}} {{method}} {{route}}",
                    )
                ],
                "Answers with 5xx, and 499: the client has gone before there was an answer.",
            ),
            panel(
                "Requests that are not let in",
                "reqps",
                [
                    (
                        "sum by (code) (rate(cave_http_requests_total"
                        '{job="$job",route="refused"}[$__rate_interval]))',
                        "{{code}}",
                    )
                ],
                "401 is no token, or one that does not count; 403 is one whose roles are not enough.",
            ),
            panel(
                "Time to the answer",
                "s",
                [(quantile(q, "le"), name) for q, name in [(0.5, "p50"), (0.95, "p95"), (0.99, "p99")]],
                "From a request to the beginning of its answer. Times above 10 s are shown as 10 s.",
            ),
            panel(
                "The slowest routes",
                "s",
                [(f"topk(10, {quantile(0.99, 'route, le')})", "{{route}}")],
                "The time to the answer for 99 of 100 requests.",
            ),
            panel(
                "Requests without an answer yet",
                "short",
                [('cave_http_requests_in_flight{job="$job"}', "{{instance}}")],
                "",
            ),
            panel(
                "Processor",
                "short",
                [('rate(process_cpu_seconds_total{job="$job"}[$__rate_interval])', "{{instance}}")],
                "1 is one processor in full use.",
            ),
            panel(
                "Memory",
                "bytes",
                [('process_resident_memory_bytes{job="$job"}', "{{instance}}")],
                "What the process has in the memory of the computer.",
            ),
            panel(
                "Open files",
                "short",
                [
                    ('process_open_fds{job="$job"}', "{{instance}}"),
                    ('process_max_fds{job="$job"}', "{{instance}}: most"),
                ],
                "Connections count, too.",
            ),
            panel(
                "Tasks",
                "short",
                [('cave_runtime_tasks{job="$job"}', "{{instance}}")],
                "What runs side by side in the program, at least one for each connection.",
            ),
            panel(
                "Time since the start",
                "s",
                [('time() - process_start_time_seconds{job="$job"}', "{{instance}}")],
                "",
            ),
            panel(
                "Servers by version",
                "short",
                [('count by (version) (cave_runtime_build_info{job="$job"})', "{{version}}")],
                "",
            ),
        ],
        "alerts": [
            alert(
                "CaveServerDown",
                f'up{{job="{JOB}"}} == 0',
                "2m",
                "critical",
                "{{ $labels.instance }} does not answer",
                "Prometheus gets no numbers from it.",
            ),
            alert(
                "CaveServerRestarts",
                f'changes(process_start_time_seconds{{job="{JOB}"}}[1h]) >= 3',
                "0m",
                "warning",
                "{{ $labels.instance }} starts again and again",
                "It has started {{ $value }} times within an hour.",
            ),
            alert(
                "CaveServerErrors",
                f'sum by (instance) (rate(cave_http_requests_total{{job="{JOB}",code=~"5.."}}[10m]))\n'
                f'  / sum by (instance) (rate(cave_http_requests_total{{job="{JOB}"}}[10m])) > 0.05',
                "10m",
                "warning",
                "{{ $labels.instance }} answers with errors",
                "{{ $value | humanizePercentage }} of the requests get 5xx.",
            ),
            alert(
                "CaveServerSlow",
                "histogram_quantile(0.99, sum by (instance, le) "
                f'(rate(cave_http_request_duration_seconds_bucket{{job="{JOB}"}}[10m]))) > 5',
                "10m",
                "warning",
                "{{ $labels.instance }} is slow",
                "One request of 100 waits for {{ $value | humanizeDuration }} or longer.",
            ),
            alert(
                "CaveServerOpenFiles",
                f'process_open_fds{{job="{JOB}"}} / process_max_fds{{job="{JOB}"}} > 0.8',
                "10m",
                "warning",
                "{{ $labels.instance }} has almost as many open files as it may",
                "It uses {{ $value | humanizePercentage }} of its limit.",
            ),
        ],
    },
    "cave-auth": {
        "title": "Cave / sign-ins",
        "about": "The people of the server, and who signs in",
        "panels": [
            panel(
                "Names and passwords by result",
                "reqps",
                [
                    (
                        "sum by (result) (rate(cave_password_checks_total"
                        '{job="$job"}[$__rate_interval]))',
                        "{{result}}",
                    )
                ],
                "`too_many` got 429: so many came at once that nobody has looked at them.",
            ),
            panel(
                "Sessions",
                "short",
                [('cave_sessions{job="$job"}', "{{instance}} {{kind}}")],
                "",
            ),
            panel(
                "People",
                "short",
                [('cave_people{job="$job"}', "{{instance}}")],
                "Disabled ones, too.",
            ),
            panel(
                "Whether people can sign in",
                "short",
                [('cave_people_readable{job="$job"}', "{{instance}}")],
                "0: the server has no people, or cannot trust or read its file.",
            ),
        ],
        "alerts": [
            alert(
                "CaveNobodySignsIn",
                f'cave_people_readable{{job="{JOB}"}} == 0',
                "5m",
                "critical",
                "Nobody can sign in at {{ $labels.instance }}",
                "The server does not have its people. Programs with a token go on.",
            ),
            alert(
                "CaveWrongPasswords",
                "sum by (instance) (rate(cave_password_checks_total"
                f'{{job="{JOB}",result="wrong"}}[5m])) > 1',
                "5m",
                "warning",
                "Many wrong passwords come to {{ $labels.instance }}",
                "{{ $value | humanize }} come in a second. The server forgets one in a second, so "
                "soon everybody waits for the sign-in.",
            ),
        ],
    },
}


def dashboard(name, part):
    source = {"type": "prometheus", "uid": "${DS_PROMETHEUS}"}
    panels = []
    for index, wanted in enumerate(part["panels"]):
        targets = [
            {
                "datasource": source,
                "expr": expression,
                "legendFormat": legend,
                "refId": chr(ord("A") + number),
            }
            for number, (expression, legend) in enumerate(wanted["queries"])
        ]
        panels.append(
            {
                "id": index + 1,
                "title": wanted["title"],
                "description": wanted["about"],
                "type": "timeseries",
                "datasource": source,
                "gridPos": {"x": index % 2 * 12, "y": index // 2 * 8, "w": 12, "h": 8},
                "targets": targets,
                "fieldConfig": {"defaults": {"unit": wanted["unit"], "min": 0}, "overrides": []},
                "options": {"legend": {"showLegend": True}},
            }
        )
    variables = [
        {"name": "DS_PROMETHEUS", "label": "Prometheus", "type": "datasource", "query": "prometheus"},
        {
            "name": "job",
            "label": "Job",
            "type": "query",
            "datasource": source,
            "query": "label_values(cave_runtime_build_info, job)",
            "current": {"text": JOB, "value": JOB},
            "refresh": 2,
        },
    ]
    return {
        "title": part["title"],
        "uid": name,
        "description": part["about"],
        "tags": ["cave"],
        "timezone": "browser",
        "schemaVersion": 39,
        "version": 1,
        "refresh": "30s",
        "time": {"from": "now-1h", "to": "now"},
        "templating": {"list": variables},
        "panels": panels,
        "annotations": {"list": []},
        "editable": True,
        "graphTooltip": 1,
    }


def alerts(name, part):
    # A string of JSON is one of YAML, too.
    quoted = lambda text: json.dumps(text, ensure_ascii=False)
    lines = [
        "# Written by observability/generate.py. What to do is in",
        "# docs/runbook/11-numbers-and-alerts.md.",
        "groups:",
        f"  - name: {name}",
        "    rules:",
    ]
    for rule in part["alerts"]:
        lines += [f"      - alert: {rule['name']}", "        expr: |-"]
        lines += [f"          {line}" for line in rule["expression"].split("\n")]
        lines += [
            f"        for: {rule['wait']}",
            "        labels:",
            f"          severity: {rule['severity']}",
            "        annotations:",
            f"          summary: {quoted(rule['summary'])}",
            f"          description: {quoted(rule['description'])}",
            f"          runbook_url: {RUNBOOK}#{rule['name'].lower()}",
        ]
    return "\n".join(lines) + "\n"


def files():
    """Every file there has to be, with what is in it."""
    found = {}
    for name, part in PARTS.items():
        text = json.dumps(dashboard(name, part), indent=2, ensure_ascii=False)
        found[ROOT / "dashboards" / f"{name}.json"] = text + "\n"
        found[ROOT / "alerts" / f"{name}.yml"] = alerts(name, part)
    return found


def not_up_to_date():
    wanted = files()
    there = {*ROOT.glob("dashboards/*"), *ROOT.glob("alerts/*")}
    wrong = there - wanted.keys()
    for file, text in wanted.items():
        if file not in there or file.read_text(encoding="utf-8") != text:
            wrong.add(file)
    return sorted(wrong)


def main():
    wrong = not_up_to_date()
    if "--check" in sys.argv[1:]:
        for file in wrong:
            print(f"{file.relative_to(ROOT.parent)} is not up to date")
        sys.exit(bool(wrong))
    wanted = files()
    for file in wrong:
        if file in wanted:
            file.parent.mkdir(exist_ok=True)
            file.write_text(wanted[file], encoding="utf-8")
        else:
            file.unlink()
    print(f"{len(wanted)} files, {len(wrong)} changed")


if __name__ == "__main__":
    main()
