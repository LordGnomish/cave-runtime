# cave-gitleaks

Secret scanner — Gitleaks-parity rule engine (regex + entropy + allowlist), JSON/SARIF reporters, git-history walker

## Status

Tracked by `parity.manifest.toml`. Current fill ratio: **1.0000** (honest: 0.9000). Tier **C**.

## Upstream

- [gitleaks/gitleaks](https://github.com/gitleaks/gitleaks) (License: MIT), tracked at version `v8.29.1`.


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
