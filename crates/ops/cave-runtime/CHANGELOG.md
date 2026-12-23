# Changelog — cave-runtime

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- A release has the server and `cavectl` for Linux on amd64 and arm64 and for
  macOS on arm64, with SHA-256 sums, a list of parts and an attestation. The
  image is built with a current Rust, for amd64 and arm64.
- A first start needs no setting, and is for the computer it is on:
  - The server listens on 127.0.0.1; it was every address of the computer.
    `--bind <address>` or `CAVE_BIND` names another one, which whoever needs
    the server from elsewhere has to do now; the image does. The log says which
    address it is, and what it means where others can reach it.
  - Without `CAVE_JWT_SECRET` the key for the tokens is `jwt.key` in the data
    folder (`--data-dir`, `$CAVE_DATA_DIR`, `$HOME/.cave`). The first start
    makes it, readable for its owner only. Before, the server stopped with a
    panic. A file that is damaged, open to other users or another user's ends
    the start, and so does a folder of another user, or a disk that would give
    the new file to others. The message names the file and what to do.
  - A `CAVE_JWT_SECRET` of fewer than 32 bytes ends the start (RFC 7518,
    section 3.2). Before, any text would do.
  - While the server runs it keeps a token beside the key, for the
    administrator at the same computer, in a file that is named for the address
    and the port of the server: `local-admin-127.0.0.1-8080.token`. It is good
    for two minutes and renewed when half of that is over. `cavectl` finds it
    there. A server that listens for other computers only writes none.
  - With `CAVE_DEV_MODE` the server signs and checks with another key than
    without it, made from the same `jwt.key` or `CAVE_JWT_SECRET`. A token that
    somebody has made with `CAVE_JWT_SECRET` does not count in this mode.
- Ctrl-C and SIGTERM end the server in order: it takes the file with the token
  away, writes the snapshots of a cluster and ends by that signal. Before,
  Ctrl-C did not end a server with a cluster folder, and SIGTERM ended it
  without the snapshots.
- `/healthz`, `/readyz` and `/livez` answer `ok` without a token. The first two
  needed one, and the third was only on the port of a cluster.
- The line `CAVE Runtime listening` in the log has an `address`, with the port
  in it; before, it had the `port` that was asked for. With `--port 0` that is
  the one the system has picked.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.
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
