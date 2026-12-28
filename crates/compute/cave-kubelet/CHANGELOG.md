# Changelog — cave-kubelet

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The provider of cryptography for TLS is the one of `cave_core::tls`, with the
  same groups; a client offers `X25519` before `secp384r1` now.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.
- `CpuManager` gives a released CPU back to the NUMA node it belongs to.
- A pod that is given to a node runs there. `node::run` is the kubelet, and
  `docs/pods.md` says what it needs, what works and what does not yet. The
  program `cave-kubelet` is there to try it out, and `cave-runtime --run-pods` has
  it in it.
- `NodeConfig::shown`: `/api/kubelet` shows the pods and the conditions that the
  kubelet of the program knows.
- `ServerConfig::listen` in place of `address`: `Listen::AtNode` opens the port at the
  address of the node, as soon as it has one, and nowhere else.
- What still runs in a sandbox that is lost is stopped before the pod gets a new
  one.
- `/api/kubelet` has no made-up pods any more. The calls that made, started,
  stopped and removed them answer 501, and the status is measured.
- What takes long or does not answer holds up neither a pod nor its end: a step
  during which `activeDeadlineSeconds` passes, a `preStop` hook before a new
  start, an engine that is silent for a while, a network that does not take an
  address back, a clock that is set back. A pod has three sandboxes at most that
  wait to be given back.
- A pod whose object says `Failed` or `Succeeded` is stopped if it still runs.
- A probe that could not be made says nothing about the container.
- The log and the last words of a container go together with it. The last
  container and the one before it are kept.
- An update is looked at like a new pod, and the port leaves room for the pods.
- A node without an address looks for one until it has it, and one whose
  apiserver has no leases asks for them less often. Events that repeat count
  among those that can be written about a pod.
- `Runtime::state` and `Runtime::wait` have an error of their own, which says
  whether there is no such container or nobody knows just now.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
