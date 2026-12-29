# Changelog — cave-artifacts

All notable changes to this crate are recorded here.
Format follows [Keep a Changelog](https://keepachangelog.com/) loosely;
versions track the workspace cadence rather than per-crate semver until
the runtime hits `v1.0`.

## [Unreleased]

- All layers of one project of the registry have up to 100 GiB together
  (`RegistryStorage::with_project`); for more the answer is 403 with `DENIED`.
  A layer that several repositories of the project have counts once.
- Robots, rules, webhooks, preheat policies and repositories of a project that
  is not there are 404, and no empty lists.
- What is asked for by the name of a repository is what that one has: a layer
  is read and deleted where it was pushed or mounted, an upload goes on where it
  was begun, and the referrers are those of the repository.
- `PythonPackageType::BdistWheel` and `BdistEgg` are the names in Rust of
  `bdist_wheel` and `bdist_egg`; the wire form is the same.
- One writer has up to 1000 uploads and 50 GiB under way in the registry; for
  more the answer is 429 with `TOOMANYREQUESTS`. A server that has asked who it
  is says so with `harbor::Writer`.
- An upload that had no new part for an hour ends, with its file, and so does a
  request whose body has stood still for five minutes.
  `ArtifactsState::end_idle_uploads` looks after it.
- `integrations::auth::HarborAuthBridge::may_for_context` keeps to what is on
  a limited personal token, also where the bindings of its owner decide.
- The registry writes a layer to a file while it comes in, and sends it from
  there. A layer has up to
  10 GiB, however many requests it comes in, and a manifest up to 4 MiB; for
  more the answer is 413 with `SIZE_INVALID`. The files are deleted with the
  blob. A layer whose file is gone is not there, and a push brings it back.
  `ArtifactsState::in_folder` takes the folder for the files, and
  `RegistryStorage::new` the longest layer as well; else they are in the folder
  for temporary files (`TMPDIR`).
  `append_upload` and `finish_upload` take a layer as a stream.
- The handle of an `ml-dsa-65` key has the two public keys: `classical_b64` and
  `pqc_public_b64`, which takes the place of `pqc_seed_b64`. It is enough to
  check a signature. Signatures and handles from before are not accepted any
  more: make new keys and sign again.
- `pulp::signing::verify_gpg_signature` answers `Unknown` for a signature that
  has the shape of one: the crate has no OpenPGP library to check it with.
- P-256 library: `p256` 0.13.2 -> 0.14.0. What `cosign::verify` accepts and
  refuses with an `ecdsa-p256` key is unchanged; `tests/p256_pins.rs` states
  it with the key and the signatures of RFC 6979 A.2.5.
  `KeyPair::EcdsaP256` holds the key type of 0.14. Behaviour that changed
  with the library:
  - `cosign::sign` gives another signature, as valid as the one before, for
    a payload whose SHA-256 digest is not below the order of P-256, which is
    so for one digest in 2^32: the nonce is drawn from the digest modulo the
    order, as RFC 6979 section 3.2 has it. For every other payload the
    signature is the same as before.
  - The text of `MalformedKey` for a public key of another curve or another
    algorithm gives the object identifier that stands in the key ("unknown/
    unsupported algorithm OID: 1.3.132.0.34" for a P-384 key); before, it
    gave the expected one. For a PEM text with another label it says
    `expecting "BEGIN PUBLIC KEY"`; before, `expecting "PUBLIC KEY"`.
    For a structure with something in it that does not belong there it can
    use other words, or give other numbers of octets.

- Ed25519 library: `ed25519-dalek` 2.2.0 -> 3.0.0. What `cosign::sign` and
  `cosign::verify` sign, accept and refuse with an `ml-dsa-65` key is
  unchanged, and so is the wording of their errors; `tests/ed25519_pins.rs`
  states it with the test vectors of RFC 8032 section 7.1.

- Tracked under `parity.manifest.toml` — see `docs/PARITY_INDEX.md` for the
  current fill / honest ratios.

## [0.1.0] — 2026-05-22

Initial OSS launch (see ADR-148 — OSS launch history strategy).
The pre-launch history was squashed; see the workspace `CHANGELOG`
or `docs/oss-launch-final-audit-2026-05-19.md` for the launch audit.
