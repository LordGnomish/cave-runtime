# ADR-RUNTIME-RATTLE-002: the whole code becomes Rattle, crate by crate

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-29

**Author:** autopilot; that the whole code becomes Rattle was decided by the
owner on 29 December 2026. The steps below are the autopilot's

**Scope:** everything in this repository that we write ourselves

**Related:** amends [ADR-RUNTIME-RATTLE-001](ADR-RUNTIME-RATTLE-001.md)

## Context

Record 001 takes over what a running server decides, and leaves the rest until
Rattle can carry it. The owner wants more: not only what decides, but all code
that we write. Nothing is thrown away and begun again.

Rattle is what it was in 001: no TLS, HTTP, JSON or tokio, no procedural macros,
no registry of packages, and only x86-64 Linux. Its authors say that it is not
for production. [The map](../rattle-map.md) counts 480,288 lines of ours at
`63ebda47`, and which of them can go over today.

## Decision

1. **What counts as Rattle.** A crate counts when the pinned Rattle compiler
   compiles it on every pull request, with the same tests as stable Rust, name
   by name. That is the lane. What decides something is proved on top of that.
2. **The number** is the lines of the crates in the lane, divided by the lines
   of all crates. `scripts/rattle-map.py` counts it, never a person. It is to
   grow only: a pull request that takes a crate out of the lane is not merged.
3. **The program that people run is still built by stable Rust,** from the same
   text that Rattle compiles.
4. **Libraries of others stay,** and we never write TLS or any other
   cryptography ourselves. The code that touches them becomes a thin edge: it
   carries bytes and decides nothing, and it goes over last.
5. **A move has three steps:** a commit that only moves code, word for word; a
   small one with what the cut needs; then the core enters the lane. No
   behaviour changes, and each test keeps its name.
6. **The order is on the map.** It is a proposal until whoever reviews it has
   answered.

## What no longer holds in record 001

- Point 4, "The rest goes over when Rattle can carry it": it goes over now, as
  far as Rattle compiles it. The four conditions are left for one question: when
  people may run a program that Rattle has built.
- The scope, and point 6, "What nothing starts is not moved". The map marks such
  a crate. Whether it stays is still asked first, in a pull request of its own.
- "All of it now", rejected there: the owner has decided for it, part by part.

## Consequences

- Whoever changes a crate in the lane writes Rust that both compilers take.
- New lines outside of the lane make the number smaller. The page shows it, and
  no check stops it.
- Whole files are not enough: 85 % of the lines are in files that name a
  library, most often `serde`. Cuts within files, and doing without a library
  such as `thiserror`, bring more. Each is a pull request of its own.
