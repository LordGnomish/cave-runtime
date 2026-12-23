# Changelog — cave-kernel

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- **Parity manifests are found again.** `parity::discover_workspace` looked in
  `crates/<crate>` and found none since the crates sit in area folders. It reads
  `crates/<area>/<crate>` and `crates/<crate>` now, and no other place: not
  inside a crate, not in `target`, not behind a link. For this repository that
  is 110 reports instead of 0.
- New `parity::scan_workspace`: the reports, and as `ManifestProblem` (path and
  reason) every manifest that cannot be read or parsed. Those were dropped
  without a word; 4 of the 114 in this repository are among them.
  `discover_workspace` writes them to the log.
- New `parity::crate_dirs` and `parity::find_crate_dir`: the folders of all
  crates, and that of one crate by its name. `crate_dirs` names a folder that it
  cannot list in the log.
- The example `parity_audit` has a row for every crate in both layouts, and
  `unusable` in the column `has_manifest` for a manifest that gives no report.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
