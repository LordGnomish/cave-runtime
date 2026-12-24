# Changelog — cave-autopilot

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- The program installs the provider of `cave_core::tls` before its first
  connection, so that it agrees on keys with `X25519MLKEM768` where it can.
- Without a config file the repository is looked for at `Code/cave-runtime` in
  the home folder of the account that runs the program. The path was written
  out before, so that the defaults were good on one computer only.
- The autopilot knows this repository only. `AutopilotConfig::for_instance`
  no longer carries a preset for a second project: every instance name gets
  the same built-in defaults (this repository, its `docs/parity/parity-index.json`,
  port 9101), and the name only labels the LaunchAgent and the config file.
  - **Changed behaviour:** `--instance cave-home` without a config file used to
    select another repository's path and port 9102. It now gets the defaults
    above, like any other name. A config file that is passed with `--config`
    is still read as written, and an installed LaunchAgent always passes one,
    so an existing installation keeps the settings in its own file.
