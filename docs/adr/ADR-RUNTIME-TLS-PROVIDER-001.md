# ADR-RUNTIME-TLS-PROVIDER-001: one library for TLS, with a hybrid key exchange

**Status:** Accepted (autopilot, pending the owner's ratification)

**Date:** 2026-12-24

**Author:** autopilot

**Scope:** every crate that makes or takes a TLS connection

**Related:** [ADR-RUNTIME-CERT-LIFECYCLE-001][certs], which asks for X25519 with
ML-KEM-768; ADR-RUNTIME-LIBRARIES-001 ([#111][111]), which asks for a record
for a library with C code

## Context

rustls leaves the cryptography to a provider. Two were in the program: `ring`
on the ports of a cluster, and `aws-lc-rs` on the port of the kubelet. `ring`
has no ML-KEM, so the ports of a cluster agreed on a key with elliptic curves
alone. Whoever records such a connection can open it once a computer can solve
these curves.

`aws-lc-rs` is not new here. It is in `Cargo.lock` since 30 May 2026, through
other libraries, signs and checks tokens since [#36][36], and serves the port
of the kubelet since [#73][73].

## Decision

1. **The provider is `aws-lc-rs`,** and it is made in one place,
   `cave_core::tls` (feature `tls` of cave-core). Every program that makes
   connections installs it before the first one, so that `kube` and `reqwest`
   use it too.
2. **The groups are** `X25519MLKEM768`, `X25519`, `secp256r1` and `secp384r1`,
   and our clients offer them in this order. A server takes the first one from
   every client that has it, and a classical one for the others. Among those it
   goes by the ranking that rustls has since 0.23.49, `secp384r1` first.
3. **No crate asks rustls for `ring`,** and none calls `builder()` without a
   provider.
4. **There is no other library for TLS.** No crate takes `reqwest` with its
   default features, which bring the library of the computer. A test looks at
   `Cargo.lock` and at the programs (`scripts/tests/test_one_tls.py`).
5. **Certificates stay classical** (ECDSA with P-256) until the owner decides
   the question about them below.

## Rationale

- `X25519MLKEM768` holds as long as one of its two parts does. Go has it on by
  default since 1.24, and kubectl v1.34.0 connects to port 6443.
- Nothing new is built: `Cargo.lock` has no new package.
- With two libraries, a client of `reqwest` that shows a certificate as PEM could
  not be built in the server: the crates share the features of `reqwest`, and the
  library of the computer came first.

## Alternatives considered

- **`ring` alone.** It has no ML-KEM.
- **`ml-kem` from RustCrypto, which cave-vault uses, as a group of our own.** It
  is written in Rust, but we would write a part of the handshake ourselves.
- **The hybrid group alone.** Clients without it could not connect any more.

## Consequences

- `aws-lc-sys` is C and assembler, and needs a C compiler to build, as `ring`
  does. Its licence is ISC and others that `deny.toml` has. The program calls it
  through the safe functions of `aws-lc-rs`; there is no unsafe code of ours.
- The authorities of Mozilla count beside those of the computer. A certificate
  with a common name alone is refused.
- `reqwest` takes HTTP/2 where the other side has it. The gateway asks for
  HTTP/1.1: a request to a service has the `Host` that its route says.
- OpenSSL is needed neither to build nor to run the programs. The image has the
  certificates of the authorities, as before.
- The first message of a client is about 1200 bytes longer, and so is the answer.
- `ring` stays in `Cargo.lock`: crates use it for digests, HMAC and signatures,
  and `rcgen`, `reqwest` and `kube` bring it. This record is about TLS alone.

### Open questions

- **For the owner: when do the classical groups go?** Gate 5 of the README wants
  no path that is classical alone. kubectl v1.31.14 and curl with OpenSSL 3.0
  have nothing else (tried).
- **For the owner: when do certificates get a signature that is not classical?**
  ADR-RUNTIME-CERT-LIFECYCLE-001 asks for ML-DSA-65 with Ed25519, and for no
  classical certificates inside. kubectl, etcdctl and browsers of today cannot
  check them, so this would shut them out. A signature cannot be broken after
  the fact as a recorded connection can, which is why the key exchange comes
  first.

## Affected crates

- `cave-core`: new module `tls`
- `cave-runtime`, `cave-kubelet`, `cave-dns`, `cave-gateway`, `cavectl`: use it
- `cave-autopilot`, `cave-upstream`, `cave-upstream-watchd`,
  `cave-runtime-tracker`, `cave-llm-tracker`, `cave-local-llm`: install it
- `cave-cri`: takes `reqwest` without its default features

## Looked at again

- when kubectl and etcdctl can check another kind of certificate;
- when rustls recommends another provider;
- before v1.0 in any case.

[certs]: ADR-RUNTIME-CERT-LIFECYCLE-001-sovereign-cert-hierarchy-pqc-acme.md
[36]: https://github.com/LordGnomish/cave-runtime/pull/36
[73]: https://github.com/LordGnomish/cave-runtime/pull/73
[111]: https://github.com/LordGnomish/cave-runtime/pull/111
