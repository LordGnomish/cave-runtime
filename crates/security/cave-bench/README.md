# cave-bench

K8s security benchmarks — kube-bench v0.15.5 (CIS) + kubescape v4.0.8 (NSA + MITRE ATT&CK) deep-port

## Status

Tracked by `parity.manifest.toml`. Current fill ratio: **1.0000** (honest: 0.7273). Tier **C**.

## Upstream

- [aquasecurity/kube-bench](https://github.com/aquasecurity/kube-bench) (License: Apache-2.0), tracked at version `v0.15.5`.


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
