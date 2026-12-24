# ADR-RUNTIME-KUBERNETES-OBJECTS-001: objects as Kubernetes has them

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** cave-apiserver, and what cave-runtime and `cavectl` have of its
objects

## Context

Until 23 December 2026 the apiserver had types of its own. Their fields had
other names than in Kubernetes, all were required, and one that the server did
not know was lost. Of 240 requests that a kube-apiserver 1.34 had answered, 238
got another answer here ([#70][70]). `kubectl apply` could not work with that.

[#58][58], [#70][70] and [#93][93] changed the store, the form of the objects
and the API. All of that is the public interface of a tier-1 module, and there
was no record.

## Decision

1. **An object is the JSON of Kubernetes, and it is kept whole,** with the
   fields that no part of this program reads. The Rust types in `resources.rs`
   are views of it: what a controller reads, changes and writes loses nothing.
2. **What is known about the fields comes from one schema.**
   `schema/generate.go` makes it from the types of `k8s.io/api` and the OpenAPI
   of one release: names, types, numbers in protobuf, what is required, by which
   key a list is merged. Nobody writes it by hand. Defaults and checks are code
   after files of Kubernetes, which it names.
3. **What is right, a kube-apiserver of that release says.** The answers to 465
   requests about 32 kinds are recorded, with the scripts that asked. The test
   sends the same requests here and compares everything but uids, times,
   versions and addresses. For 33 of them only the code and the reason count,
   and why stands beside them. A new kind comes with its recorded answers.
4. **One release counts for all of it:** the schema, the default roles, the
   recorded answers and the files that the code follows. They change in one pull
   request. Today that is 1.34, and it is not the newest: gate 6 asks for
   1.38.0, of 16 December 2026, and that step comes next. The manifests of the
   crates name 1.36.0, and the tests in CI run the programs of 1.38.0. After the
   step they are one.
5. **An apply is done by the server,** with managed fields and conflicts, after
   structured-merge-diff v6.3.0. `cavectl apply` sends nothing else. JSON patch,
   merge patch and strategic merge patch are there as well, for `kubectl`.
6. **Bodies are JSON, YAML or protobuf, and answers are JSON or YAML.**
7. **The apiserver has a store of its own** and does not keep its objects in
   etcd. One counter gives the versions, and whoever writes with an outdated one
   gets a 409. That was so before and stays until the nodes of a control plane
   share their objects. How they do that, by Raft or in etcd, gets a record.

## Alternatives considered

- **The types of `k8s-openapi` as what is stored.** They drop a field that they
  do not know, and do not say so. They have no defaults, do not say how a patch
  merges a list, and their version would decide which Kubernetes this server is.
  They are the client in the tests instead.
- **Types of our own, corrected.** 306 types of Kubernetes stand behind the 32
  kinds, and each release changes some.
- **JSON without a schema.** Then nothing says what is wrong in an object, or
  how a strategic patch merges a list.
- **Porting the tests of kube-apiserver alone.** They are in Go and call its
  functions. They say little about what a client gets.

## Consequences

### Positive

- `kubectl`, `cavectl` and the `kube` library work with one form of the objects,
  and a field that Kubernetes has is not lost.
- A step to a newer release shows what changes: the schema and the recorded
  answers differ, line by line.

### Negative / accepted cost

- Whoever used the old names of the fields has to change since #70. Its text has
  a table of what is different.
- The schema has 144 KB and is in the program. The recorded answers have 607 KB.
- Recording needs a kube-apiserver and an etcd of that release, and somebody who
  runs the scripts.
- Each node of a control plane has its own objects for now, roles included
  ([runbook][runbook]).

### Open questions

- For the owner: gate 1 asks for the ported test of the upstream first. Do the
  recorded answers of the upstream count for that?

## Looked at again

- with the step to 1.38, and at each release of Kubernetes after that;
- when the nodes of a control plane share their objects;
- before v1.0 in any case.

[58]: https://github.com/LordGnomish/cave-runtime/pull/58
[70]: https://github.com/LordGnomish/cave-runtime/pull/70
[93]: https://github.com/LordGnomish/cave-runtime/pull/93
[runbook]: ../runbook/04-kubernetes-infrastructure.md#letting-somebody-in
