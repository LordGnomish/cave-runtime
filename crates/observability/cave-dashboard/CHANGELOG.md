# Changelog — cave-dashboard

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- **A data source has to show a certificate that is good.** One with a
  certificate of an own authority needs that authority in `jsonData.tlsCACert`,
  in PEM; without it the check and the queries fail and say why.
- Prometheus and Loki are asked for the time of the request, `from` to `to`:
  `now`, `now-6h` (or s, m, d, w, M, y), milliseconds or a date with its zone.
  Until now each query named a time that neither of them reads, and the answer
  was "HTTP 400". A time that cannot be read, like `now/d`, is an error 400 of
  the query.
- Kinds of data sources that cannot be asked yet (all but Prometheus and Loki)
  say so when they are queried, in place of an empty answer, and databases when
  they are checked.
- An answer that is kept (`queryCachingTTL`) is for its own query.

- `GET /api/user` says who asks, by the token of the request, and which role in
  the organization that gives; without a token it answers 401. Before, everybody
  was `admin` there.
- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
