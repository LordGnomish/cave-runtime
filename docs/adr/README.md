# Cave Runtime — Architecture Decision Records

Decisions that shape **Cave Runtime** itself — the Rust runtime crates,
the deep-port programme, OSS launch posture, and the runtime-resident
agents and operators that live inside a Cave cluster.

Platform / hosting / day-0 infrastructure choices (CNI selection,
identity provider matrix, cloud-provider integration, observability
stack assembly, etc.) are documented in a separate platform repository
and are **not** carried by this OSS Cave Runtime catalogue.

## Index

### Foundational (charter-binding, runtime-wide)

| ADR | Title |
| --- | --- |
| [ADR-001](ADR-001-sovereign-bare-metal-hosting.md) | Sovereign bare-metal hosting reference profile |
| [ADR-MULTI-TENANT-001](ADR-MULTI-TENANT-001.md) | Cave Runtime is multi-tenant by construction |
| [ADR-CONTRIB-ATTRIBUTION-001](ADR-CONTRIB-ATTRIBUTION-001.md) | Commit author + trailer attribution |
| [ADR-SELF-IMPROVE-001](ADR-SELF-IMPROVE-001.md) | cave-agent — runtime-resident self-improvement |

### Runtime stack & consolidation

| ADR | Title |
| --- | --- |
| [ADR-RUNTIME-STACK-001](ADR-RUNTIME-STACK-001-cave-runtime-stack-architecture.md) | Cave Runtime stack architecture |
| [ADR-RUNTIME-UPSTREAM-MIRROR-001](ADR-RUNTIME-UPSTREAM-MIRROR-001-platform-runtime-mirror.md) | Platform → Runtime mirror principle |
| [ADR-RUNTIME-UPSTREAM-WATCH-001](ADR-RUNTIME-UPSTREAM-WATCH-001.md) | Upstream watch & drift detection |
| [ADR-RUNTIME-CLI-CONSOLIDATION-001](ADR-RUNTIME-CLI-CONSOLIDATION-001-cavectl-native-and-compat.md) | `cavectl` native + compatibility consolidation |
| [ADR-RUNTIME-API-GATEWAY-CONSOLIDATION-001](ADR-RUNTIME-API-GATEWAY-CONSOLIDATION-001-kong-gravitee-into-cave-gateway.md) | Kong + Gravitee into cave-gateway |
| [ADR-RUNTIME-PERSISTENCE-CONSOLIDATION-001](ADR-RUNTIME-PERSISTENCE-CONSOLIDATION-001-multi-upstream-data-layer.md) | Multi-upstream data layer (cave-rdbms / cave-docdb / cave-cache / cave-etcd) |
| [ADR-RUNTIME-STREAMING-CONSOLIDATION-001](ADR-RUNTIME-STREAMING-CONSOLIDATION-001-kafka-pulsar-into-cave-streams.md) | Kafka + Pulsar into cave-streams |
| [ADR-RUNTIME-CERT-LIFECYCLE-001](ADR-RUNTIME-CERT-LIFECYCLE-001-sovereign-cert-hierarchy-pqc-acme.md) | Sovereign cert hierarchy — PQC + ACME |
| [ADR-RUNTIME-DEV-MODE-001](ADR-RUNTIME-DEV-MODE-001.md) | One program, two modes — server and dev |
| [ADR-RUNTIME-ARGO-EVENTS-IN-WORKFLOWS-001](ADR-RUNTIME-ARGO-EVENTS-IN-WORKFLOWS-001.md) | Argo Events in cave-workflows, not in cave-knative |
| [ADR-076](ADR-076_cave_ctl_CLI_MCP_Server_Architecture.md) | cave-ctl CLI & MCP server architecture |
| [ADR-147](ADR-147_Data_Persistence_Crate_Naming_and_Lakehouse_Consolidation.md) | Data-persistence crate naming + lakehouse consolidation |

### Crate-level decisions

| ADR | Title |
| --- | --- |
| [ADR-031](ADR-031-cave-webapplication-composition-pattern.md) | cave-webapplication composition pattern |
| [ADR-143](ADR-143-cave-communication-hub.md) | cave-communication — multi-surface team + LLM chat |
| [ADR-145](ADR-145_CRM_Upstream_Selection_Twenty.md) | cave-crm — Twenty as upstream |
| [ADR-146](ADR-146_Karpenter_Node_Autoscaling.md) | cave-karpenter — node autoscaling |
| [ADR-149](ADR-149_KubeVirt_Sovereign_VM_Workloads.md) | cave-kubevirt — sovereign VM workloads |
| [ADR-150](ADR-150_Hermes_Agent_Adoption_AC_Path.md) | cave-hermes — agent adoption (AC path) |
| [ADR-152](ADR-152_LLM_Tracker_Daily_Always_Latest.md) | cave-llm-tracker — daily always-latest tracker |
| [ADR-153](ADR-153_LLM_Gateway_MVP.md) | cave-llm-gateway — MVP |
| [ADR-154](ADR-154_ArgoCD_GitOps_Adoption.md) | cave-deploy — ArgoCD GitOps adoption |
| [ADR-155](ADR-155_ArgoCD_Image_Updater_Adoption.md) | cave-deploy — Argo CD Image Updater as a module |
| [ADR-157](ADR-157_Sigstore_Cosign_Adoption.md) | cave-sign — Sigstore Cosign adoption |
| [ADR-RUNTIME-OPENJARVIS-ADOPTION-001](ADR-RUNTIME-OPENJARVIS-ADOPTION-001.md) | OpenJarvis adoption — local-first personal AI |
| [ADR-RUNTIME-SANDBOX-NO-FFI-001](ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md) | cave-sandbox — no unsafe code, no FFI, kernel work in another process |

### Portal

| ADR | Title |
| --- | --- |
| [ADR-PORTAL-AUTH-001](ADR-PORTAL-AUTH-001.md) | cave-portal authentication |
| [ADR-PORTAL-PERSONAS-001](ADR-PORTAL-PERSONAS-001.md) | cave-portal personas (admin / tenant surfaces) |
| [ADR-PORTAL-DESKTOP-001](ADR-PORTAL-DESKTOP-001-gpui-native-admin-shell.md) | cave-portal desktop — GPUI native admin shell |

### Programme / OSS hygiene

| ADR | Title |
| --- | --- |
| [ADR-148](ADR-148_OSS_Launch_History_Strategy.md) | OSS launch history strategy |
| [ADR-151](ADR-151_Phantom_Crate_Audit_Cleanup.md) | Phantom-crate audit cleanup |
| [ADR-RUNTIME-PARITY-100-PCT-001](ADR-RUNTIME-PARITY-100-PCT-001-adr-justified-scope-cuts.md) | Scope cuts that an ADR justifies count as parity 1.00 |
| [ADR-RUNTIME-OLDEST-RUST-001](ADR-RUNTIME-OLDEST-RUST-001.md) | The oldest Rust is 1.95 |

### Pending the owner's ratification

Accepted by the autopilot; see [ADR lifecycle](#adr-lifecycle).

| ADR | Title |
| --- | --- |
| [ADR-RUNTIME-AUTH-INTERFACE-001](ADR-RUNTIME-AUTH-INTERFACE-001.md) | What the rest of the program uses of cave-auth |
| [ADR-RUNTIME-TIER1-INTERFACES-001](ADR-RUNTIME-TIER1-INTERFACES-001.md) | The interface of a tier-1 module |
| [ADR-RUNTIME-LIBRARIES-001](ADR-RUNTIME-LIBRARIES-001.md) | New libraries since November |
| [ADR-RUNTIME-NODE-PROGRAMS-001](ADR-RUNTIME-NODE-PROGRAMS-001.md) | Containers and networks by programs of the node |
| [ADR-RUNTIME-CLUSTER-PORTS-001](ADR-RUNTIME-CLUSTER-PORTS-001.md) | The ports of a cluster, and who may use them |
| [ADR-RUNTIME-KUBERNETES-OBJECTS-001](ADR-RUNTIME-KUBERNETES-OBJECTS-001.md) | Objects as Kubernetes has them |
| [ADR-RUNTIME-DATA-ON-DISK-001](ADR-RUNTIME-DATA-ON-DISK-001.md) | The files, and what an update does with them |
| [ADR-RUNTIME-RELEASE-001](ADR-RUNTIME-RELEASE-001.md) | What a release has, the image, and no installer yet |
| [ADR-RUNTIME-REVIEWS-001](ADR-RUNTIME-REVIEWS-001.md) | How the autopilot's pull requests are read and merged |
| [ADR-RUNTIME-METRICS-001](ADR-RUNTIME-METRICS-001.md) | One address for the numbers of the program |
| [ADR-RUNTIME-POD-ENCRYPTION-001](ADR-RUNTIME-POD-ENCRYPTION-001.md) | Encryption between the nodes of a pod network, with WireGuard |
| [ADR-RUNTIME-TLS-PROVIDER-001](ADR-RUNTIME-TLS-PROVIDER-001.md) | One library for TLS, with a hybrid key exchange |
| [ADR-RUNTIME-RATTLE-001](ADR-RUNTIME-RATTLE-001.md) | Decisions are proved in Rattle, one after the other |

### Only the owner can write these

`CONTRIBUTING.md` and older records name three base records that are not in the
repository. What they bind is for the owner to say. Until they are here, the
[eight gates](../../README.md#charter-v2-8-gates-per-crate) count as the README
has them.

| ADR | What it is about, as others name it |
| --- | --- |
| ADR-CHARTER-001 | What Cave Runtime is: a sovereign Cloud OS |
| ADR-GOLDEN-001 | Line-by-line parity with the upstream |
| ADR-GOLDEN-003 | No backwards compatibility, and ready for PQC |

ADR-GOLDEN-002 (shared primitives in cave-kernel) and ADR-GOLDEN-004 (four
tracks), which ADR-MULTI-TENANT-001 names, are not here either.

## ADR numbering policy

Numbers are **stable** — no renumbering after merge. Gaps in the sequence are
expected (decisions that lived in the prior platform catalogue were removed
from this OSS repository; their numbers are not reused).

New ADRs pick the next free number above ADR-159, or use a topic-prefixed
identifier (`ADR-RUNTIME-…`, `ADR-PORTAL-…`, `ADR-SELF-IMPROVE-…`,
`ADR-CONTRIB-…`, `ADR-MULTI-TENANT-…`). ADR-156, ADR-158 and ADR-159 are taken
by records on branches that are not merged.

## ADR lifecycle

A new record begins as a copy of [TEMPLATE.md](TEMPLATE.md).

1. **Proposed** — full context, alternatives, consequences; awaiting acceptance.
2. **Accepted** — implementation is proceeding or complete.
3. **Accepted (autopilot, pending the owner's ratification)** — the autopilot
   has decided, the implementation is proceeding, and the owner of the
   repository has not said yes or no yet. The autopilot is the automation that
   writes and merges pull requests here on the owner's order; it reports in
   [issue 8](https://github.com/LordGnomish/cave-runtime/issues/8) and is not
   the crate `cave-autopilot`. The owner ratifies a record by changing its state
   to Accepted; its row then moves to the group that it belongs to. If the owner
   decides otherwise, the record is changed first and the code after it.
4. **Deprecated** — superseded but retained for historical reference.

## Related

- Crate parity manifests: `crates/<crate>/parity.manifest.toml`
- Parity index: `docs/parity/parity-index.json`
- Charter v2 self-audit gates: `crates/<crate>/src/parity_self_audit.rs`
