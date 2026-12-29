# ADR-RUNTIME-RATTLE-001: decisions are proved in Rattle, one after the other

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-28

**Author:** autopilot; that the project goes over to Rattle, and that the code
may be refactored on the way, was decided by the owner on 28 December 2026. The
steps below are the autopilot's

**Scope:** what a running server decides: `cave-runtime` and the crates it uses.
Crates that nothing starts are not in it

**Related:** [ADR-RUNTIME-STACK-001](ADR-RUNTIME-STACK-001-cave-runtime-stack-architecture.md),
[ADR-RUNTIME-SANDBOX-NO-FFI-001](ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md),
[ADR-RUNTIME-LIBRARIES-001](ADR-RUNTIME-LIBRARIES-001.md)

## Context

[Rattle](https://github.com/anthropics/rattle) looks like Rust. A function says
what it needs and what it promises, and the compiler checks a proof that it
keeps the promise. Routine proofs it finds by itself. The others are written by
hand, in a language of their own, AnTT. In a cluster a few hundred lines decide
who may do what, whether a write is kept, and what may be removed. A test shows
that for the cases somebody has thought of.

What it is on 28 December 2026, read at its only commit `3237c149`:

- **Its state.** "Research preview. Not maintained and not accepting
  contributions." "AnTT and Rattle both have known holes, and there may be more.
  Please do not use either for production use cases."
- **Its computers.** "We currently only support x86-64 Linux with no glibc." A
  release of ours is for Linux on amd64 and arm64, and for macOS on arm64
  ([ADR-RUNTIME-RELEASE-001](ADR-RUNTIME-RELEASE-001.md)).
- **Its libraries.** No package registry, no procedural macros, no build
  scripts. Its own library has files, sockets and threads, but no TLS, HTTP or
  JSON.
- **Foreign code.** "Calls to C take their declared contract as an axiom, and no
  theorem covers the resulting executable."
- **Ordinary Rust.** It has a dialect that takes `.rs` files almost as they are,
  if they use no third-party library.

And what this repository is, counted on `main` at `be098cd6`, source files below
`src` without their tests: 115 crates with 645,907 lines. 36,260 of these lines
are in 173 files that no `mod` names, so nothing compiles them. **One** crate,
with 188 lines, uses no third-party library, directly or through another crate
of ours. `serde` is in 111 crates, `chrono` in 95, `axum` in 86, `tokio` in 72.

So the program cannot go over today, and hardly one crate can go over as it is.
What it decides can, if it is first separated from what it says and hears.

## Decision

1. **A core that decides, a shell that talks.** What decides moves into small
   crates without third-party libraries, clocks, files, sockets, locks or JSON
   values. They are given the time and the facts, and give back what to do. This
   is the refactoring, and it is good for the Rust code also without a proof.
   Such a crate follows no upstream, so it has no parity manifest. This record
   is the one that CONTRIBUTING.md asks for before a new crate.
2. **What is proved is written once.** A decision that goes over is a `.rt` file
   with its contract. The Rust that is built for every computer is made from that
   file by a script that leaves out what is only for the proof and changes
   nothing else, and a check compares the two. No foreign call is made
   (ADR-RUNTIME-SANDBOX-NO-FFI-001). Every proved function is `#[total]`, and a
   promise that holds only under a condition does not become Rust. Contracts say
   what must never happen. Each contract has a planted mistake that the prover
   refuses. There is no `requires` on a function that others can call.
3. **Compiling, testing and proving are three things.** Compiling and testing
   do not prove a contract. A proof is a check of its own, on x86-64, with the
   compiler from release `v0.2.0` of `rattle-tools/rattle-toolchain`. What the
   contract does not say is not claimed. No text says that Cave Runtime is
   "verified"; it may say which sentence is proved. A proof is not counted as
   parity.
4. **The rest goes over when Rattle can carry it.** All of these have to be
   true: it runs on arm64 Linux; upstream no longer says that it is not for
   production; there is TLS with a hybrid key exchange that others have looked
   at; and one program of ours has run in it for a month beside the Rust one
   with the same answers. The autopilot looks at this with every release of
   Rattle, and once a month. Until then the program is one Rust artifact, as
   ADR-RUNTIME-STACK-001 says. That record comes first where another one
   differs, so the owner changes it before the rest goes over.
5. **A move changes nothing that somebody notices.** Tests that are there stay
   and pass. Code is moved in one commit and changed in another. An open pull
   request that changes the same functions lands first.
6. **What nothing starts is not moved.** A crate that no program uses is no
   candidate for a proof. Whether it stays at all is asked in a pull request of
   its own.

## The order

The first core here starts when the first core of cave-home is merged.

## Alternatives considered

- **All of it now.** 646,000 lines without `tokio`, `rustls` and `serde`, for
  one kind of computer. Rejected.
- **Rattle as a library in the Rust program.** Only on amd64, and the call
  between the two is the part that nobody proves. Rejected, also by
  ADR-RUNTIME-SANDBOX-NO-FFI-001.
- **Two versions, one in each language, with a test that gives both the same
  questions.** The way back, if the script in point 2 turns out not to be
  enough. This record is then amended.
- **Only more tests.** They stay, and do not say "always".

## Consequences

### Positive

- Decisions can be read, tested and reviewed without a server around them.
- What exists several times gets one place.

### Negative / accepted cost

- One more job in CI, on amd64 only.
- Whoever changes a core needs Rattle, and repairs its proof as well. Everything
  else builds without it, since the Rust is in the repository.
- What is proved is what Rattle makes of a text, and what is shipped is what
  `rustc` makes of it. No proof says that the two are the same. And if the
  compiler has a mistake, a proof may say too much. The tests of the Rust code
  are there for both.
