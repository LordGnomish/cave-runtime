# Credits

Cave Runtime is built by humans and AI agents working together. This file
records who and what produced the v0.1.0 artifact.

The numbers below are pulled from the prototype repo at the moment of the
public-launch orphan commit (see [ADR-148](docs/adr/ADR-148_OSS_Launch_History_Strategy.md)).
Future contributors are appended in chronological order at the bottom.

## Lead

**Burak Tartan** — Architecture, vision, system design, sovereign-cloud
direction. Owner of every cross-cutting decision recorded in `docs/adr/`.

Burak is the committer on every commit in the prototype-era log; the
authorship counts below distinguish *content* contribution where AI agents
generated or co-generated the diff.

## AI co-authors (prototype-era 2026-04-26 → 2026-05-21)

| Agent | Role | Commits where it appears | Notes |
|---|---|---:|---|
| **Claude Opus 4.7 (1M context)** — Anthropic | Pair-programmer for design, refactor, audit, and test work. ADR drafting, sweep-002 cherry-pick + adoption, parity calculator audit, 4-track honest reviews, manifest fills. | 297 (≈22% of prototype-era commits, by `Co-Authored-By` trailer) | Carried the bulk of architectural reasoning + design-doc work alongside Burak. |
| **Qwen3.6 Coder 27B Dense (Q8\_0)** — Alibaba, run locally via Ollama | Test-scaffold generator. Produced `tests/qwen_drafted.rs` files marked `#[ignore = "impl pending"]` across the workspace as TODO markers for behaviour-parity coverage. | 454 (≈34% of prototype-era commits) | Every Qwen-authored test is `#[ignore]`'d by the prompt contract; effective runtime impact on the v0.1.0 artifact is zero. The scaffolds remain as a TODO surface for human-led implementation. |
| **Claude Sonnet 4.6** — Anthropic | Background-agent task helper; small share of early bootstrap commits. | 4 | Listed for completeness. |

The split adds up to >50% of commits because a single commit can carry
multiple co-author trailers (e.g. Burak + Claude on a paired refactor).
What the table reflects is *who participated*, not a competitive
attribution split.

For a per-day / per-crate / per-author live breakdown see the
attribution dashboard in the running portal at
`/admin/contributions` once the runtime is live.

## Upstream credits — projects Cave Runtime mirrors

Cave Runtime is a sovereign reimplementation of an OSS stack in Rust, and
parts of it are ported from the source of others; the upstream projects below
are the source of every architectural pattern, wire protocol, and test
case Cave Runtime mirrors. Each is governed by its own license; Cave
Runtime's own code is **AGPL-3.0-or-later** (see [LICENSE](LICENSE) and
[NOTICE](NOTICE)).

### Kubernetes core
- [kubernetes/kubernetes](https://github.com/kubernetes/kubernetes) — apiserver, kubelet, scheduler, controller-manager, cloud-controller-manager, kube-proxy
- [etcd-io/etcd](https://github.com/etcd-io/etcd) — etcd v3 wire compatibility
- [containerd/containerd](https://github.com/containerd/containerd) — CRI compatibility

### Networking & service mesh
- [cilium/cilium](https://github.com/cilium/cilium) — CNI, eBPF dataplane, NetworkPolicy, Hubble, BGP, IPsec, WireGuard
- [istio/istio](https://github.com/istio/istio) — Ambient mesh, ztunnel, Waypoint
- [Kong/kong](https://github.com/Kong/kong) — API gateway data path, plugin pipeline
- [gravitee-io/gravitee-api-management](https://github.com/gravitee-io/gravitee-api-management) — API lifecycle + developer portal

### Data persistence
- [postgres/postgres](https://github.com/postgres/postgres) — Postgres v3 wire protocol
- [cloudnative-pg/cloudnative-pg](https://github.com/cloudnative-pg/cloudnative-pg) — operator pattern
- [pgbouncer/pgbouncer](https://github.com/pgbouncer/pgbouncer) — connection pooling
- [FerretDB/FerretDB](https://github.com/FerretDB/FerretDB) — documents over PostgreSQL. The protocol of
  MongoDB is to come from its public manual and not from the source of its server;
  the [manifest](crates/data/cave-docdb/parity.manifest.toml) says what is known
- [valkey-io/valkey](https://github.com/valkey-io/valkey) — RESP2/3 protocol
- [apache/iceberg-rust](https://github.com/apache/iceberg-rust) — table format
- [apache/datafusion](https://github.com/apache/datafusion) — query engine

### Streaming
- [apache/kafka](https://github.com/apache/kafka) — wire protocol KIP-482
- [apache/pulsar](https://github.com/apache/pulsar) — binary protocol, persistent topics

### Identity & secrets
- [keycloak/keycloak](https://github.com/keycloak/keycloak) — realm admin, OIDC, JWT
- [openbao/openbao](https://github.com/openbao/openbao) — secrets management (Vault fork)

### Observability
- [prometheus/prometheus](https://github.com/prometheus/prometheus) — metrics
- [grafana/grafana](https://github.com/grafana/grafana) — dashboards
- [grafana/loki](https://github.com/grafana/loki) — logs
- [jaegertracing/jaeger](https://github.com/jaegertracing/jaeger) — traces
- [cilium/hubble](https://github.com/cilium/hubble) — network flow visibility

### Supply chain
- [goharbor/harbor](https://github.com/goharbor/harbor) — container registry
- [pulp/pulpcore](https://github.com/pulp/pulpcore) — package distribution
- [sonatype/nexus-public](https://github.com/sonatype/nexus-public) — artifact repository

### Foundation
- The **Linux kernel** (≥ 7.0 baseline per ADR-014) — eBPF, cgroup v2, namespaces, io_uring
- The **Rust** language and **Tokio** ecosystem — workspace, async runtime, ecosystem deps
- **Sovereign cloud providers** — the existence of independent, non-hyperscaler IaaS motivated the architecture (see public ADR-001)

The full list of tracked upstreams is in
`crates/ops/cave-upstream/src/projects.rs`; the running runtime shows it at
`/admin/upstream`.

## Frameworks & tooling acknowledgements

Built with [tokio](https://tokio.rs), [axum](https://github.com/tokio-rs/axum),
[tower](https://github.com/tower-rs/tower), [hyper](https://hyper.rs),
[serde](https://serde.rs), [thiserror](https://github.com/dtolnay/thiserror),
[anyhow](https://github.com/dtolnay/anyhow), [ring](https://github.com/briansmith/ring),
[rcgen](https://github.com/rustls/rcgen),
[tracing](https://github.com/tokio-rs/tracing), and dozens of crates from
the broader Rust ecosystem. Run `cargo tree` for the exhaustive transitive
list.

Test scaffolds in `tests/qwen_drafted.rs` files were generated by Qwen3.6
Coder 27B running locally on [Ollama](https://github.com/ollama/ollama)
with deterministic prompts.

## How each crate was made

Which project each crate follows, how it was made and how many of its files are
ported. `scripts/attribution.py` writes the table from the manifests and the
files; [docs/upstream-attribution.md](docs/upstream-attribution.md) has the
versions, and [NOTICE](NOTICE) the licences and copyrights.

- **ported in part**: files of the crate say that they are ported from the source
  of the project, or name it as their source. Each has a line with the project, its
  licence and its copyright. A part with another licence than the rest of its
  project has a name of its own, like `cilium/cilium/bpf`.
- **written anew**: no file of the program says so. The crate is made to behave
  like the project. Whether its author had read the source is not written down
  anywhere, so this is no promise of a clean room. Tests may be ported.

The numbers count the files with such a line. Many more files name one of the
project that they follow, as in `Mirrors pkg/...` or `upstream: ...`. That does not
say whether anything was taken from it, and they are not counted.

<!-- written by scripts/attribution.py, from here -->

| Crate | Projects | Method | Ported files | of tests |
|---|---|---|---|---|
| cave-acme | smallstep/certificates | written anew | 0 | 1 |
| cave-admission | kubernetes/kubernetes | written anew | 0 | 0 |
| cave-ai-obs | langfuse/langfuse | written anew | 0 | 0 |
| cave-alerts | prometheus/alertmanager | ported in part | 1 | 1 |
| cave-apiserver | kubernetes/kubernetes, kubernetes-sigs/structured-merge-diff | ported in part | 7 | 2 |
| cave-artifacts | pulp/pulpcore, goharbor/harbor, sonatype/nexus-public, pulp/pulp_ansible, pulp/pulp_container, pulp/pulp_deb, pulp/pulp_file, pulp/pulp_maven, pulp/pulp_python, pulp/pulp_rpm, sigstore/cosign | ported in part | 58 | 0 |
| cave-auth | keycloak/keycloak, webauthn4j/webauthn4j | ported in part | 103 | 3 |
| cave-backup | vmware-tanzu/velero | ported in part | 3 | 0 |
| cave-bench | aquasecurity/kube-bench, kubescape/kubescape | ported in part | 6 | 0 |
| cave-cache | valkey-io/valkey, redis/redis | ported in part | 6 | 1 |
| cave-cdc | debezium/debezium-server | written anew | 0 | 0 |
| cave-certs | cert-manager/cert-manager | ported in part | 2 | 2 |
| cave-changelog | twisted/towncrier | written anew | 0 | 0 |
| cave-chaos | chaos-mesh/chaos-mesh | written anew | 0 | 0 |
| cave-chat | danny-avila/LibreChat | ported in part | 2 | 2 |
| cave-cilium | cilium/cilium, cilium/cilium/bpf, cilium/ebpf | ported in part | 7 | 1 |
| cave-cli | keycloak/keycloak, webauthn4j/webauthn4j | ported in part | 5 | 0 |
| cave-cloud-controller-manager | kubernetes/kubernetes | ported in part | 2 | 0 |
| cave-cluster | kubernetes-sigs/cluster-api | written anew | 0 | 0 |
| cave-compliance | open-policy-agent/gatekeeper | written anew | 0 | 0 |
| cave-container-scan | aquasecurity/trivy | ported in part | 1 | 1 |
| cave-controller-manager | kubernetes/kubernetes | ported in part | 1 | 2 |
| cave-core | etcd-io/etcd, prometheus/prometheus | ported in part | 1 | 0 |
| cave-cost | opencost/opencost | written anew | 0 | 1 |
| cave-cost-alloc | opencost/opencost | written anew | 0 | 1 |
| cave-cri | containerd/containerd, opencontainers/runc | ported in part | 5 | 1 |
| cave-crm | twentyhq/twenty | ported in part | 5 | 0 |
| cave-crossplane | crossplane/crossplane | ported in part | 1 | 1 |
| cave-dashboard | grafana/grafana | ported in part | 2 | 0 |
| cave-dast | zaproxy/zaproxy, Grunny/zap-cli, zaproxy/zap-extensions, zaproxy/zaproxy/org.parosproxy | ported in part | 29 | 0 |
| cave-datafusion | apache/datafusion | ported in part | 1 | 1 |
| cave-deploy | argoproj/argo-cd | ported in part | 2 | 1 |
| cave-desktop | zed-industries/zed | written anew | 0 | 0 |
| cave-devlake | apache/incubator-devlake | written anew | 0 | 0 |
| cave-dns | coredns/coredns, miekg/dns | written anew | 0 | 0 |
| cave-docdb | FerretDB/FerretDB | ported in part | 2 | 0 |
| cave-docs | backstage/backstage | written anew | 0 | 0 |
| cave-erp | frappe/erpnext | written anew | 0 | 0 |
| cave-etcd | etcd-io/etcd | ported in part | 2 | 1 |
| cave-falco | falcosecurity/falco, falcosecurity/plugins | ported in part | 6 | 0 |
| cave-flags | Unleash/unleash | written anew | 0 | 0 |
| cave-forensics | cilium/tetragon | ported in part | 1 | 0 |
| cave-gateway | Kong/kong, gravitee-io/gravitee-api-management | ported in part | 1 | 0 |
| cave-gitleaks | gitleaks/gitleaks | ported in part | 2 | 0 |
| cave-gitops-config | argoproj/argo-cd | ported in part | 1 | 2 |
| cave-ha | etcd-io/etcd | written anew | 0 | 0 |
| cave-hermes | NousResearch/hermes-agent | ported in part | 7 | 0 |
| cave-iceberg | apache/iceberg-rust | ported in part | 1 | 1 |
| cave-identity | spiffe/spire, spiffe/go-spiffe | ported in part | 17 | 0 |
| cave-incidents | grafana/oncall | ported in part | 2 | 3 |
| cave-infra | hashicorp/terraform | written anew | 0 | 0 |
| cave-kamaji | clastix/kamaji | ported in part | 4 | 0 |
| cave-karpenter | kubernetes-sigs/karpenter | ported in part | 4 | 2 |
| cave-keda | kedacore/keda | ported in part | 8 | 3 |
| cave-knative | knative/serving, knative/eventing | ported in part | 6 | 0 |
| cave-kube-proxy | kubernetes/kubernetes | written anew | 0 | 0 |
| cave-kubelet | kubernetes/kubernetes | ported in part | 2 | 3 |
| cave-kubevirt | kubevirt/kubevirt | ported in part | 1 | 0 |
| cave-lakehouse | apache/iceberg-rust, apache/datafusion, delta-io/delta-rs, apache/hudi-rs, apache/arrow-rs, minio/minio | written anew | 0 | 0 |
| cave-lint | SonarSource/sonarqube | written anew | 0 | 0 |
| cave-llm-gateway | BerriAI/litellm | written anew | 0 | 0 |
| cave-local-llm | ollama/ollama | written anew | 0 | 0 |
| cave-logs | grafana/loki | ported in part | 2 | 0 |
| cave-mesh | istio/istio | ported in part | 2 | 2 |
| cave-metrics | prometheus/prometheus | ported in part | 4 | 0 |
| cave-net | cilium/cilium, cilium/cilium/bpf | ported in part | 11 | 1 |
| cave-oncall | grafana/oncall | ported in part | 3 | 0 |
| cave-pam | gravitational/teleport | ported in part | 1 | 1 |
| cave-permission | casbin/casbin, backstage/backstage | ported in part | 5 | 5 |
| cave-pii | microsoft/presidio | written anew | 0 | 1 |
| cave-pipelines | tektoncd/pipeline | ported in part | 1 | 1 |
| cave-pki | smallstep/certificates | written anew | 0 | 1 |
| cave-policy | open-policy-agent/opa, open-policy-agent/gatekeeper, kyverno/kyverno | ported in part | 2 | 1 |
| cave-portal | backstage/backstage, DefectDojo/django-DefectDojo, kedacore/keda, keycloak/keycloak | ported in part | 36 | 0 |
| cave-portal-api | backstage/backstage | written anew | 0 | 0 |
| cave-portal-web | backstage/backstage | written anew | 0 | 0 |
| cave-profiler | grafana/pyroscope | written anew | 0 | 1 |
| cave-rdbms | postgres/postgres | written anew | 0 | 0 |
| cave-rdbms-operator | cloudnative-pg/cloudnative-pg, pgbouncer/pgbouncer | ported in part | 1 | 0 |
| cave-registry | distribution/distribution | written anew | 0 | 1 |
| cave-rollouts | argoproj/argo-rollouts | written anew | 0 | 0 |
| cave-sandbox | google/gvisor, kata-containers/kata-containers, firecracker-microvm/firecracker, opencontainers/runtime-spec | ported in part | 11 | 0 |
| cave-sbom | DependencyTrack/dependency-track | ported in part | 33 | 0 |
| cave-scaffold | backstage/backstage | written anew | 0 | 0 |
| cave-scan | SonarSource/sonarqube, aquasecurity/trivy, gitleaks/gitleaks | ported in part | 25 | 2 |
| cave-scan-db | aquasecurity/trivy-db, aquasecurity/trivy | ported in part | 11 | 2 |
| cave-scheduler | kubernetes/kubernetes | ported in part | 1 | 2 |
| cave-search | manticoresoftware/manticoresearch | written anew | 0 | 0 |
| cave-secrets | trufflesecurity/trufflehog | ported in part | 3 | 2 |
| cave-security | falcosecurity/falco, aquasecurity/trivy | ported in part | 1 | 1 |
| cave-sign | sigstore/cosign, sigstore/sigstore | ported in part | 1 | 0 |
| cave-slo | nobl9/nobl9-go | written anew | 0 | 0 |
| cave-status | louislam/uptime-kuma | written anew | 0 | 1 |
| cave-store | minio/minio | written anew | 0 | 0 |
| cave-streams | apache/kafka, apache/pulsar | ported in part | 22 | 5 |
| cave-techdocs | backstage/backstage | ported in part | 7 | 0 |
| cave-trace | jaegertracing/jaeger | ported in part | 1 | 1 |
| cave-tracing | jaegertracing/jaeger | written anew | 0 | 0 |
| cave-tracker | makeplane/plane | written anew | 0 | 0 |
| cave-uptime | louislam/uptime-kuma | ported in part | 1 | 1 |
| cave-vault | openbao/openbao, external-secrets/external-secrets, bitnami-labs/sealed-secrets | ported in part | 3 | 1 |
| cave-vulns | DefectDojo/django-DefectDojo, DependencyTrack/dependency-track | ported in part | 22 | 1 |
| cave-workflows | argoproj/argo-workflows | written anew | 0 | 1 |

Our own, after no other project: cave-db, cave-docs-site, cave-ebpf-common, cave-kernel, cave-ledger, cave-llm-tracker, cave-runbook, cave-runtime, cave-runtime-tracker, cave-upstream, cave-upstream-watchd.

<!-- to here -->

## How to add yourself

Open a PR that adds a line under "Contributors" with your name and
GitHub handle. Optional: a one-line description of what you contributed.
We do not require Contributor License Agreements; by submitting a PR you
agree to license your contribution under **AGPL-3.0-or-later**.

## Contributors

(Populated post-launch as PRs land. The launch commit on 2026-05-21 starts
this list empty.)
