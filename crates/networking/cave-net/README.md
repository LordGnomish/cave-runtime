# cave-net

The network of the pods of a node, and a model of Cilium.

## Status

- `src/pod_network/` gives real pods a real network on one Linux node: a
  bridge, addresses, mapped ports and network policies, or the CNI plugins of
  an operator. See
  `docs/pod-network.md`.
- Everything else (`src/cilium/`, `src/ebpf_sim/`, `src/dataplane.rs`) is a
  model in memory. It reaches no kernel: services lead nowhere and the policies
  stored there filter nothing.

The ratios in `parity.manifest.toml` count directories of Cilium that have a
counterpart in the model or a reason to be left out. They say nothing about
what works on a node.

## Upstream

- [cilium/cilium](https://github.com/cilium/cilium) (License: Apache-2.0), tracked at version `v1.19.3`.


## Public surface

See `src/lib.rs` for the public surface. The crate manifest
(`Cargo.toml`) and the parity manifest (`parity.manifest.toml`) are
the authoritative descriptions of what is in scope.

## License

AGPL-3.0-or-later (matches workspace policy).

## See also

- `parity.manifest.toml` — file-by-file upstream mapping
- `docs/PARITY_INDEX.md` — workspace-wide fill / honest ratios
- `docs/architecture/workspace-topology.md` — where this crate sits
