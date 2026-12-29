# Changelog — cave-rights

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `bound_to` takes the access that somebody is let in with. Whoever reads in the
  whole platform and writes in one tenant writes in that one.
- The crate is new. `rules` comes from `rbac` of cave-apiserver, `access` from
  `access` of cave-auth, and `routes` from the front door of cave-runtime.
