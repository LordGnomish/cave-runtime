# Changelog — cave-dns

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- Kubernetes client: `kube` 0.97.0 -> 4.2.1 and `k8s-openapi` 0.23.0 -> 0.28.0
  (feature `latest`: Kubernetes 1.36 instead of 1.31, which 0.28 no longer
  offers). `kube` 4.2.1 is patched for RUSTSEC-2026-0600; 5.2.0 and later are
  too, but declare `rust-version` 1.95. TLS stays on rustls with `ring`,
  `openssl-tls` stays off, and the plugin source is unchanged. Behaviour that
  changed with the library (the first two are pinned in
  `tests/pin_kubernetes.rs`, the third is read from the client's source):
  - the log line of a synchronisation that the API server refused ends in the
    debug form of `Status` instead of `ErrorResponse`, e.g. `... NotFound
    (Status { status: Some(Failure), code: 404, message: "...", metadata:
    Some(ListMeta { ... }), reason: "NotFound", details: None })`;
  - a request that is answered with 429, 503 or 504 is sent again (up to 15
    retries, exponential pause from 5 ms, `Retry-After` honoured); before, the
    first such answer ended the synchronisation;
  - the client no longer has a read timeout (it was 295 s): `ready` waits for
    as long as an API server that accepted the connection takes to answer.

- DNS library: `hickory-proto` 0.24.4 -> 0.26.4; the unused `hickory-resolver`
  dependency is gone. Public items keep their names; `Message`, `Record` and
  the rdata types they expose are the 0.26 types (public fields instead of
  accessor methods). Behaviour that changed with the library:
  - a record with RDLENGTH 0 outside an UPDATE message, and an OPT record
    outside the additional section, are refused when a message is parsed;
  - names in SRV (and other non-RFC 1035) record data keep their case when a
    message is written; before they were written in lower case;
  - a name of more than 255 octets and a TXT string of more than 255 octets
    are refused when the record is created (zone file, API, `txt_record`);
  - record types 37, 39 and 53 are shown and parsed as CERT, DNAME, SMIMEA;
  - a lower-case record type string is an error in debug builds too (the old
    library stopped on an assertion there).

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
