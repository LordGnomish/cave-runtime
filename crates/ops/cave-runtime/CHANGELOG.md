# Changelog — cave-runtime

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.
- `cave-runtime` starts itself as `cave-runtime container-monitor <folder>` for
  every container. That process stays as long as the container and outlives a
  restart. With systemd the unit needs `KillMode=process`; see
  `docs/containers.md`.
- The versions of the objects of the apiserver go on after a restart, above
  every version that was given before, also after a sudden end. For that:
  - `<data_dir>/apiserver/snapshot.json` has the form `{"resource_version": …,
    "highest_version": …, "items": […]}`. It is written at every start, too,
    before the ports are opened, and synced to the disk. The form before, the
    array of the objects alone, is still read. A program from before this
    change does not read the new form: it starts from `wal.log` alone, so it
    needs the whole log.
  - A start repeats only the records of the log that are newer than the
    snapshot. Before, it repeated all of them, which could bring back an older
    state of an object whose later records were missing.
  - Versions jump by a million at every start.
  - A snapshot that cannot be read is moved to
    `snapshot.json.unreadable-<time>`; before, the next one replaced it.
  - An `ApiserverUpsert` that Raft applies gets a version, is told to the
    watchers and is in the log; before, it was gone after a restart.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
