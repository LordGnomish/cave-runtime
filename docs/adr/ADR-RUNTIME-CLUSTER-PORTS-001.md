# ADR-RUNTIME-CLUSTER-PORTS-001: the ports of a cluster, and who may use them

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** cave-apiserver, cave-etcd, cave-kubelet, and the cluster part of
cave-runtime

**Related:** [ADR-MULTI-TENANT-001](ADR-MULTI-TENANT-001.md),
[ADR-RUNTIME-CERT-LIFECYCLE-001][certs]

## Context

`cave-runtime cluster init` makes a cluster whose nodes have the apiserver on
port 6443 and etcd on port 2379. On 23 and 24 December 2026 it was settled who
is let in there and what they may do ([#62][62], [#63][63]), and that port 2379
speaks as etcd does ([#76][76], [#91][91], [#100][100], [#101][101]). This is
the public interface of two tier-1 modules, and it had no record.

What an operator does with it is in the [runbook][runbook], and what a client of
etcd gets in [CLIENTS.md][clients] and [AUTH.md][auth]. Here is what was chosen,
and why.

## Decision

1. **The ports are those of Kubernetes and of etcd, with TLS.** Port 8080, where
   the portal and `cavectl` come in with a token, is another matter.
2. **Who somebody is, their certificate says, and nothing in a request.** It has
   to be from the authority of the cluster. The common name is the user and the
   organizations are the groups, as in Kubernetes.
3. **Without a certificate** 6443 answers seven paths: health, version, the
   certificate of the authority, and the two by which a new node comes in with a
   token. 2379 makes no connection.
4. **What somebody may do on 6443, the roles and bindings say** that are in the
   apiserver at the moment of the request, as in Kubernetes. `system:masters`
   needs none, and a node may do what a node needs. A path that
   `cave_apiserver::access` has no decision about is refused.
5. **2379 is for the control plane:** its nodes, the administrator and
   `system:masters`. The users and permissions of etcd count on top of that,
   with the sign-in of etcd.
6. **2379 speaks the gRPC of the etcd release** that `parity.manifest.toml`
   names, 3.7.5 today, and its answers are compared with those of that release.
   What is missing is refused with `Unimplemented` and stands in CLIENTS.md.
   Nothing is answered as if it had been done.
7. **With several nodes a write to 2379 goes through Raft or is refused.** So
   far put and delete go through it.
8. **What the nodes of a control plane say to each other is not a public
   interface.** It goes over 6443 with the certificate of the node. One from
   before #63 has none and is not heard, so all of them get that update
   together.
9. **A new node comes in with a token and gets a certificate with its name.** It
   is good for a year and for a client only, whatever else was asked for.
10. **A node that runs pods has two ports more** ([#73][73], started by
    [#94][94]). On 10250 the kubelet gives logs and figures over TLS. A
    certificate of the cluster or the apiserver says who somebody is, and the
    apiserver says what they may, as in Kubernetes. On 53, at the first address
    of the range of its pods, the pods ask for the names of the cluster.

## Alternatives considered

- **Tokens on 6443 as well,** which Kubernetes has for service accounts and for
  people. A pod needs one to ask the apiserver. That is not there yet, and gets
  a record when it comes, because it is a second way to say who somebody is.
- **Every certificate of the cluster opens 2379.** Then each node could read
  every key.
- **HTTP with JSON alone on 2379,** as before #76. `etcdctl` and kube-apiserver
  speak gRPC and nothing else.

## Consequences

### Positive

- `kubectl` and `etcdctl` use the ports as they are, and a kube-apiserver 1.38.0
  runs on this etcd.
- A route that is new answers nobody until there is a decision about it: the
  test `tests/access.rs` of cave-apiserver walks all of them.

### Negative / accepted cost

- Whatever used the ports without a certificate needs one since #63, a check of
  the health of etcd included. That came in one step, and without time for
  comments.
- There is no list of certificates that no longer count, so those of people get
  a short life.
- The update to #63 stops all nodes of a control plane.

### Open questions

- How a control plane is updated one node after the other, which `README.md`
  promises, is not settled.
- For the owner: ADR-MULTI-TENANT-001 wants every key of etcd below
  `/t/<tenant>/`. `etcdctl` and kube-apiserver send their keys without that, and
  point 6 follows them. Which of the two counts?
- For the owner: ADR-RUNTIME-CERT-LIFECYCLE-001 wants hybrid certificates with
  ML-DSA and lives of an hour to 30 days. Those of `cluster init` are ECDSA
  (P-256) and good for a year. Go has ML-DSA in its TLS since 1.27, alone and
  not as a hybrid; `kubectl` 1.38.0 is built with [1.27.5][go-k8s] and `etcdctl`
  3.7.5 with [1.26.12][go-etcd]. Do the certificates go first, or the clients?

## Looked at again

- with each new release of etcd, for point 6;
- when tokens come to 6443, or the nodes share the objects of the apiserver;
- before v1.0 in any case.

[62]: https://github.com/LordGnomish/cave-runtime/pull/62
[63]: https://github.com/LordGnomish/cave-runtime/pull/63
[73]: https://github.com/LordGnomish/cave-runtime/pull/73
[76]: https://github.com/LordGnomish/cave-runtime/pull/76
[91]: https://github.com/LordGnomish/cave-runtime/pull/91
[94]: https://github.com/LordGnomish/cave-runtime/pull/94
[100]: https://github.com/LordGnomish/cave-runtime/pull/100
[101]: https://github.com/LordGnomish/cave-runtime/pull/101
[auth]: ../../crates/compute/cave-etcd/AUTH.md
[certs]: ADR-RUNTIME-CERT-LIFECYCLE-001-sovereign-cert-hierarchy-pqc-acme.md
[clients]: ../../crates/compute/cave-etcd/CLIENTS.md
[go-etcd]: https://github.com/etcd-io/etcd/blob/v3.7.5/.go-version
[go-k8s]: https://github.com/kubernetes/kubernetes/blob/v1.38.0/.go-version
[runbook]: ../runbook/04-kubernetes-infrastructure.md#413-a-cluster-of-cave-runtime
