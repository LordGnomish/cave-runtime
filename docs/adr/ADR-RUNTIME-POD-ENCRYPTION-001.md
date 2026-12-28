# ADR-RUNTIME-POD-ENCRYPTION-001: encryption between the nodes of a pod network

**Status:** Proposed

**Date:** 2026-12-24

**Author:** autopilot. The owner has to decide, because of the key exchange (see
the open questions)

**Scope:** `cave_net::pod_network`

**Related:** [ADR-RUNTIME-SANDBOX-NO-FFI-001][ffi], which asks for work on the
kernel in another process; [ADR-RUNTIME-TLS-PROVIDER-001][tls], which has a
hybrid key exchange for TLS; [ADR-RUNTIME-NODE-PROGRAMS-001][programs], by which
programs of the node change its network

## Context

Pods of different nodes reach each other over a route or a VXLAN tunnel.
Neither encrypts, and nodes know each other by their addresses, so the network
between them has to be a trusted one. Cilium offers IPsec and WireGuard for
other networks. The question was what it takes here, with keys that stay on
their node and without a new library.

## Decision

1. **WireGuard of the kernel,** set up by the programs `ip` and `wg`, as the
   rest of the pod network is by `ip`, `bridge` and `nft`.
2. **It is off by default.** `encrypt` switches it on, for all nodes of a
   cluster.
3. **One interface, `cave0w`, leads to all other nodes,** near and far. There is
   no VXLAN inside, for the packets need no Ethernet frames.
4. **A node is a peer with its pod ranges as `allowed-ips`.** So the kernel
   takes a packet of a pod only from the node that has the range of that pod.
5. **The private key is made by `wg` on the node** and written to a file with
   mode 0600. This program tells `wg` the name of the file and does not read it.
   Only the public key leaves the node. Whoever tells a node of the others
   (`NodeInfo`) tells their public keys, too. The session keys are the business
   of WireGuard, which agrees on new ones every two minutes.
6. **Nothing goes out in clear instead.** Rules of nftables drop what is for a
   pod range of another node and does not leave by `cave0w`, and what says it is
   from there and has come in another way. So nothing leaves while a node has no
   key yet, while the others do not know its new one, or when `wg` fails.
7. **A node that cannot be reached is named,** with the reason, in the answer of
   `apply_nodes` and in `warnings`. A node that does not encrypt, and is told the
   key of one that does, says that as well.

## Rationale

- nftables decides about packets and changes addresses; it has nothing that
  encrypts. In the kernel, WireGuard, IPsec and MACsec do.
- No new library, no unsafe code. New on a node is one package,
  `wireguard-tools`, and only where `encrypt` is on.
- Point 4 comes for free with WireGuard, and point 6 took two small chains.

## Alternatives considered

- **IPsec with `ip xfrm`.** It needs no other program, but keys that both ends
  know. They would have to go from node to node, or IKE would be needed, a
  daemon of its own. Cilium keeps such a key in a Secret for all nodes.
- **MACsec.** It works within one Ethernet network, not through a router.
- **WireGuard in this process,** with a library such as `boringtun`. A new
  dependency, and every packet would take the way through this program.
- **Netlink in place of `wg`.** It would save the package, for a few hundred
  lines of our own, and the private key would be in our memory.
- **VXLAN inside WireGuard,** as Cilium does it in its tunnel mode. It takes 50
  bytes more from each packet and gives nothing here.

## Consequences

### Positive

- The network between the nodes need not be a trusted one for what pods send
  each other.

### Negative / accepted cost

- **Room:** 60 bytes of each packet over IPv4 and 80 over IPv6. VXLAN takes 50
  and 70, a route none.
- **Speed:** not measured on a real computer. In an emulated one, where
  arithmetic is slow, one connection moved 0.02 to 0.06 Gbit/s, against 0.1
  through VXLAN and 0.3 over a route.
- **Kernel:** 5.6 or later, with the module `wireguard`. Linux 7.1, which
  ADR-RUNTIME-NODE-PROGRAMS-001 asks for, has it.
- While it is switched on or off, or when a node has a new key, pods of
  different nodes do not reach each other until all nodes know it.
- What goes to the address of a node is not encrypted by this, nor what a node
  sends that has it switched off. The other side does not take the latter.
- Before a node has been told of the others for the first time, it does not know
  their ranges, and point 6 cannot hold for them.

### Open questions

- **Who tells the keys.** The node could write its public key into its own node
  object, as an annotation, as Cilium does with `CiliumNode`. Whoever may change
  the node objects decides then which key counts; that is so for the pod ranges
  already.
- **X25519 alone.** What is recorded can be read once a computer solves such
  curves. WireGuard can mix in a secret that two nodes share; nodes could agree
  on it over TLS, which has ML-KEM-768 here. Until then this is weaker than what
  the TLS record asks for, and gate 5 (PQC primitives only) is not met. Is it
  better than no encryption until then, or does it wait for that secret?
- **New keys for the nodes from time to time.** Today by hand: delete the file,
  open the network, tell the others. Until they know the new key, the pods of
  that node do not reach those of others.

## Affected crates

`cave-net`; later `cave-runtime`, which tells the nodes and their keys.

[programs]: ADR-RUNTIME-NODE-PROGRAMS-001.md
[ffi]: ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md
[tls]: ADR-RUNTIME-TLS-PROVIDER-001.md
