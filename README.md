# Cave Runtime

[![License: AGPL v3+](https://img.shields.io/badge/License-AGPL_v3+-blue.svg)](LICENSE)
[![Rust: 1.95+](https://img.shields.io/badge/Rust-1.95+-orange.svg)](https://www.rust-lang.org/)
[![Charter: v2 8-gate](https://img.shields.io/badge/Charter-v2_8--gate-green.svg)](#charter-v2-8-gates-per-crate)
[![Honest fill-ratio](https://img.shields.io/badge/parity-honest_measured-brightgreen.svg)](docs/parity/parity-index.json)

**Sovereign Cloud OS in Rust. Multi-tenant by construction. Best-of-breed
upstream projects, reimplemented and in part ported, in one program and under
one license. The goal is a platform that heals and improves itself.**

> Status: pre-v1. OSS launch: **21 May 2026**.
> Decision record: [docs/adr/](docs/adr/).
> What it does today and what is a goal: [What runs today](#what-runs-today).

---

## What this is

Cave Runtime is a single Rust binary that reimplements the Kubernetes
control plane and the surrounding cloud-native ecosystem — etcd,
kube-apiserver, kubelet, kube-scheduler, containerd, Cilium CNI, Istio,
Kong, Keycloak, OpenBao, Harbor, ArgoCD, Backstage, Prometheus, Loki,
Grafana, Tempo, KEDA, Karpenter, Kamaji, Knative, and ~80 more — into a
single workspace of 100+ Rust crates sharing primitives (Raft consensus,
WAL, EventBus, Labels, SPIFFE identity, MVCC store) from `cave-kernel`.

Because every upstream is reimplemented under one roof:

- **Duplicated concerns** (state replication, identity, rate-limiting,
  backoff, watch, lease, MVCC) have one place, `cave-kernel`, for the modules
  to share.
- **Cross-module verbs** that no single upstream CLI can express
  (federated watch, consistent cross-module snapshot, tenant-scoped policy,
  one-shot drain across mesh + gateway + apiserver) become possible. They are
  a goal.
- **A single upgrade path** can roll the whole platform forward. That nobody
  notices it is a goal.

**This is not a thin wrapper over existing projects.** It is Rust, written to
behave like them and in part ported from their source;
[CREDITS.md](CREDITS.md#how-each-crate-was-made) says which crate is what.

## What runs today

The list is long and the program is young: most crates are libraries with a
REST interface or none, and a few are parts of a cluster that were tried with
the programs they stand in for. With `--run-pods` a Linux computer is a cluster
of one node that runs what somebody applies:
[One computer](docs/runbook/06-one-computer.md) says what it needs, who can
become root by it, and what does not work yet.

<!-- written by scripts/parts.py, from here -->

| Part | Crate | `cave-runtime` starts it | Tried with |
|---|---|---|---|
| Portal and REST paths | `cave-portal` | port 8080, HTTP | [`curl` and `cavectl`, the lines of the quickstart](scripts/quickstart_smoke.sh) |
| etcd | `cave-etcd` | port 2379, TLS, with a cluster | [the Rust client `etcd-client`](crates/ops/cave-runtime/src/cluster_tests/etcd_clients.rs) |
| Kubernetes API | `cave-apiserver` | port 6443, TLS, with a cluster | [answers recorded from a kube-apiserver 1.34.13](crates/compute/cave-apiserver/tests/kubernetes_answers.rs) |
| Copies on several nodes (Raft) | `cave-runtime` | with a cluster of several nodes | [three nodes on one computer, one of them killed](scripts/raft_3node_smoke.sh) |
| Scheduler | `cave-scheduler` | with `--run-pods`, on Linux | [the same pods as kube-scheduler 1.38.0](crates/compute/cave-scheduler/tests/compare_with_kubernetes.rs) |
| Controllers | `cave-controller-manager` | with `--run-pods`, on Linux | [the same manifests as kube-controller-manager 1.38.0](crates/compute/cave-controller-manager/tests/compare_with_kubernetes.rs) |
| Pods | `cave-kubelet` | with `--run-pods`, on Linux | [a kube-apiserver 1.38.0 and real containers](crates/compute/cave-kubelet/tests/node_real.rs) |
| Containers | `cave-cri` | with `--run-pods`, on Linux | [real containers](crates/compute/cave-cri/tests/containers.rs) |
| Pod network | `cave-net` | with `--run-pods`, on Linux | [network namespaces and nftables of Linux](crates/networking/cave-net/tests/pod_network.rs) |
| Addresses of services | `cave-kube-proxy` | with `--run-pods`, on Linux | [network namespaces and nftables of Linux, a kube-apiserver 1.38.0](crates/compute/cave-kube-proxy/tests/service_rules.rs) |
| Names of services | `cave-dns` | with `--run-pods`, on Linux | [the questions of a pod, the same to CoreDNS](crates/networking/cave-dns/tests/cluster_dns.rs) |
| Kafka and Pulsar protocols | `cave-streams` | **not started yet** | [tests of its own](crates/data/cave-streams/tests/upstream_port.rs) |
| MongoDB protocol | `cave-docdb` | **not started yet** | [tests of its own](crates/data/cave-docdb/tests/integration.rs) |
| PostgreSQL protocol | `cave-rdbms` | **not started yet** | [tests of its own](crates/data/cave-rdbms/tests/test_gap_close_edges.rs) |
| Redis protocol | `cave-cache` | **not started yet** | [tests of its own](crates/data/cave-cache/tests/upstream_port.rs) |

**Paths on port 8080** come from 70 crates: `cave-admission`, `cave-ai-obs`, `cave-alerts`, `cave-apiserver`, `cave-artifacts`, `cave-auth`, `cave-backup`, `cave-certs`, `cave-changelog`, `cave-chaos`, `cave-chat`, `cave-cluster`, `cave-compliance`, `cave-container-scan`, `cave-cost`, `cave-cost-alloc`, `cave-cri`, `cave-crm`, `cave-dashboard`, `cave-dast`, `cave-deploy`, `cave-devlake`, `cave-dns`, `cave-docdb`, `cave-docs`, `cave-docs-site`, `cave-erp`, `cave-etcd`, `cave-flags`, `cave-forensics`, `cave-gateway`, `cave-gitops-config`, `cave-incidents`, `cave-infra`, `cave-kamaji`, `cave-kubelet`, `cave-lint`, `cave-llm-gateway`, `cave-logs`, `cave-mesh`, `cave-metrics`, `cave-net`, `cave-oncall`, `cave-pam`, `cave-pii`, `cave-pipelines`, `cave-policy`, `cave-portal`, `cave-profiler`, `cave-rdbms`, `cave-rdbms-operator`, `cave-rollouts`, `cave-runbook`, `cave-sbom`, `cave-scaffold`, `cave-scan`, `cave-scheduler`, `cave-secrets`, `cave-security`, `cave-sign`, `cave-slo`, `cave-status`, `cave-store`, `cave-streams`, `cave-trace`, `cave-tracker`, `cave-uptime`, `cave-vault`, `cave-vulns`, `cave-workflows`.

**In the program, without paths of their own**, are `cave-acme`, `cave-cloud-controller-manager`, `cave-controller-manager`, `cave-core`, `cave-db`, `cave-kernel`, `cave-kube-proxy`, `cave-rights`, `cave-upstream`, `cave-upstream-watchd`.

**Programs of their own** are `cave-autopilot`, `cavectl` (`cave-cli`), `cave-llm-tracker`, `cave-local-llm`, `cave-local-llm-daemon` (`cave-local-llm`), `cave-runtime-tracker`.

**Libraries only**, which no program of these has started, are 28 crates: `cave-cache`, `cave-cdc`, `cave-cilium`, `cave-crossplane`, `cave-datafusion`, `cave-desktop`, `cave-ebpf-common`, `cave-gitleaks`, `cave-ha`, `cave-hermes`, `cave-iceberg`, `cave-identity`, `cave-karpenter`, `cave-keda`, `cave-knative`, `cave-kubevirt`, `cave-lakehouse`, `cave-ledger`, `cave-permission`, `cave-pki`, `cave-portal-api`, `cave-portal-web`, `cave-registry`, `cave-sandbox`, `cave-scan-db`, `cave-search`, `cave-techdocs`, `cave-tracing`.

<!-- to here -->

What is a goal and not there yet:

- **Healing itself.** With `--run-pods` the controllers and the kubelet of one
  computer look after its pods. Nothing repairs a node or a cluster by itself:
  three nodes go on when one is lost, and somebody has to bring that one back.
- **Pods on several nodes.** The parts for it are there, and nobody has tried
  them together. One server of a cluster can have `--run-pods`.
- **Three copies of everything.** One node is the default, and it has the only
  copy. With `--peers`, etcd and the Kubernetes API are on every node; most
  paths on port 8080 keep what they know in the memory of one program.
- **Post-quantum everywhere.** The ports 2379 and 6443 agree on keys with X25519
  and ML-KEM-768 together, and with a classical group if the client cannot.
  Certificates are classical, and port 8080 has no TLS.
- **Kafka, Pulsar, MongoDB, PostgreSQL and Redis clients.** Code for their
  protocols is in the crates, and no port for them is opened.

## Charter (v2, 8 gates per crate)

Every crate in this repo must pass — and continue to pass — eight gates:

1. **TDD-strict** — RED → GREEN → REFACTOR; failing upstream test ported
   before any implementation lands.
2. **SPDX coverage** — 100% of `.rs` files carry the `AGPL-3.0-or-later`
   SPDX header.
3. **Source pinned** — `parity.manifest.toml` records `source_sha` and
   `upstream_version` against a real upstream commit/tag.
4. **No stubs** — `todo!()`, `unimplemented!()`, silent `Ok(())` are
   forbidden. Either ship it or write a `[[scope_cuts]]` entry justifying
   the deferral.
5. **No backwards-compat shims** — Cave is Linux 7.1+ and PQC-ready;
   no legacy kernel branches, no classical-only crypto paths.
6. **Always-latest upstream** — pin to the most recent stable release,
   re-pin per `last_audit` cycle.
7. **4-track ship** — every user-visible capability lands in all four
   tracks in the same PR: **backend + portal + cavectl + observability**.
8. **Honest measured `fill_ratio`** — see below.

See [docs/adr/](docs/adr/) for the full ADR record. The Charter is
machine-enforced via `tests/parity_self_audit.rs` (9 assertions per crate)
and `PARITY_REPORT.md`.

## Honest measured `fill_ratio`

We refuse to report self-graded percentages. Every crate's `parity.manifest.toml`
carries a `fill_ratio` derived from a literal subsystem inventory of the
named upstream version — `mapped + partial + skipped` (with `scope_cuts`
justification) over total entities. The aggregate is recomputed by
[`scripts/build-parity-index.py`](scripts/build-parity-index.py) into
[`docs/parity/parity-index.json`](docs/parity/parity-index.json) and surfaced
live in the portal at `/admin/compliance`.

> If a crate claims 0.95, that means 95% of the upstream's named subsystems
> are either mapped (real code + tests) or declared skipped with rationale
> — not 95% of an abstract "feature list". Look at the manifest, look at
> the report, look at the tests. No self-graded numbers.

## Project layout

```
cave-runtime/
├── crates/                     100+ crates, one workspace
│   ├── cave-kernel/            shared primitives (Raft, WAL, EventBus, Labels, watch, MVCC)
│   ├── cave-core/              common types, error, hardened I/O
│   ├── cave-auth/              Keycloak parity (OIDC + RBAC + ABAC + SPIFFE)
│   ├── cave-apiserver/         kube-apiserver parity
│   ├── cave-etcd/              etcd v3 parity
│   ├── cave-scheduler/         kube-scheduler parity
│   ├── cave-kubelet/           kubelet parity
│   ├── cave-cri/               containerd + runc/crun parity
│   ├── cave-net/               Cilium CNI parity, eBPF dataplane
│   ├── cave-mesh/              Istio Ambient parity
│   ├── cave-gateway/           Kong parity, xDS, plugins
│   ├── cave-vault/             OpenBao parity (KV, PKI, transit, SSH, TOTP)
│   ├── cave-registry/          Harbor parity, OCI image + Helm
│   ├── cave-metrics/           Prometheus parity
│   ├── cave-logs/              Loki parity
│   ├── cave-dashboard/         Grafana parity
│   ├── cave-trace/             Tempo / OTel parity
│   ├── cave-oncall/            Grafana OnCall parity
│   ├── cave-streams/           Kafka + Pulsar parity (consolidated)
│   ├── cave-rdbms/             PostgreSQL wire-protocol parity
│   ├── cave-docdb/             MongoDB wire-protocol parity (FerretDB v2)
│   ├── cave-cache/             Valkey 8 (Redis 7.2 compat) parity
│   ├── cave-keda/              KEDA parity (event-driven autoscaling)
│   ├── cave-karpenter/         Karpenter parity (node lifecycle)
│   ├── cave-kamaji/            Kamaji parity (managed control planes)
│   ├── cave-knative/           Knative Serving + Eventing parity
│   ├── cave-flags/             Unleash parity (feature flags)
│   ├── cave-scan/              SonarQube + SAST parity
│   ├── cave-gitleaks/          Gitleaks parity
│   ├── cave-dast/              ZAP parity (dynamic app security)
│   ├── cave-sbom/              Dependency-Track parity
│   ├── cave-vulns/             DefectDojo parity
│   ├── cave-hermes/            Hermes-agent parity (local LLM gateway)
│   ├── cave-portal/            unified admin portal (two-persona, WCAG AA)
│   ├── cave-cli/               cavectl — upstream-parity + cave-native verbs
│   └── ...                     full list: Cargo.toml `[workspace.members]`
├── docs/adr/                   architectural decisions (context + rationale)
├── docs/parity/                live parity-index.json + per-crate reports
├── docs/runbook/               operations runbooks, README.md says which
├── docs/synergy/               refactor sweep progress
└── deploy/                     launchd plists
```

Full per-crate matrix: [`docs/parity/parity-index.json`](docs/parity/parity-index.json)
(112 entries, regenerated daily by [`scripts/build-parity-index.py`](scripts/build-parity-index.py)).
Per-crate detail: [`crates/*/PARITY_REPORT.md`](crates/).
Architecture deep-dive: [ARCHITECTURE.md](ARCHITECTURE.md) and
[ARCHITECTURE-ELASTIC-SCALE.md](ARCHITECTURE-ELASTIC-SCALE.md).

## Quickstart

```bash
git clone https://github.com/LordGnomish/cave-runtime && cd cave-runtime
cargo build --workspace --release
cargo test  --workspace
./target/release/cave-runtime                         # portal at http://127.0.0.1:8080
./target/release/cavectl --help                       # the command line
```

The server listens for this computer only and needs no setting: it makes its
signing key at the first start, and `cavectl` on the same computer finds a
token by itself.

Prerequisites: Rust 1.95+, protoc, Docker (for integration tests),
Ollama (optional, for `cave-hermes` / local-LLM workflows).

Without building it: the next release has both programs for Linux and macOS,
and `docker build` makes the image. See
[docs/quickstart.md](docs/quickstart.md#without-building-it).

For a 10-line deployment recipe (single-node dev → sovereign multi-node
production) see [docs/quickstart.md](docs/quickstart.md).

## The Cave ecosystem

Cave Runtime is the foundation layer. The full sovereign stack:

| Layer | Project | Role |
|-------|---------|------|
| Foundation | **cave-runtime** (this repo) | Sovereign Cloud OS — control plane, data plane, observability |
| Platform | **Pipeline Platform** | Opinionated SaaS workflow on top of cave-runtime |

Each component is independently licensed and independently usable;
they compose top-to-bottom without lock-in.

> **cave-home is not part of this stack.** cave-home, a smart-home hub,
> is a fully independent project. It is not built on cave-runtime, and
> cave-runtime does not depend on it: no shared code, no shared crates,
> no path or git dependency in either direction, and separate licences,
> roadmaps and release cadences. The two share only the `cave-` name
> prefix.

## Contributing

We welcome contributions. The bar is higher than most repos, but the
rules are simple and repeatable. See [CONTRIBUTING.md](CONTRIBUTING.md)
for the full workflow.

Short version:

1. Read the [eight gates](#charter-v2-8-gates-per-crate) and the decisions in
   [docs/adr/](docs/adr/).
2. Port a failing upstream test first; then implement until it passes.
3. Update `parity.manifest.toml` (with `source_sha`, `last_audit`,
   `parity_ratio_source = "manifest"`).
4. All four tracks (backend + portal + cavectl + observability) ship in
   the same PR.
5. PR template will walk you through the 8-gate checklist.

First-timers: look for issues labelled `good-first-issue` and
`parity-gap`. The `parity-gap` template helps you scope a single upstream
subsystem into a single PR.

Code of Conduct: [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
Security: [SECURITY.md](SECURITY.md).

## License

**GNU Affero General Public License v3 or later** (AGPL-3.0-or-later) —
see [LICENSE](LICENSE), [NOTICE](NOTICE), and [CREDITS.md](CREDITS.md)
for upstream attribution and the per-crate license inventory.

We chose AGPL-3.0-or-later deliberately to **prevent hyperscalers and
other large SaaS vendors from re-selling Cave Runtime as a closed managed
service without contributing back**. AGPL §13 ("Remote Network
Interaction") closes the SaaS loophole that Apache-2.0 leaves open:
anyone who runs a modified Cave Runtime as a network-accessible service
must make the corresponding source code available to every user of that
service, on the same terms.

Operators self-hosting Cave Runtime — including commercial operators
serving paying customers — keep all the freedoms the license grants.
The only obligation is that modifications surface to their users on the
same terms.

> Sovereign-by-default. *insanlığa hizmet* — service to humanity.

By submitting a pull request you agree to license your contribution
under AGPL-3.0-or-later. We do not require a Contributor License
Agreement.

## Status

Pre-v1. Live module status: `/admin/compliance` on a running portal, sourced
from `parity.manifest.toml` + `tests/parity_self_audit.rs` + test counts.
Snapshot: [docs/parity/parity-index.json](docs/parity/parity-index.json).
