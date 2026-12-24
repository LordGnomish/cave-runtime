# ADR-RUNTIME-NODE-PROGRAMS-001: containers and networks by programs of the node

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** cave-cri, cave-kubelet, cave-net and cave-kube-proxy

**Related:** [ADR-RUNTIME-SANDBOX-NO-FFI-001][no-ffi],
[ADR-RUNTIME-STACK-001][stack], [ADR-001][adr-001]

## Context

Since 23 December 2026 containers run apart from the computer they are on
([#67][67]), pods run as a kubelet has them ([#73][73]), and they have
addresses, services, names and network policies ([#68][68], [#72][72],
[#88][88]). None of these pull requests had a record. `cave-runtime` starts
these parts with [#94][94].

Two decisions of the owner say how that can be done. By
ADR-RUNTIME-SANDBOX-NO-FFI-001 there is no unsafe code and no foreign function
interface, and a program outside does what the kernel has to do. By
ADR-RUNTIME-STACK-001 the kernel and the programs around it are to be our own
one day, and a computer with another Linux is what there is until then.

## Decision

1. **An OCI runtime creates the containers.** It is a program of the node: the
   one that `CAVE_OCI_RUNTIME` names, or else the first that is there of `runc`,
   `crun` and `youki`. Images, layers, the specification, the log and the end
   are the work of cave-cri.
2. **`ip` and `bridge` make interfaces and routes, and `nft` loads the rules for
   packets,** a whole change in one step. `conntrack` helps where it is
   installed. If `/etc/cni/net.d` has a configuration, the CNI plugins that it
   names take the place of our bridge.
3. **There is no unsafe code of ours in the four crates.** A call of the kernel
   that has to be made here goes through `rustix` or `nix`. `cave-cri` and
   `cave-kubelet` have `#![forbid(unsafe_code)]`; `cave-net` and
   `cave-kube-proxy` get it.
4. **The programs come from the distribution.** Neither a release nor the image
   has them. If one is missing, the server starts without pods, and one line
   says what is not there.
5. **The kernel is Linux 7.1 with cgroups of version 2** (gate 5 and ADR-001).
   What is there works from 5.6 on, because nothing newer is called; from now on
   no code is added for older ones. The code for cgroups of version 1, which
   came with #67 and #73, goes before the first release that has programs. In CI
   "Real containers and networks" tries version 2 already.
6. **What takes their place one day keeps the way they are called.** A runtime
   of ours has the operations of the OCI specification (`create`, `start`,
   `state`, `kill`, `delete`), so an operator can go on naming `runc`. It is
   built when section 5 of ADR-RUNTIME-SANDBOX-NO-FFI-001 is met: a crate that
   keeps the unsafe code apart, for which there is a record, or a way that needs
   none. Until then nothing of `runc` or `nft` is written a second time here.

What changes then are `oci_runtime.rs` of cave-cri, `tools.rs` and `cni.rs` of
cave-net, and `nft.rs` and `flows.rs` of cave-kube-proxy, which call the
programs.

## Alternatives considered

- **containerd or CRI-O on the node.** cave-cri is there to do what containerd
  does. There would be two of them.
- **`libcontainer`, the library of youki.** It has unsafe code, asks for
  `libseccomp`, which is in C, and splits off from the process that calls it,
  which here is the whole server.
- **A library for nftables or netlink.** Those for nftables are in C or need
  unsafe code, and with netlink for the rest there would be two ways to do one
  thing ([pod network][why-net], [services][why-svc]).
- **iptables.** On a current computer it writes rules of nftables itself, in an
  older language. The one that does not (`iptables-legacy`) is what gate 5
  leaves out.
- **eBPF, as Cilium has it.** Something has to load the programs into the
  kernel, and that is unsafe code or a library that has it.

## Consequences

### Positive

- A program that fails is not a failure of the server, and containers go on
  while the server is started again.
- `runc list`, `nft list ruleset` and `ip` show an operator what is there.

### Negative / accepted cost

- A node needs packages beside our program: it is not the one artifact yet that
  ADR-RUNTIME-STACK-001 wants.
- Distributions have different versions of them. Tried are `runc` 1.5.3, `crun`
  1.14.1 and `nft` 1.0.9, on Linux 6.8, 6.18 and, in CI, 7.0. `youki` and Linux
  7.1 are not tried.
- Every step starts a program. On four cores a hundred pods get their network in
  one to two seconds, a change of a policy takes 45 ms among 50, and at a start
  the rules for 1,000 services take half a second, and those for 5,000 take 13.
- Each container has one more process that stays with it, and a unit for systemd
  needs `KillMode=process` and `Delegate=yes`.
- Without the code for version 1, the autopilot can try limits of containers in
  CI only: the computers it works on have version 1.

### Open questions

- For the owner: `README.md` and ADR-001 name eBPF for the network. Is that
  still the aim, or is `nft` the answer?

## Looked at again

- when ADR-RUNTIME-SANDBOX-NO-FFI-001 changes, or a library for nftables is
  there that has no C and no unsafe code;
- when 1,023 pods on a bridge or 5,000 services are not enough;
- before v1.0 in any case.

[67]: https://github.com/LordGnomish/cave-runtime/pull/67
[68]: https://github.com/LordGnomish/cave-runtime/pull/68
[72]: https://github.com/LordGnomish/cave-runtime/pull/72
[73]: https://github.com/LordGnomish/cave-runtime/pull/73
[88]: https://github.com/LordGnomish/cave-runtime/pull/88
[94]: https://github.com/LordGnomish/cave-runtime/pull/94
[adr-001]: ADR-001-sovereign-bare-metal-hosting.md
[no-ffi]: ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md
[stack]: ADR-RUNTIME-STACK-001-cave-runtime-stack-architecture.md
[why-net]: ../pod-network.md#why-programs-and-not-a-library
[why-svc]: ../services-and-names.md#why-a-program-and-not-a-library
