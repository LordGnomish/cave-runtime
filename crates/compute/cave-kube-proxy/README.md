# cave-kube-proxy

The addresses of services on a node.

`cave_kube_proxy::service_rules` watches the apiserver and keeps the rules of
nftables for ClusterIP, node ports, external addresses and load balancers up to
date: [docs/services-and-names.md](../../../docs/services-and-names.md). The other
modules are a model of parts of kube-proxy in memory; nothing loads what they
return.

## Status

The model is tracked by `parity.manifest.toml`. Current fill ratio: **1.0000** (honest: 0.9412). Tier **B**.

## Upstream

This crate has no single upstream — see `parity.manifest.toml` for details
(or, for infra-only crates, the in-tree design notes).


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
