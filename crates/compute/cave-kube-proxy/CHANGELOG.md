# Changelog — cave-kube-proxy

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- `cave_kube_proxy::service_rules`: the addresses of services on a node, with
  nftables. `run(client, config, stop)` watches services, EndpointSlices and
  the node, and keeps one table up to date; `clean_up` removes it. See
  `docs/services-and-names.md`.
- `service_rules`: a ClusterIP belongs to its service, there are limits for the
  values of a service and for connections to health ports, a service that `nft`
  does not take is left out alone, and `run` ends with an error when a part of it
  ends.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
