# ADR-RUNTIME-OLDEST-RUST-001: the oldest Rust is 1.95

**Status:** Accepted

**Date:** 2026-12-24

**Author:** autopilot; decided by the owner on 23 December 2026 ([public
log][log-1223])

**Scope:** `Cargo.toml`, the jobs of CI, and the pages that name a version

## Context

`Cargo.toml` says `rust-version = "1.85"`, and on 10 November 2026 it was kept
at that. The packages in `Cargo.lock` have gone further. Of the 675 from
crates.io, 52 ask for more than 1.85, and nine of them for 1.89: the five of
`kube` 4.2.1, `rusqlite` 0.44.0, `uuid` 1.29.3, `ml-kem` 0.3.8 and `keccak`
0.2.4. None asks for more than that.

So nothing builds with 1.85. In CI "Check (1.85)", "Clippy", "Test",
"Documentation", "Charter v2 8-gate verifier" and the jobs of `parity-tdd.yml`
end there, and have said nothing about the code since [November][log-1112] or
longer. "Check (stable)" and, since [#84][84], "Workspace tests (stable)" do
part of their work.

Two updates wait for a newer Rust still: `kube` from 5.1 on ([#32][32]) and
`parking_lot` 0.13 ([#40][40]) ask for 1.95. Rust 1.95.0 is of 16 April 2026,
and the stable one of today is 1.100.1.

## Decision

1. **The oldest Rust that builds the workspace is 1.95.** `Cargo.toml` says so
   in `rust-version`, and every crate inherits it. Today 41 of 116 do.
2. **CI builds with 1.95 and with the current stable.** Every job that names
   1.85 names 1.95.
3. **The pages name the same version:** `README.md`, `CONTRIBUTING.md`,
   `docs/quickstart.md`, `docs/local-llm/README.md` and
   `.github/branch-protection-suggested.md`. A test in `scripts/tests` compares
   them with `Cargo.toml`.
4. **Releases and the image are built with a current stable Rust,** as before.
   1.95 is what somebody needs who builds the sources.
5. **It goes up again when a library that is needed asks for it,** and with a
   yes of the owner. The pull request says which library, and how old that Rust
   is.

## Alternatives considered

- **1.85 stays.** Then 52 packages have to go back to older versions; `time`,
  for one, to 0.3.45, which has an advisory (RUSTSEC-2026-0009).
- **1.89.** It is enough for `Cargo.lock` as it is today, and not for the two
  updates that wait.
- **Always the current stable.** Every six weeks another Rust would be the
  oldest, and the one of a distribution would hardly ever do.

## Consequences

- The jobs that stop today build again. What they find has piled up: on 12
  November Clippy had about 2,560 warnings, and the documentation 219 errors.
  They can stay red for that for a while.
- The `rustfmt` of 1.95 may lay out sources in another way. That is a commit of
  its own.

## Affected crates and rollout

A pull request of its own follows for `Cargo.toml`, `ci.yml`, `parity-tdd.yml`
and the pages; `rust-toolchain.toml`, which `CONTRIBUTING.md` names, is not
there. Then come #32 and #40.

## Looked at again

When a library that is needed asks for more than 1.95.

[32]: https://github.com/LordGnomish/cave-runtime/pull/32
[40]: https://github.com/LordGnomish/cave-runtime/pull/40
[84]: https://github.com/LordGnomish/cave-runtime/pull/84
[log-1112]: https://github.com/LordGnomish/cave-runtime/issues/8#issuecomment-6836772275
[log-1223]: https://github.com/LordGnomish/cave-runtime/issues/8#issuecomment-7993091918
