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
                "401 is no token, or one that does not count; 403 is one whose roles are not enough; "
                "303 leads a browser to the sign-in.",
            ),
            panel(
                "Requests that share a line of the log",
                "reqps",
                [
                    (
                        'rate(cave_log_lines_folded_total{job="$job"}[$__rate_interval])',
                        "{{instance}}",
                    )
                ],
                "Without a session, and like one of the last minute. The log has their number.",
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
    "cave-etcd": {
        "title": "Cave / the stores of a cluster",
        "about": "Raft, the logs and snapshots of etcd and of the apiserver, and their disk",
        "panels": [
            panel(
                "Has a leader",
                "short",
                [
                    ('etcd_server_has_leader{job="$job"}', "{{instance}}"),
                    ('etcd_server_is_leader{job="$job"}', "{{instance}} leads"),
                ],
                "1 is yes. Without a leader no key of etcd can be changed.",
            ),
            panel(
                "Changes of the leader",
                "short",
                [
                    (
                        'increase(etcd_server_leader_changes_seen_total{job="$job"}[$__rate_interval])',
                        "{{instance}}",
                    )
                ],
                "",
            ),
            panel(
                "Other nodes that are heard",
                "short",
                [('etcd_network_active_peers{job="$job"}', "{{instance}}: node {{Remote}}")],
                "1 is a node that has said within 5 s that it is there.",
            ),
            panel(
                "Proposals",
                "ops",
                [
                    (
                        'rate(etcd_server_proposals_committed_total{job="$job"}[$__rate_interval])',
                        "{{instance}} committed",
                    ),
                    (
                        'rate(etcd_server_proposals_applied_total{job="$job"}[$__rate_interval])',
                        "{{instance}} applied",
                    ),
                    (
                        'rate(etcd_server_proposals_failed_total{job="$job"}[$__rate_interval])',
                        "{{instance}} failed",
                    ),
                    ('etcd_server_proposals_pending{job="$job"}', "{{instance}} pending"),
                ],
                "Every change of etcd is a proposal in a cluster of several nodes.",
            ),
            panel(
                "Time until a proposal is applied",
                "s",
                [
                    (
                        "histogram_quantile(0.99, sum by (instance, le) (rate("
                        'cave_raft_commit_duration_seconds_bucket{job="$job"}[$__rate_interval])))',
                        "{{instance}} p99",
                    )
                ],
                "",
            ),
            panel(
                "Term of Raft",
                "short",
                [('cave_raft_term{job="$job"}', "{{instance}}")],
                "It is one more for each election.",
            ),
            panel(
                "Time until a change is on the disk",
                "s",
                [
                    (
                        "histogram_quantile(0.99, sum by (instance, le) (rate("
                        'etcd_disk_wal_fsync_duration_seconds_bucket{job="$job"}'
                        "[$__rate_interval])))",
                        "{{instance}} etcd p99",
                    ),
                    (
                        "histogram_quantile(0.99, sum by (instance, le) (rate("
                        'cave_apiserver_log_fsync_duration_seconds_bucket{job="$job"}'
                        "[$__rate_interval])))",
                        "{{instance}} apiserver p99",
                    ),
                ],
                "Longer than 10 ms on a good disk means that something else uses it, too.",
            ),
            panel(
                "Written to the log of etcd",
                "Bps",
                [
                    (
                        'rate(etcd_disk_wal_write_bytes_total{job="$job"}[$__rate_interval])',
                        "{{instance}}",
                    )
                ],
                "",
            ),
            panel(
                "Size of the files",
                "bytes",
                [('cave_store_file_size_bytes{job="$job"}', "{{instance}} {{file}}")],
                "The logs have every change since the cluster was made.",
            ),
            panel(
                "Room on the disk",
                "bytes",
                [
                    ('cave_data_folder_free_bytes{job="$job"}', "{{instance}} free"),
                    ('cave_data_folder_size_bytes{job="$job"}', "{{instance}} size"),
                ],
                "The disk of the data folder.",
            ),
            panel(
                "Age of the snapshots",
                "s",
                [
                    (
                        "time() - cave_store_file_modified_timestamp_seconds"
                        '{job="$job",file=~".+/snapshot.+"}',
                        "{{instance}} {{file}}",
                    )
                ],
                "One is written every minute.",
            ),
            panel(
                "Calls of etcd",
                "reqps",
                [
                    (
                        "sum by (grpc_method) "
                        '(rate(grpc_server_handled_total{job="$job"}[$__rate_interval]))',
                        "{{grpc_method}}",
                    )
                ],
                "Over gRPC, as etcdctl and kube-apiserver ask.",
            ),
            panel(
                "Calls of etcd that failed",
                "reqps",
                [
                    (
                        "sum by (grpc_method, grpc_code) (rate("
                        'grpc_server_handled_total{job="$job",grpc_code!~"OK|Canceled"}'
                        "[$__rate_interval]))",
                        "{{grpc_code}} {{grpc_method}}",
                    )
                ],
                "",
            ),
            panel(
                "Changes in etcd",
                "ops",
                [
                    ('rate(etcd_mvcc_put_total{job="$job"}[$__rate_interval])', "{{instance}} put"),
                    (
                        'rate(etcd_mvcc_delete_total{job="$job"}[$__rate_interval])',
                        "{{instance}} delete",
                    ),
                    ('rate(etcd_mvcc_txn_total{job="$job"}[$__rate_interval])', "{{instance}} txn"),
                ],
                "",
            ),
            panel(
                "Keys and history of etcd",
                "bytes",
                [('etcd_mvcc_db_total_size_in_bytes{job="$job"}', "{{instance}}")],
                "In memory. A compaction makes it smaller.",
            ),
            panel(
                "Leases of etcd",
                "ops",
                [
                    (
                        f'rate(etcd_debugging_{name}_total{{job="$job"}}[$__rate_interval])',
                        "{{instance}} " + what,
                    )
                    for name, what in [
                        ("lease_granted", "granted"),
                        ("lease_renewed", "renewed"),
                        ("lease_revoked", "revoked"),
                        ("server_lease_expired", "expired"),
                    ]
                ],
                "An expired lease is revoked, too. Its keys are gone with it.",
            ),
            panel(
                "Watches of etcd",
                "short",
                [('etcd_debugging_mvcc_watcher_total{job="$job"}', "{{instance}}")],
                "",
            ),
            panel(
                "Revisions that a watch lags behind",
                "short",
                [('cave_etcd_watch_lag_revisions{job="$job"}', "{{instance}}")],
                "Of the slowest client. It is 0 when all have everything.",
            ),
            panel(
                "Time until a certificate ends",
                "s",
                [
                    (
                        'cave_certificate_expiration_timestamp_seconds{job="$job"} - time()',
                        "{{instance}} {{certificate}}",
                    )
                ],
                "",
            ),
        ],
        "alerts": [
            alert(
                "CaveNoLeader",
                f'etcd_server_has_leader{{job="{JOB}"}} == 0',
                "1m",
                "critical",
                "{{ $labels.instance }} has no leader",
                "No key of etcd can be changed there.",
            ),
            alert(
                "CaveNoMajority",
                f'(sum by (job, instance) (etcd_network_active_peers{{job="{JOB}"}}) + 1)\n'
                f'  <= (count by (job, instance) (etcd_network_active_peers{{job="{JOB}"}}) + 1) / 2',
                "1m",
                "critical",
                "{{ $labels.instance }} hears less than half of the cluster",
                "Nodes that are there, itself included: {{ $value }}. No change of etcd is carried out.",
            ),
            alert(
                "CaveRaftStopped",
                f'cave_raft_driver_up{{job="{JOB}"}} == 0',
                "1m",
                "critical",
                "{{ $labels.instance }} takes no part in Raft any more",
                "It asks for no votes and leads nobody, until the server starts again.",
            ),
            alert(
                "CaveLeaderChanges",
                f'increase(etcd_server_leader_changes_seen_total{{job="{JOB}"}}[15m]) >= 4',
                "5m",
                "warning",
                "The leader changes again and again",
                "{{ $labels.instance }} has seen {{ $value }} changes within 15 minutes.",
            ),
            alert(
                "CaveNodeGone",
                f'etcd_network_active_peers{{job="{JOB}"}} == 0',
                "1m",
                "warning",
                "{{ $labels.instance }} does not hear node {{ $labels.Remote }}",
                "With more than half of the nodes gone there is no leader any more.",
            ),
            alert(
                "CaveProposalsFail",
                f'increase(etcd_server_proposals_failed_total{{job="{JOB}"}}[15m]) > 5',
                "0m",
                "warning",
                "{{ $labels.instance }} cannot carry out changes",
                "{{ $value }} have failed within 15 minutes.",
            ),
            alert(
                "CaveStoreNotWritten",
                f'increase(cave_store_write_failures_total{{job="{JOB}"}}[10m]) > 0',
                "0m",
                "critical",
                "{{ $labels.instance }} cannot write what changes in {{ $labels.store }}",
                "It has it in memory, and in the next snapshot if that can be written.",
            ),
            alert(
                "CaveDiskSlow",
                "histogram_quantile(0.99, sum by (instance, le) "
                f'(rate(etcd_disk_wal_fsync_duration_seconds_bucket{{job="{JOB}"}}[5m]))) > 0.5',
                "10m",
                "warning",
                "The disk of {{ $labels.instance }} is slow",
                "One change of 100 takes {{ $value }} s or longer until it is on the disk.",
            ),
            alert(
                "CaveDiskAlmostFull",
                f'cave_data_folder_free_bytes{{job="{JOB}"}} / cave_data_folder_size_bytes{{job="{JOB}"}} < 0.1',
                "5m",
                "warning",
                "The disk of {{ $labels.instance }} is almost full",
                "{{ $value | humanizePercentage }} of it is free.",
            ),
            alert(
                "CaveSnapshotOld",
                f'time() - cave_store_file_modified_timestamp_seconds{{job="{JOB}",file=~".+/snapshot.+"}} > 600',
                "0m",
                "warning",
                "{{ $labels.instance }} writes no snapshots",
                "{{ $labels.file }} is {{ $value | humanizeDuration }} old.",
            ),
            alert(
                "CaveSnapshotMissing",
                "\n  or\n".join(
                    f'(cave_data_folder_size_bytes{{job="{JOB}"}} unless on (job, instance)\n'
                    f'  cave_store_file_size_bytes{{job="{JOB}",file="{file}"}})'
                    for file in ["etcd/snapshot.bin", "apiserver/snapshot.json"]
                ),
                "10m",
                "warning",
                "{{ $labels.instance }} has no snapshot of one of its stores",
                "Its data folder does not have both snapshots.",
            ),
            alert(
                "CaveWatchLags",
                f'min_over_time(cave_etcd_watch_lag_revisions{{job="{JOB}"}}[10m]) > 1000',
                "0m",
                "warning",
                "A client of {{ $labels.instance }} does not keep up with its watch",
                "It has been {{ $value }} revisions behind or more for ten minutes.",
            ),
            alert(
                "CaveCertificateEnds",
                f'cave_certificate_expiration_timestamp_seconds{{job="{JOB}"}} - time() < 21 * 24 * 3600',
                "1h",
                "warning",
                "The certificate {{ $labels.certificate }} of {{ $labels.instance }} ends soon",
                "It ends in {{ $value | humanizeDuration }}.",
            ),
        ],
    },
    "cave-node": {
        "title": "Cave / the pods of one computer",
        "about": "What runs in the server with --run-pods; without it there is nothing here",
        "panels": [
            panel(
                "Parts that are ready",
                "short",
                [('cave_part_ready{job="$job"}', "{{instance}} {{part}}")],
                "1 is yes. The log says why one is not.",
            ),
            panel(
                "Starts of the parts",
                "short",
                [('increase(cave_part_starts_total{job="$job"}[1h])', "{{instance}} {{part}}")],
                "Within an hour. A part that ends starts again by itself.",
            ),
            panel(
                "Warnings of the pod network",
                "short",
                [('cave_pod_network_warnings{job="$job"}', "{{instance}}")],
                "Looked at every half a minute. The log says each one once.",
            ),
        ],
        "alerts": [
            alert(
                "CavePartNotReady",
                f'cave_part_ready{{job="{JOB}"}} == 0',
                "10m",
                "critical",
                "{{ $labels.part }} of {{ $labels.instance }} is not ready",
                "Pods, services or names there are not as the cluster says.",
            ),
            alert(
                "CavePartRestarts",
                f'increase(cave_part_starts_total{{job="{JOB}"}}[1h]) > 4',
                "0m",
                "warning",
                "{{ $labels.part }} of {{ $labels.instance }} ends again and again",
                "It has started {{ $value | humanize }} times within an hour.",
            ),
            alert(
                "CavePodNetworkTrouble",
                f'cave_pod_network_warnings{{job="{JOB}"}} > 0',
                "15m",
                "warning",
                "The pod network of {{ $labels.instance }} has trouble",
                "Things that are wrong: {{ $value }}. The log says which.",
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
