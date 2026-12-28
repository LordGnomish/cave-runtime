# Parity index

Written by `scripts/build-parity-index.py` from the `parity.manifest.toml` of
the crates; a change here is lost. `docs/parity/parity-index.json` has the same
and more.

- Crates: 117, of which 27 follow no project (`infra_only`)
- `fill_ratio` of 0.95 or more: 83
- `honest_ratio` of 0.95 or more: 12

A field without a value is `—`.

| Crate | fill | honest | ADR-justified | Upstream | Version | Commit | Last audit |
|---|---:|---:|---:|---|---|---|---|
| `cave-acme` | 0.0000 | 0.0000 | — | smallstep/certificates | v0.30.2 | 6e8ec6140523 | 2026-05-12 |
| `cave-admission` | 1.0000 | 0.8000 | 1.0000 | kubernetes/kubernetes | v1.36.0 | ecf6decece6a | 2026-05-28 |
| `cave-ai-obs` | 1.0000 | 0.5000 | 1.0000 | langfuse/langfuse | v3.75.1 | d37e676ea61a | 2026-05-29 |
| `cave-alerts` | 1.0000 | 0.7778 | 1.0000 | prometheus/alertmanager | v0.26.0 | d7b4f0c7322e | 2026-05-30 |
| `cave-apiserver` | 1.0000 | 0.9804 | 1.0000 | kubernetes/kubernetes | v1.36.0 | ecf6decece6a | 2026-05-28 |
| `cave-artifacts` | 1.0000 | 0.4000 | 1.0000 | pulp/pulpcore | 3.49.0 | d555b0460405 | 2026-05-30 |
| `cave-auth` | 1.0000 | 0.9773 | — | keycloak/keycloak | v22.0.0 | b825ba97b489 | 2026-05-19 |
| `cave-autopilot` | — | — | — | — | — | — | — |
| `cave-backup` | 0.8000 | 0.2800 | 1.0000 | vmware-tanzu/velero | main | — | 2026-12-24 |
| `cave-bench` | 1.0000 | 0.7273 | — | aquasecurity/kube-bench | v0.15.5 | 13c5a2bed634 | 2026-05-24 |
| `cave-cache` | 1.0000 | 0.8947 | — | valkey-io/valkey | 8.0.0 | 2b5c7a0dbd61 | 2026-05-19 |
| `cave-cdc` | 1.0000 | 0.7647 | 1.0000 | debezium/debezium-server | v3.5.0.Final | 0eae395722e0 | 2026-05-28 |
| `cave-certs` | 1.0000 | 0.7200 | 1.0000 | cert-manager/cert-manager | v1.17.2 | f3ffb86641f7 | 2026-05-30 |
| `cave-changelog` | 0.0000 | 0.0000 | — | twisted/towncrier | 25.8.0 | 762c8f28d625 | 2026-05-12 |
| `cave-chaos` | 1.0000 | 0.7222 | 1.0000 | chaos-mesh/chaos-mesh | v2.7.0 | b061f3c26be3 | 2026-05-28 |
| `cave-chat` | 1.0000 | 0.4500 | 1.0000 | danny-avila/LibreChat | v0.7.6 | 9b118d42de3f | 2026-05-30 |
| `cave-cilium` | 0.7667 | 0.7667 | — | cilium/cilium | v1.19.4 | 95e477fdcfd3 | 2026-06-07 |
| `cave-cli` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | v0.1.0 | 2026-05-19 |
| `cave-cloud-controller-manager` | 1.0000 | 0.9565 | 1.0000 | kubernetes/kubernetes | v1.36.0 | ecf6decece6a | 2026-05-24 |
| `cave-cluster` | 0.9239 | 0.8261 | 0.9239 | kubernetes-sigs/cluster-api | v1.6.0 | 14efefeb46db | 2026-12-24 |
| `cave-compliance` | 1.0000 | 0.6500 | 1.0000 | open-policy-agent/gatekeeper | v3.17.1 | e8d5d49a9df7 | 2026-05-29 |
| `cave-container-scan` | 1.0000 | 0.7308 | 1.0000 | aquasecurity/trivy | v0.70.0 | 8a3177aedf7e | 2026-05-30 |
| `cave-controller-manager` | 1.0000 | 1.0000 | 1.0000 | kubernetes/kubernetes | v1.36.0 | ecf6decece6a | 2026-05-28 |
| `cave-core` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | — | 2026-05-12 |
| `cave-cost` | 1.0000 | 0.5000 | 1.0000 | opencost/opencost | v1.108.0 | 25d00642b174 | 2026-05-29 |
| `cave-cost-alloc` | 0.0000 | 0.0000 | — | opencost/opencost | v1.108.0 | 25d00642b174 | 2026-05-12 |
| `cave-cri` | 1.0000 | 0.9118 | 1.0000 | containerd/containerd | v2.2.3 | 77c84241c7cb | 2026-05-24 |
| `cave-crm` | 1.0000 | 0.6905 | — | twentyhq/twenty | v2.6.0 | bad1f2001276 | 2026-06-07 |
| `cave-crossplane` | 1.0000 | 0.7000 | 1.0000 | crossplane/crossplane | v2.3.1 | 41c6f9c47291 | 2026-05-30 |
| `cave-dashboard` | 1.0000 | 0.8571 | 1.0000 | grafana/grafana | v11.5.0 | f7a938db9ad7 | 2026-05-28 |
| `cave-dast` | 1.0000 | 0.9231 | — | zaproxy/zaproxy | v2.14.0 | ebddb3e91eeb | 2026-05-19 |
| `cave-datafusion` | 1.0000 | 0.5152 | 1.0000 | apache/datafusion | 53.1.0 | eae7bf4fa1c0 | 2026-05-30 |
| `cave-db` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | — | 2026-05-12 |
| `cave-deploy` | 0.9487 | 0.6154 | 0.9487 | argoproj/argo-cd | v3.4.2 | 0dc6b1b57dd5 | 2026-05-30 |
| `cave-desktop` | 0.0000 | 0.0000 | — | zed-industries/zed | main | — | 2026-05-12 |
| `cave-devlake` | 1.0000 | 0.6875 | 1.0000 | apache/incubator-devlake | v0.21.1 | a3e2b1f9c4d8 | 2026-05-28 |
| `cave-dns` | 1.0000 | 0.7917 | 1.0000 | coredns/coredns | v1.14.3 | 17fceec6d93f | 2026-05-28 |
| `cave-docdb` | 1.0000 | 0.9423 | 1.0000 | FerretDB/FerretDB | v2.0.0 | 2214721e51d6 | 2026-06-08 |
| `cave-docs` | 0.0000 | 0.0000 | — | backstage/backstage | v1.20.0 | d9a16db9d2be | 2026-05-12 |
| `cave-docs-site` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | — | 2026-05-12 |
| `cave-ebpf-common` | 0.0000 | 0.0000 | — | cilium/cilium | v1.14.0 | — | 2026-05-13 |
| `cave-erp` | 1.0000 | 0.8462 | 1.0000 | frappe/erpnext | v16.16.0 | 4d5c665e222f | 2026-05-28 |
| `cave-etcd` | 1.0000 | 0.5152 | 1.0000 | etcd-io/etcd | v3.7.5 | fa584c3d1850 | 2026-12-23 |
| `cave-falco` | 1.0000 | 0.7308 | 1.0000 | falcosecurity/falco | 0.43.1 | ce1de5597be0 | 2026-05-24 |
| `cave-flags` | 0.9692 | 0.8923 | 0.9692 | Unleash/unleash | v5.0.0 | 2010e5d34594 | 2026-05-28 |
| `cave-forensics` | 0.9545 | 0.6818 | 1.0000 | cilium/tetragon | v1.7.0 | 1de2ed8ebea1 | 2026-05-23 |
| `cave-gateway` | 0.9667 | 0.7333 | 1.0000 | Kong/kong | 3.9.1 | b724fc7154de | 2026-05-24 |
| `cave-gitleaks` | 1.0000 | 0.9000 | — | gitleaks/gitleaks | v8.29.1 | fb5d707e08fe | 2026-05-19 |
| `cave-gitops-config` | 1.0000 | 0.4839 | 1.0000 | argoproj/argo-cd | v3.4.2 | 0dc6b1b57dd5 | 2026-05-29 |
| `cave-ha` | 1.0000 | 0.8952 | 1.0000 | etcd-io/etcd | v3.7.5 | fa584c3d1850 | 2026-12-23 |
| `cave-hermes` | 0.9531 | 0.9531 | 1.0000 | NousResearch/hermes-agent | v2026.5.16 | a91a57fa5a13 | 2026-05-24 |
| `cave-iceberg` | 1.0000 | 0.7083 | 1.0000 | apache/iceberg-rust | v0.9.1 | a78bd0dd0273 | 2026-05-30 |
| `cave-identity` | 1.0000 | 0.7200 | — | spiffe/spire | v1.15.0 | b7db9650aa98 | 2026-05-24 |
| `cave-incidents` | 1.0000 | 0.6429 | 1.0000 | grafana/oncall | v1.10.0 | 73a073d3d146 | 2026-05-30 |
| `cave-infra` | 1.0000 | 0.7917 | 1.0000 | hashicorp/terraform | v1.12.1 | 33aa0f719b08 | 2026-05-28 |
| `cave-kamaji` | 1.0000 | 0.8636 | — | clastix/kamaji | v1.0.0 | f4c0cec4f9e6 | 2026-06-07 |
| `cave-karpenter` | 1.0000 | 0.8800 | — | kubernetes-sigs/karpenter | v1.4.0 | db8df23ffb0b | 2026-06-07 |
| `cave-keda` | 1.0000 | 0.9032 | 1.0000 | kedacore/keda | v2.16.1 | ce14b239e030 | 2026-06-08 |
| `cave-kernel` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | — | 2026-05-12 |
| `cave-knative` | 1.0000 | 0.8667 | — | knative/serving | knative-v1.22.0 | 370ad5a2a599 | 2026-05-24 |
| `cave-kube-proxy` | 1.0000 | 0.9412 | 1.0000 | kubernetes/kubernetes | v1.36.0 | ecf6decece6a | 2026-05-24 |
| `cave-kubelet` | 1.0000 | 0.9487 | 1.0000 | kubernetes/kubernetes | v1.36.0 | ecf6decece6a | 2026-05-28 |
| `cave-kubevirt` | 1.0000 | 1.0000 | 1.0000 | kubevirt/kubevirt | v1.8.2 | 3203e9d1ce77 | 2026-05-21 |
| `cave-lakehouse` | 1.0000 | 0.9348 | 1.0000 | apache/iceberg-rust | 0.4.0 | d93e5e822ebf | 2026-05-28 |
| `cave-ledger` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | — | 2026-05-12 |
| `cave-lint` | 0.0000 | 0.0000 | — | SonarSource/sonarqube | v10.3.0 | 8ec3ffdc75f7 | 2026-05-12 |
| `cave-llm-gateway` | 1.0000 | 0.5652 | 1.0000 | BerriAI/litellm | v1.85.1 | — | 2026-05-24 |
| `cave-llm-tracker` | 1.0000 | 0.6471 | 1.0000 | LordGnomish/cave-runtime | 2026-05-21 | — | 2026-05-24 |
| `cave-local-llm` | 1.0000 | 0.9677 | 1.0000 | ollama/ollama | v0.3.0 | bbf8f102ee06 | 2026-05-30 |
| `cave-logs` | 1.0000 | 0.8750 | 1.0000 | grafana/loki | v3.4.0 | 24084b3dd801 | 2026-05-28 |
| `cave-mesh` | 1.0000 | 0.9730 | — | istio/istio | 1.30.0 | badd809ed7d5 | 2026-05-19 |
| `cave-metrics` | 1.0000 | 0.9000 | 1.0000 | prometheus/prometheus | v3.3.0 | 3c49e69330ce | 2026-05-28 |
| `cave-net` | 0.9853 | 0.9851 | 1.0000 | cilium/cilium | v1.20.6 | 377d3a6afa35 | 2026-05-28 |
| `cave-oncall` | 1.0000 | 0.8889 | — | grafana/oncall | v1.10.0 | 73a073d3d146 | 2026-05-19 |
| `cave-pam` | 1.0000 | 0.6875 | 1.0000 | gravitational/teleport | v17.0.4 | 627fdd550bce | 2026-05-30 |
| `cave-permission` | 1.0000 | 0.4091 | 1.0000 | casbin/casbin | v3.10.0 | 0fe9505818b1 | 2026-05-30 |
| `cave-pii` | 0.0000 | 0.0000 | — | microsoft/presidio | v2.2.0 | d6770e8f965e | 2026-05-12 |
| `cave-pipelines` | 1.0000 | 0.6842 | 1.0000 | tektoncd/pipeline | v0.55.0 | e59ee42163de | 2026-05-30 |
| `cave-pki` | 0.0000 | 0.0000 | — | smallstep/certificates | v0.30.2 | 6e8ec6140523 | 2026-05-12 |
| `cave-policy` | 1.0000 | 0.6154 | 1.0000 | open-policy-agent/opa | v1.16.2 | 85f6d990d190 | 2026-05-30 |
| `cave-portal` | 1.0000 | 0.8687 | 1.0000 | backstage/backstage | v1.50.3 | 3e08f45c2b91 | 2026-05-28 |
| `cave-portal-api` | 0.0000 | 0.0000 | — | backstage/backstage | v1.50.4 | 61fbc82cb8db | 2026-05-12 |
| `cave-portal-web` | 0.0000 | 0.0000 | — | backstage/backstage | v1.50.4 | 61fbc82cb8db | 2026-05-12 |
| `cave-profiler` | 0.0000 | 0.0000 | — | grafana/pyroscope | v1.3.0 | 87ad94c08f8e | 2026-05-12 |
| `cave-quorum` | — | — | — | — | — | — | — |
| `cave-rdbms` | 1.0000 | 0.9130 | 1.0000 | postgres/postgres | 16.0 | c372fbbd8e91 | 2026-05-28 |
| `cave-rdbms-operator` | 1.0000 | 1.0000 | — | cloudnative-pg/cloudnative-pg | 1.24.0 | 5fe5bb6b9292 | 2026-05-21 |
| `cave-registry` | 0.0000 | 0.0000 | — | distribution/distribution | v3.1.1 | 9a8d98b67974 | 2026-05-12 |
| `cave-rights` | — | — | — | — | — | — | — |
| `cave-rollouts` | 0.9677 | 0.6774 | 0.9677 | argoproj/argo-rollouts | v1.9.0 | 838d4e792be6 | 2026-05-28 |
| `cave-runbook` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | — | 2026-05-12 |
| `cave-runtime` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | — | 2026-05-12 |
| `cave-runtime-tracker` | 1.0000 | 1.0000 | — | LordGnomish/cave-runtime | 2026-06-07 | — | 2026-06-07 |
| `cave-sandbox` | 1.0000 | 0.7458 | 1.0000 | google/gvisor | release-20260520.0 | d8751e5ab677 | 2026-05-24 |
| `cave-sbom` | 1.0000 | 0.7778 | 1.0000 | DependencyTrack/dependency-track | v4.11.6 | — | 2026-05-28 |
| `cave-scaffold` | 0.0000 | 0.0000 | — | backstage/backstage | v1.20.0 | d9a16db9d2be | 2026-05-12 |
| `cave-scan` | 1.0000 | 0.9171 | 1.0000 | SonarSource/sonarqube | v10.4.1 | edc71bbf8706 | 2026-05-28 |
| `cave-scan-db` | 1.0000 | 0.7600 | 1.0000 | aquasecurity/trivy-db | v0.0.0-20260218021500-2034dd8a | 2034dd8a | 2026-05-28 |
| `cave-scheduler` | 1.0000 | 0.7586 | 1.0000 | kubernetes/kubernetes | v1.36.0 | ecf6decece6a | 2026-05-24 |
| `cave-search` | 1.0000 | 0.7880 | 1.0000 | manticoresoftware/manticoresearch | 25.8.2 | 295d1358c98d | 2026-05-29 |
| `cave-secrets` | 1.0000 | 0.4848 | 1.0000 | trufflesecurity/trufflehog | v3.63.7 | 1cc41e2c7570 | 2026-05-30 |
| `cave-security` | 1.0000 | 0.6765 | 1.0000 | falcosecurity/falco | v0.36.0 | ee56a5c4e4af | 2026-05-30 |
| `cave-sign` | 1.0000 | 0.5385 | 1.0000 | sigstore/cosign | v3.0.6 | f1ad3ee95231 | 2026-05-28 |
| `cave-slo` | 1.0000 | 0.8333 | 1.0000 | nobl9/nobl9-go | v0.126.1 | 19337b2e4d1e | 2026-05-29 |
| `cave-status` | 0.0000 | 0.0000 | — | louislam/uptime-kuma | v1.23.0 | 9564550d5fd0 | 2026-05-12 |
| `cave-store` | 1.0000 | 0.8000 | 1.0000 | minio/minio | RELEASE.2025-04-22T22-12-26Z | 0d7408fc9969 | 2026-05-29 |
| `cave-streams` | 1.0000 | 1.0000 | 1.0000 | apache/kafka | 4.2.0 | a18251bae0b8 | 2026-05-30 |
| `cave-techdocs` | 0.0000 | 0.0000 | — | backstage/backstage | v1.50.4 | 61fbc82cb8db | 2026-05-12 |
| `cave-trace` | 1.0000 | 0.6316 | 1.0000 | jaegertracing/jaeger | v1.52.0 | 9866eba85aed | 2026-05-30 |
| `cave-tracing` | 0.0000 | 0.0000 | — | jaegertracing/jaeger | v2.17.0 | b5be18b10053 | 2026-05-12 |
| `cave-tracker` | 1.0000 | 0.7500 | 1.0000 | makeplane/plane | v1.3.0 | cf696d200d3e | 2026-05-28 |
| `cave-upstream` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | — | 2026-05-12 |
| `cave-upstream-watchd` | 0.0000 | 0.0000 | — | LordGnomish/cave-runtime | v0.1.0 | v0.1.0 | 2026-05-19 |
| `cave-uptime` | 1.0000 | 0.7000 | 1.0000 | louislam/uptime-kuma | v1.23.13 | 2778929f7457 | 2026-05-30 |
| `cave-vault` | 1.0000 | 0.5625 | — | openbao/openbao | v2.5.4 | 4f6d47246a05 | 2026-06-07 |
| `cave-vulns` | 1.0000 | 0.9000 | 1.0000 | DefectDojo/django-DefectDojo | v2.58.2 | — | 2026-05-28 |
| `cave-workflows` | 1.0000 | 0.7143 | 1.0000 | argoproj/argo-workflows | v4.0.5 | 0ab1452144d8 | 2026-05-28 |
