# ADR-RUNTIME-METRICS-001: one address for the numbers of the program

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** cave-runtime, `observability/`, and every crate that measures
something the server shows

**Related:** [ADR-RUNTIME-AUTH-INTERFACE-001](ADR-RUNTIME-AUTH-INTERFACE-001.md)

## Context

Gate 7 of the Charter asks for observability with everything a user can see
([README.md](../../README.md#charter-v2-8-gates-per-crate)). Until now the
server had no `/metrics`. `observability/` had 90 dashboards and 720 alerts,
all from one template, and it says of itself that the panels light up when the
runtime starts to produce the series. None did: no alert could ever fire, and
most of the names, such as `etcd_server_total`, are also not those of the
originals.

Several crates measure something already with `prometheus-client`, each in a
registry of its own that the server does not show.

## Decision

1. **The server answers `GET /metrics`** on its own port with the numbers of
   everything that runs in the process, in the text format of Prometheus 0.0.4,
   and in OpenMetrics 1.0 for a client that prefers it.
2. **The ports of a cluster have `/metrics` as the originals have it:** 2379
   shows what etcd shows, and 6443 what kube-apiserver shows, each with the
   numbers of the process.
3. **Who may read it.** On the port of the server it is the administrator of the
   platform. On 6443 it is whoever has the right `get` on the path `/metrics`,
   and on 2379 whoever may use etcd. Nobody reads it without saying who they
   are.
4. **A part of the program hands out its numbers with one function,**
   `register(&mut Registry)` or a method of that name, with the `Registry` of
   `prometheus-client`. What it counts it keeps in the types of that library;
   what it knows anyway (a revision, a size) it reads when somebody asks, in a
   `Collector`. It starts no port of its own for this. The function belongs to
   the public interface of the crate, and adding one needs a line in the
   changelog of the crate and no record of its own.
5. **Names.** Where an original has a number for the same thing, the name, the
   type, the labels, the unit and the buckets are those of its newest stable
   release, and the source names the file and the release. A number that means
   something else gets another name, which begins with `cave_`. A label of an
   original that the program cannot fill is left out.
6. **Nothing is made up.** What is not measured has no series, and no zero in
   its place.
7. **The number of series has a limit that the source names.** A label has
   values from a fixed set, or from the program itself, such as the pattern of a
   route; never a path, a key, or the name of an object. Names of people, tenants
   and tokens are in no label, also where an original has them.
8. **`observability/metrics.txt` is the list of all names,** with type, labels
   and meaning. A test makes it from the running program and fails when the two
   differ. Another one fails when a dashboard or an alert asks for a name or a
   label that is not in the list, or when an alert has no section in the
   [runbook](../runbook/11-numbers-and-alerts.md).
9. **A dashboard and a group of alerts come with the numbers they are about,** in
   the same pull request. The 180 files from the template go.

## Rationale

`prometheus-client` is the library of the Prometheus project for Rust and in the
workspace already. Release 0.26.0 is the first that writes the format of
Prometheus itself; earlier ones write OpenMetrics only.

The names of the originals are what dashboards and alerts that people have ask
for. The template had one shape for all parts, and no part has that shape.

## Alternatives considered

- **Each crate hands out plain numbers, and cave-runtime names them.** Then a
  histogram needs a type of its own, and the name of a number is far from what
  it counts.
- **The crate `metrics` with a global recorder.** Whoever counts needs no
  handle, but two servers in one process, as in the tests, share their numbers.
- **`/metrics` for everybody, as etcd has it without certificates.** It says
  which routes are used and how much, so it is for those who run the platform.
- **Keep the 180 files, and let the program follow them.** Then it would measure
  requests in crates that get none, and count tenants by name.

## Consequences

### Positive

- An alert that is in the repository can fire, and says what to do.
- A changed name is seen in the pull request that changes it.

### Negative / accepted cost

- Most crates have no dashboard and no alerts now, and the page
  `/admin/compliance` says so.
- `prometheus-client` 0.26 adds `_total` to the name of a counter itself. The
  counters of cave-ha, cave-mesh, cave-gateway, cave-portal-api and
  cave-crossplane that ended with `_total_total` lose one of the two.
- Prometheus needs a token for the port of the server. The one for this computer
  is in a file that it can read; a Prometheus elsewhere needs one of an
  administrator, because no role is only for the numbers.
- The numbers of the process are from `/proc`, so on macOS there are only its
  version and its tasks.

### Open questions

- For the owner: should there be a role that may read the numbers and nothing
  else?

## Affected crates

- `cave-runtime`: the new module `metrics`.
- `cave-ha`, `cave-mesh`, `cave-gateway`, `cave-portal-api`, `cave-crossplane`:
  the names of counters.
- `cave-etcd`, `cave-apiserver`, `cave-kubelet`, `cave-scheduler`,
  `cave-controller-manager`, `cave-dns`, `cave-kube-proxy`, `cave-net`: a
  function each, as point 4 says, when their numbers come in.

## Charter v2 gate impact

- Gate 7: "observability" is a number in `metrics.txt`, and a dashboard or an
  alert that asks for it.

## Migration / rollout

One pull request for each part: the front door and the process with this record,
then the store and Raft, etcd and the apiserver, and what runs pods and the
network. A page in the portal and a command of `cavectl` read the same numbers
once the first page of the portal has no invented ones any more.

## Looked at again

- when an original renames or removes one of its numbers that is in the list;
- when a part of the program becomes a process of its own;
- before v1.0 in any case.

## Links

- [Prometheus exposition formats](https://prometheus.io/docs/instrumenting/exposition_formats/),
  [OpenMetrics 1.0](https://prometheus.io/docs/specs/om/open_metrics_spec/)
- [`process_collector.go`](https://github.com/prometheus/client_golang/blob/v1.25.0/prometheus/process_collector.go)
  of client_golang v1.25.0
