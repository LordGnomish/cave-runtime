# ADR-RUNTIME-LIBRARIES-001: new libraries since November

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** what the `Cargo.toml` of the workspace and of each crate names

## Context

[CONTRIBUTING.md](../../CONTRIBUTING.md#architectural-changes) asks for a record
before a third-party library is added. From 10 November 2026, when the autopilot
began, to 24 December 19 libraries became direct dependencies without one
(`main` at `da517923` and at `d64c1c8a`). One went, `hickory-resolver`. There
are 120 direct ones now, and 102 before; `Cargo.lock` has 790 packages, and
had 796.

Of the 19, 14 were in `Cargo.lock` already, because another library uses them.
New there are `argon2`, `jiff`, `ml-dsa`, `tonic-prost` and `tonic-prost-build`.
In CI `cargo-deny` compares the licence of every package with the list in
`deny.toml`.

## Decision

1. **The 19 libraries in the table are accepted,** each for what stands there.
2. **A library is taken for** what has a specification of its own and is easily
   done wrong (ciphers, signatures, certificates, HTTP, gRPC, dates), and for
   calls of the kernel without unsafe code of ours. **None is taken for** what a
   crate here is there to do itself.
3. **A row in the table is the record,** and comes with the pull request that
   adds the library, if that library is one of point 2, is written in Rust,
   brings no C code with it, and has a licence from `deny.toml`.
4. **Every other library needs a record of its own, merged first:** one that
   brings C code or asks for unsafe code of ours, and one that a whole part of
   the program would stand on, such as a database, an async runtime or a web
   framework.
5. **It is the newest stable version** (gate 6), or `Cargo.toml` says why not.
   Two are behind for a reason: `x509-parser` 0.16 is the one that `rcgen` 0.13
   has, and `jiff` 0.2 is in the types of `k8s-openapi`.
6. **Newer versions come by themselves,** from Dependabot so far and from
   Renovate with [#108][108]: what fits together in one pull request, and a new
   major version alone. Before that one, tests hold what the old version does,
   and what the new one does differently is a marked change in them, as in
   [#38][38].
7. **A library that nobody uses any more goes** in the same pull request.

| Library | What it is for | Used by | Licence | From |
| --- | --- | --- | --- | --- |
| `argon2` 0.6 | passwords that are kept | cave-auth | MIT or Apache-2.0 | [#71][71] |
| `curve25519-dalek` 5 | a signature that no signer makes | tests of cave-auth | BSD-3-Clause | [#64][64] |
| `form_urlencoded` 1 | the token of the page in a form | cave-runtime | MIT or Apache-2.0 | [#83][83] |
| `getrandom` 0.4 | tokens of etcd's users | cave-etcd, tests of cave-auth | MIT or Apache-2.0 | [#43][43], [#62][62] |
| `h2` 0.4 | an etcd with fixed answers | tests of cave-dns | MIT | [#55][55] |
| `hyper` 1, `hyper-util` 0.1 | probes, the port for logs, the clock of HTTP/2 | cave-kubelet, cave-runtime | MIT | [#73][73], [#76][76] |
| `jiff` 0.2 | time zones of CronJobs | cave-controller-manager | Unlicense or MIT | [#75][75] |
| `ml-dsa` 0.1 | signatures with ML-DSA (FIPS 204) | cave-auth, cave-certs | Apache-2.0 or MIT | [#64][64], [#74][74] |
| `percent-encoding` 2 | names in the path of a request | cave-apiserver | MIT or Apache-2.0 | [#63][63] |
| `rustix` 1 | calls of the kernel | cave-cri, cave-net, cave-kube-proxy, cave-kubelet | Apache-2.0, also with LLVM-exception, or MIT | [#67][67], [#68][68], [#72][72], [#73][73] |
| `rustls-pki-types` 1 | certificates and keys in PEM | cave-cache | MIT or Apache-2.0 | [#138][138] |
| `socket2` 0.6 | whether `[::]` hears IPv4 too | cave-runtime | MIT or Apache-2.0 | [#59][59] |
| `subtle` 2 | comparing in constant time | cave-auth | BSD-3-Clause | [#64][64] |
| `tonic`, `tonic-prost`, `tonic-prost-build` 0.14 | gRPC for etcd's clients | cave-etcd | MIT | [#76][76] |
| `unicode-normalization` 0.1 | passwords (RFC 8265) | cave-auth | (MIT or Apache-2.0) and Unicode-3.0 | [#85][85] |
| `x509-parser` 0.16 | whose a client certificate is | cave-auth, cave-identity, cave-kubelet, cave-runtime | MIT or Apache-2.0 | [#63][63], [#64][64], [#73][73], [#74][74] |
| `xattr` 1 | attributes of files in layers | cave-cri | MIT or Apache-2.0 | [#67][67] |
| `yaml_serde` 0.10 | YAML, in place of `serde_yaml`, which has ended | 19 crates, `tools/night-pump` | MIT or Apache-2.0 | [#138][138] |
| `zeroize` 1 | clearing secrets from memory | cave-auth | Apache-2.0 or MIT | [#64][64] |

## Alternatives considered

- **A record for each library.** It would have been 19, and for 14 of them it
  would say that nothing new is built.
- **Own code in the place of `rustix`.** That is unsafe code, which
  [ADR-RUNTIME-SANDBOX-NO-FFI-001][no-ffi] keeps out; `cave-cri` and
  `cave-kubelet` do not compile with it.
- **Comments in `Cargo.toml` alone.** Many are there. Nobody sees in them what
  is new, nor under which licence.

## Consequences

- The table is kept by hand. Nothing in CI compares it with `Cargo.toml` yet.
- CONTRIBUTING.md goes on asking for a record for each library until the owner
  has ratified points 3 and 4. Then it says what they say.
- For the owner: is a row enough for the libraries of point 3?

## Affected crates and rollout

No code changes. [#83][83] uses `form_urlencoded` in cave-runtime, which is in
`Cargo.lock` already, and adds its row.

## Looked at again

- when a library in the table changes its licence or is given up;
- before v1.0 in any case.

[38]: https://github.com/LordGnomish/cave-runtime/pull/38
[43]: https://github.com/LordGnomish/cave-runtime/pull/43
[55]: https://github.com/LordGnomish/cave-runtime/pull/55
[59]: https://github.com/LordGnomish/cave-runtime/pull/59
[62]: https://github.com/LordGnomish/cave-runtime/pull/62
[63]: https://github.com/LordGnomish/cave-runtime/pull/63
[64]: https://github.com/LordGnomish/cave-runtime/pull/64
[67]: https://github.com/LordGnomish/cave-runtime/pull/67
[68]: https://github.com/LordGnomish/cave-runtime/pull/68
[71]: https://github.com/LordGnomish/cave-runtime/pull/71
[72]: https://github.com/LordGnomish/cave-runtime/pull/72
[73]: https://github.com/LordGnomish/cave-runtime/pull/73
[74]: https://github.com/LordGnomish/cave-runtime/pull/74
[75]: https://github.com/LordGnomish/cave-runtime/pull/75
[76]: https://github.com/LordGnomish/cave-runtime/pull/76
[83]: https://github.com/LordGnomish/cave-runtime/pull/83
[85]: https://github.com/LordGnomish/cave-runtime/pull/85
[108]: https://github.com/LordGnomish/cave-runtime/pull/108
[138]: https://github.com/LordGnomish/cave-runtime/pull/138
[no-ffi]: ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md
