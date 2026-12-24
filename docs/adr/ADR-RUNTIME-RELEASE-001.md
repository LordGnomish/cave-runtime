# ADR-RUNTIME-RELEASE-001: what a release has, the image, and no installer yet

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** `release.yml`, `image.yml`, `Dockerfile`, `packaging/` and the
scripts of these

**Related:** [ADR-RUNTIME-DEV-MODE-001](ADR-RUNTIME-DEV-MODE-001.md), points 3
and 8

## Context

The releases v0.1.0 and v0.1.1 of May 2026 have sources and no programs, and the
`Dockerfile` of that time could not be built with the crates in `Cargo.lock`.
[#65][65] and [#84][84] made what the next release has, and tried it. It stands
in the workflows and in the [quickstart][quickstart]; why it is so stands
nowhere, nor what is left out on purpose.

ADR-RUNTIME-DEV-MODE-001 names the ways to install the program: Homebrew,
packages for apt and dnf, winget, and a script for `curl | sh`. They are its
phase 4.

## Decision

1. **A release has two programs, `cave-runtime` and `cavectl`,** in one archive
   for each of Linux on amd64, Linux on arm64 and macOS on arm64. Each is built
   from the tag, on a machine of its kind, with the current stable Rust and the
   versions in `Cargo.lock`. Before it is packed, it runs the quickstart.
2. **An archive also has** a list of the parts of each program (CycloneDX), the
   texts of their licences, and `README.md`, `LICENSE` and `NOTICE`. Beside it
   are its SHA-256 sum and an attestation of where and from what it was built.
3. **The Linux programs need glibc 2.35 and OpenSSL 3, or later.** They are
   built on Ubuntu 22.04 for that, and not on a newer one.
4. **A person publishes.** The workflow ends with a draft. The number of a
   version, the tag and the publishing are the owner's.
5. **The image has the server and nothing else of ours,** on Alpine, for amd64
   and arm64. It runs as user 10001, keeps its data in `/var/lib/cave`, and
   listens on all addresses of the container, so what is published decides who
   reaches it. No OCI runtime is in it, so no containers run in it.
6. **CI tries what the pages promise.** `image.yml` builds the image and tries
   it with `scripts/image_smoke.sh`, and `smoke.yml` does the lines of the
   quickstart.
7. **There is no installer yet.** Each of the four ways fetches a release, so
   none comes before the first one with programs. The script is the first,
   because it needs no account. It compares the sum before it writes anything.
8. **Left out for now** are crates.io, because the crates are internal to the
   workspace, and programs for Windows.

## Alternatives considered

- **Debian under the image.** It is built in 12 minutes in the place of 19, and
  is 63 MB to download in the place of 37.
- **An image with nothing but the program.** The quickstart reads the token with
  `docker exec` and a shell, and the health check needs a program that asks.
- **A release from every merge.** Nobody would look at it before it is out, and
  each one would have to keep what [ADR-RUNTIME-DATA-ON-DISK-001][data]
  promises.
- **The image in a registry now.** That needs an account of the project, and
  whoever takes an image from there counts on the next one. It comes with the
  first release.

## Consequences

- Until the first release somebody who wants to try the program builds it, or
  the image, which takes about 20 minutes.
- The jobs that attest and draft have not run yet; they run for a tag only.
- Whoever has an older glibc takes the image, or builds the programs.
- What a node needs beside the program to run pods is in
  [ADR-RUNTIME-NODE-PROGRAMS-001][programs].

### Open questions

- For the owner: which number does the next version have, and when does it come?
  The workspace says 0.1.0, and v0.1.1 is out.
- For the owner: under which account are the image and a Homebrew tap?
- For the owner: does winget stay in ADR-RUNTIME-DEV-MODE-001, although nothing
  is built for Windows?

## Looked at again

- after the first release with programs;
- when Ubuntu 22.04 leaves the machines of GitHub.

[65]: https://github.com/LordGnomish/cave-runtime/pull/65
[84]: https://github.com/LordGnomish/cave-runtime/pull/84
[data]: ADR-RUNTIME-DATA-ON-DISK-001.md
[programs]: ADR-RUNTIME-NODE-PROGRAMS-001.md
[quickstart]: ../quickstart.md#without-building-it
