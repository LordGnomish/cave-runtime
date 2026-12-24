# cave-dns

A DNS server with plugins after the model of CoreDNS, and the names of the
services of a cluster.

`cave_dns::cluster` watches the apiserver and answers for the zone of the
cluster: [docs/services-and-names.md](../../../docs/services-and-names.md). It does
not use the plugins. The plugin `kubernetes` only knows the services there were
at its start.

## Status

Tracked by `parity.manifest.toml`. Current fill ratio: **0.9583** (honest: 0.7500). Tier **C**.

## Upstream

- [coredns/coredns](https://github.com/coredns/coredns) (License: Apache-2.0), tracked at version `v1.14.3`.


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
