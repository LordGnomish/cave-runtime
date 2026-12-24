# Changelog — cave-core

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `tls` (feature `tls`): the one provider of cryptography for TLS, aws-lc-rs, with
  `X25519MLKEM768` first and classical groups after it.
- `temporary_folder`: a folder for the temporary files of a process, with a lock
  on it. It is removed at the end, and what a killed process has left behind at
  the next start.
- `tests/no_fixed_keys` reads the sources of every crate.
- `private_file`: files with a secret that only their owner reads, from
  cave-auth. `secret_key::in_file` makes its file with it: a key in a folder of
  another user is refused, a new file is looked at before the key is in it, and
  a new key is read back. The signing key of cave-auth comes from there too.
- `secret_key`: where a key comes from that something is signed with. The
  value of a variable (at least 32 bytes and no blanks or line ends around it;
  the message for another one names the variable), or else a file with 64
  hexadecimal digits that the first start makes from the random source of the
  operating system, for its owner only. A file that others can read, that
  belongs to another user or that is damaged is refused, and never written to.
- `tests/no_fixed_keys` goes through the product sources of the workspace and
  fails when it finds a key, password, token, salt or seed there in one of the
  shapes that `rules.rs` knows. `main.rs` says what it does not see, and has the
  list of values that only look like one, each with the reason.
- `config::ServerConfig::default()` has the host `127.0.0.1`; it was `0.0.0.0`.
- `data_dir::find` names the data folder of a server, for `cave-runtime` and
  `cavectl`: the one that is given, `$CAVE_DATA_DIR` or `$HOME/.cave`.
  `data_dir::local_token` names the file there with the token for the server at
  one address and one port.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
