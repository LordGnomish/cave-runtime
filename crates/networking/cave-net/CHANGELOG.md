# Changelog — cave-net

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `pod_network`: a network for the real pods of one node. `attach` gives a
  network namespace an address of the pod range, a wire to a bridge, a way out
  and ports of the node; `detach` takes them away; the addresses are kept in a
  file over a restart, and what a crash left is removed at the next start. CNI
  plugins are used when an operator has configured some. Linux only, not yet
  called by the kubelet; see `docs/pod-network.md`. Programs and plugins that
  hang, a full disk, a bridge that was deleted and a second data folder are
  dealt with, and the rules are changed in place.
- Pods on several nodes reach each other with their own addresses, by routes or
  a VXLAN tunnel, from the nodes that somebody tells.
- Network policies (networking.k8s.io/v1) are kept for the pods of a node, from
  a state of the cluster that somebody tells; `POST /api/net/check` answers from
  the rules that are loaded. All packets of pods go through the node.
- The UDP port of the tunnel is for the nodes, an `ipBlock` is written as the
  ranges that its exceptions leave, and the flows of a pod that goes are
  forgotten on every node. A `conntrack` that fails keeps no pod from going.
- Trouble around the pod network: a disk without any room, a tunnel that cannot
  be made, a node with a new range, a second network on the node and a repair
  that fails are dealt with. Warnings are logged when they change.
- The model of Cilium follows v1.20.6 in what others can see: metrics, reserved
  identities, drop reasons and defaults. Many names and codes were wrong before.
  `PARITY_REPORT.md` says what was compared and what was not.
- Network policies pass every case of Kubernetes 1.38, over TCP, UDP and SCTP.
  Tested with the CNI plugins 1.10.0, `nft` 1.1.7, `conntrack` 1.4.9 and Linux
  7.4.
- `encrypt` in the settings of the pod network: what goes to the pods of other
  nodes is encrypted with the WireGuard of the kernel, or does not go. It needs
  the program `wg`. `NodeInfo` has a `public_key` for it, and `NodeNetwork` says
  that of its node.
- The routes say what is so: `GET /api/net/pods` lists the pods of that network
  (503 while it is not running), and nobody gets an address over HTTP any
  more. The model of policies looks at peers, ports, egress and every policy, and its addresses
  are no longer given out twice.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
