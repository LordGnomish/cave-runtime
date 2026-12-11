# Changelog — cave-dns

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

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
